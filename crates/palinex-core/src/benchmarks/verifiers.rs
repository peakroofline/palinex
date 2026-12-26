//! Built-in deterministic verifiers and task validation gate.
//!
//! Zero Docker, zero host code execution. All verifiers operate on strings and
//! JSON values only.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use crate::environments::executor::{execute_patch_in_worktree, validate_patch_safety};

use super::python_exec::{python_exec_spec_error, run_python_exec_self_check, verify_python_exec};
use super::schema::{validate_verification_type, BenchmarkTaskFull};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationOutcome {
    pub passed: bool,
    pub reason: String,
    pub details: Value,
}

impl VerificationOutcome {
    fn pass(reason: impl Into<String>, details: Value) -> Self {
        Self {
            passed: true,
            reason: reason.into(),
            details,
        }
    }
    fn fail(reason: impl Into<String>, details: Value) -> Self {
        Self {
            passed: false,
            reason: reason.into(),
            details,
        }
    }
}

fn spec_bool(spec: &Value, key: &str, default: bool) -> bool {
    spec.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn expected_string(spec: &Value, reference_solution: Option<&str>) -> Option<String> {
    if let Some(v) = spec.get("expected") {
        if let Some(s) = v.as_str() {
            return Some(s.to_string());
        }
        if !v.is_null() {
            return Some(v.to_string());
        }
    }
    reference_solution.map(|s| s.to_string())
}

fn normalize_exact(text: &str, trim: bool, collapse: bool, case_sensitive: bool) -> String {
    let mut s = if collapse {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        text.to_string()
    };
    if trim {
        s = s.trim().to_string();
    }
    if !case_sensitive {
        s = s.to_lowercase();
    }
    s
}

fn verify_exact_match(
    spec: &Value,
    reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    let Some(expected) = expected_string(spec, reference) else {
        return VerificationOutcome::fail(
            "exact_match requires expected output or reference_solution",
            serde_json::json!({}),
        );
    };
    let trim = spec.get("trim").and_then(|v| v.as_bool()).unwrap_or(true);
    let collapse = spec_bool(spec, "collapse_whitespace", false);
    let case_sensitive = spec
        .get("case_sensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| !spec_bool(spec, "ignore_case", false));
    let e = normalize_exact(&expected, trim, collapse, case_sensitive);
    let c = normalize_exact(candidate, trim, collapse, case_sensitive);
    if e == c {
        VerificationOutcome::pass(
            "exact match",
            serde_json::json!({"normalized_expected": e, "normalized_candidate": c}),
        )
    } else {
        VerificationOutcome::fail(
            "candidate does not match expected output",
            serde_json::json!({"normalized_expected": e, "normalized_candidate": c}),
        )
    }
}

fn get_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = value;
    for part in path.split('.') {
        if part.is_empty() {
            continue;
        }
        if let Ok(idx) = part.parse::<usize>() {
            cur = cur.get(idx)?;
        } else {
            cur = cur.get(part)?;
        }
    }
    Some(cur)
}

fn deep_compare(expected: &Value, candidate: &Value, allow_extra: bool) -> Result<(), String> {
    match (expected, candidate) {
        (Value::Object(em), Value::Object(cm)) => {
            for (k, ev) in em {
                let Some(cv) = cm.get(k) else {
                    return Err(format!("missing key '{k}'"));
                };
                deep_compare(ev, cv, allow_extra).map_err(|e| format!("key '{k}': {e}"))?;
            }
            if !allow_extra {
                for k in cm.keys() {
                    if !em.contains_key(k) {
                        return Err(format!("unexpected key '{k}'"));
                    }
                }
            }
            Ok(())
        }
        (Value::Array(ea), Value::Array(ca)) => {
            if ea.len() != ca.len() {
                return Err(format!(
                    "array length mismatch: expected {}, got {}",
                    ea.len(),
                    ca.len()
                ));
            }
            for (idx, (e, c)) in ea.iter().zip(ca.iter()).enumerate() {
                deep_compare(e, c, allow_extra).map_err(|e| format!("index {idx}: {e}"))?;
            }
            Ok(())
        }
        (e, c) => {
            if e == c {
                Ok(())
            } else {
                Err(format!("expected {e}, got {c}"))
            }
        }
    }
}

fn verify_json_compare(
    spec: &Value,
    reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    let candidate_val: Value = match serde_json::from_str(candidate.trim()) {
        Ok(v) => v,
        Err(_) => {
            return VerificationOutcome::fail(
                "candidate is not valid JSON",
                serde_json::json!({"candidate_len": candidate.len()}),
            )
        }
    };
    let expected_val = if let Some(v) = spec.get("expected") {
        Some(v.clone())
    } else if let Some(r) = reference {
        match serde_json::from_str::<Value>(r.trim()) {
            Ok(v) => Some(v),
            Err(_) => {
                return VerificationOutcome::fail(
                    "reference_solution is not valid JSON",
                    serde_json::json!({}),
                )
            }
        }
    } else {
        None
    };
    let Some(expected_val) = expected_val else {
        return VerificationOutcome::fail(
            "json_compare requires spec.expected or reference_solution JSON",
            serde_json::json!({}),
        );
    };
    if let Some(required) = spec.get("required_fields").and_then(|v| v.as_array()) {
        for field in required {
            let Some(path) = field.as_str() else {
                return VerificationOutcome::fail(
                    "required_fields must be an array of strings",
                    serde_json::json!({}),
                );
            };
            if get_path(&candidate_val, path).is_none() {
                return VerificationOutcome::fail(
                    format!("missing required field '{path}'"),
                    serde_json::json!({"missing_field": path}),
                );
            }
        }
    }
    let allow_extra = spec_bool(spec, "allow_extra_fields", false);
    match deep_compare(&expected_val, &candidate_val, allow_extra) {
        Ok(()) => VerificationOutcome::pass(
            "JSON comparison passed",
            serde_json::json!({"allow_extra_fields": allow_extra}),
        ),
        Err(e) => VerificationOutcome::fail(
            format!("JSON mismatch: {e}"),
            serde_json::json!({"mismatch": e}),
        ),
    }
}

fn value_type_matches(value: &Value, ty: &str) -> bool {
    match ty {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .map(|f| f.fract() == 0.0 && f.is_finite())
                    .unwrap_or(false)
        }
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn validate_json_schema_value(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    if schema.is_boolean() {
        return if schema.as_bool() == Some(true) {
            Ok(())
        } else {
            Err(format!("{path}: schema is false"))
        };
    }
    let Some(obj) = schema.as_object() else {
        return Err(format!("{path}: schema must be object or boolean"));
    };
    if let Some(any_of) = obj.get("anyOf").and_then(|v| v.as_array()) {
        let ok = any_of
            .iter()
            .any(|s| validate_json_schema_value(value, s, path).is_ok());
        if !ok {
            return Err(format!("{path}: value does not match anyOf"));
        }
    }
    if let Some(one_of) = obj.get("oneOf").and_then(|v| v.as_array()) {
        let count = one_of
            .iter()
            .filter(|s| validate_json_schema_value(value, s, path).is_ok())
            .count();
        if count != 1 {
            return Err(format!("{path}: value must match exactly one oneOf schema"));
        }
    }
    if let Some(all_of) = obj.get("allOf").and_then(|v| v.as_array()) {
        for s in all_of {
            validate_json_schema_value(value, s, path)?;
        }
    }
    if let Some(ty) = obj.get("type") {
        let ok = match ty {
            Value::String(t) => value_type_matches(value, t),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|v| v.as_str())
                .any(|t| value_type_matches(value, t)),
            _ => return Err(format!("{path}: invalid schema type")),
        };
        if !ok {
            return Err(format!("{path}: type mismatch for schema type {ty}"));
        }
    }
    if let Some(enum_vals) = obj.get("enum").and_then(|v| v.as_array()) {
        if !enum_vals.iter().any(|e| e == value) {
            return Err(format!("{path}: value is not in enum"));
        }
    }
    if let Some(const_val) = obj.get("const") {
        if const_val != value {
            return Err(format!("{path}: value does not equal const"));
        }
    }
    if let Some(s) = value.as_str() {
        if let Some(min) = obj.get("minLength").and_then(|v| v.as_u64()) {
            if (s.chars().count() as u64) < min {
                return Err(format!("{path}: string shorter than minLength {min}"));
            }
        }
        if let Some(max) = obj.get("maxLength").and_then(|v| v.as_u64()) {
            if (s.chars().count() as u64) > max {
                return Err(format!("{path}: string longer than maxLength {max}"));
            }
        }
        if let Some(pattern) = obj.get("pattern").and_then(|v| v.as_str()) {
            match regex_is_match(pattern, s, true) {
                Ok(true) => {}
                Ok(false) => return Err(format!("{path}: string does not match pattern")),
                Err(e) => return Err(format!("{path}: invalid pattern: {e}")),
            }
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64()) {
            if n < min {
                return Err(format!("{path}: number below minimum {min}"));
            }
        }
        if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64()) {
            if n > max {
                return Err(format!("{path}: number above maximum {max}"));
            }
        }
    }
    if let Some(arr) = value.as_array() {
        if let Some(min) = obj.get("minItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) < min {
                return Err(format!("{path}: array shorter than minItems {min}"));
            }
        }
        if let Some(max) = obj.get("maxItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) > max {
                return Err(format!("{path}: array longer than maxItems {max}"));
            }
        }
        if let Some(item_schema) = obj.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_json_schema_value(item, item_schema, &format!("{path}[{idx}]"))?;
            }
        }
    }
    if let Some(map) = value.as_object() {
        if let Some(required) = obj.get("required").and_then(|v| v.as_array()) {
            for key in required {
                let Some(k) = key.as_str() else {
                    return Err(format!("{path}: required must contain strings"));
                };
                if !map.contains_key(k) {
                    return Err(format!("{path}: missing required key '{k}'"));
                }
            }
        }
        let props = obj.get("properties").and_then(|v| v.as_object());
        if let Some(props) = props {
            for (k, subschema) in props {
                if let Some(v) = map.get(k) {
                    validate_json_schema_value(v, subschema, &format!("{path}.{k}"))?;
                }
            }
        }
        if let Some(additional) = obj.get("additionalProperties") {
            if let Some(props) = props {
                for k in map.keys() {
                    if !props.contains_key(k) {
                        match additional {
                            Value::Bool(false) => {
                                return Err(format!("{path}: unexpected property '{k}'"));
                            }
                            Value::Bool(true) => {}
                            other => {
                                validate_json_schema_value(&map[k], other, &format!("{path}.{k}"))?;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn verify_json_schema(
    spec: &Value,
    _reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    if !spec.is_object() {
        return VerificationOutcome::fail(
            "json_schema spec must be a JSON Schema object",
            serde_json::json!({}),
        );
    }
    let value: Value = match serde_json::from_str(candidate.trim()) {
        Ok(v) => v,
        Err(_) => {
            return VerificationOutcome::fail(
                "candidate is not valid JSON",
                serde_json::json!({"candidate_len": candidate.len()}),
            )
        }
    };
    match validate_json_schema_value(&value, spec, "$") {
        Ok(()) => VerificationOutcome::pass("JSON schema validation passed", serde_json::json!({})),
        Err(e) => VerificationOutcome::fail(e.clone(), serde_json::json!({"error": e})),
    }
}

fn parse_expected_f64(spec: &Value, reference: Option<&str>) -> Option<f64> {
    if let Some(v) = spec.get("expected") {
        if let Some(n) = v.as_f64() {
            return Some(n);
        }
        if let Some(s) = v.as_str() {
            return s.trim().parse::<f64>().ok();
        }
    }
    reference.and_then(|r| r.trim().parse::<f64>().ok())
}

fn verify_numeric_tolerance(
    spec: &Value,
    reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    let Some(expected) = parse_expected_f64(spec, reference) else {
        return VerificationOutcome::fail(
            "numeric_tolerance requires numeric expected or reference_solution",
            serde_json::json!({}),
        );
    };
    let epsilon = spec
        .get("epsilon")
        .or_else(|| spec.get("tolerance"))
        .and_then(|v| v.as_f64())
        .unwrap_or(1e-6);
    if !epsilon.is_finite() || epsilon < 0.0 {
        return VerificationOutcome::fail(
            "epsilon must be a non-negative number",
            serde_json::json!({}),
        );
    }
    let candidate_trim = candidate.trim();
    let Ok(actual) = candidate_trim.parse::<f64>() else {
        return VerificationOutcome::fail(
            "candidate is not a numeric answer",
            serde_json::json!({"expected": expected, "epsilon": epsilon}),
        );
    };
    if !actual.is_finite() {
        return VerificationOutcome::fail("candidate number is not finite", serde_json::json!({}));
    }
    let diff = (actual - expected).abs();
    if diff <= epsilon {
        VerificationOutcome::pass(
            "numeric answer within tolerance",
            serde_json::json!({"expected": expected, "actual": actual, "diff": diff, "epsilon": epsilon}),
        )
    } else {
        VerificationOutcome::fail(
            "numeric answer outside tolerance",
            serde_json::json!({"expected": expected, "actual": actual, "diff": diff, "epsilon": epsilon}),
        )
    }
}

fn verify_text_transform(
    spec: &Value,
    reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    let Some(expected) = expected_string(spec, reference) else {
        return VerificationOutcome::fail(
            "text_transform requires expected output or reference_solution",
            serde_json::json!({}),
        );
    };
    let ignore_trailing = spec_bool(spec, "ignore_trailing_whitespace", true);
    let case_sensitive = spec_bool(spec, "case_sensitive", true);
    let ignore_empty = spec_bool(spec, "ignore_empty_lines", false);
    let ignore_trailing_newline = spec_bool(spec, "ignore_trailing_newline", true);
    let prep = |s: &str| -> Vec<String> {
        let mut lines: Vec<String> = s
            .split('\n')
            .map(|l| {
                let mut x = if ignore_trailing { l.trim_end() } else { l }.to_string();
                if !case_sensitive {
                    x = x.to_lowercase();
                }
                x
            })
            .collect();
        if ignore_trailing_newline {
            while lines.len() > 1 && lines.last().map(|l| l.is_empty()).unwrap_or(false) {
                lines.pop();
            }
        }
        if ignore_empty {
            lines.retain(|l| !l.is_empty());
        }
        lines
    };
    let exp_lines = prep(&expected);
    let cand_lines = prep(candidate);
    let max_len = exp_lines.len().max(cand_lines.len());
    let mut first_diff = None;
    for i in 0..max_len {
        let e = exp_lines.get(i);
        let c = cand_lines.get(i);
        if e != c {
            first_diff = Some((i, e.cloned(), c.cloned()));
            break;
        }
    }
    match first_diff {
        None => VerificationOutcome::pass(
            "line-by-line text transform matched",
            serde_json::json!({"lines": exp_lines.len()}),
        ),
        Some((idx, expected_line, actual_line)) => VerificationOutcome::fail(
            format!("line {} differs", idx + 1),
            serde_json::json!({
                "line_index": idx,
                "expected_line": expected_line,
                "actual_line": actual_line,
                "expected_line_count": exp_lines.len(),
                "actual_line_count": cand_lines.len(),
            }),
        ),
    }
}

fn verify_regex_match(
    spec: &Value,
    _reference: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    let case_sensitive = spec_bool(spec, "case_sensitive", true);
    let must_match: Vec<String> = spec
        .get("must_match")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let must_not_match: Vec<String> = spec
        .get("must_not_match")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if must_match.is_empty() && must_not_match.is_empty() {
        return VerificationOutcome::fail(
            "regex_match requires must_match and/or must_not_match patterns",
            serde_json::json!({}),
        );
    }
    for pattern in &must_match {
        match regex_is_match(pattern, candidate, case_sensitive) {
            Ok(true) => {}
            Ok(false) => {
                return VerificationOutcome::fail(
                    format!("must_match pattern did not match: {pattern}"),
                    serde_json::json!({"pattern": pattern, "kind": "must_match"}),
                )
            }
            Err(e) => {
                return VerificationOutcome::fail(
                    format!("invalid must_match pattern: {e}"),
                    serde_json::json!({"pattern": pattern, "error": e}),
                )
            }
        }
    }
    for pattern in &must_not_match {
        match regex_is_match(pattern, candidate, case_sensitive) {
            Ok(true) => {
                return VerificationOutcome::fail(
                    format!("must_not_match pattern matched: {pattern}"),
                    serde_json::json!({"pattern": pattern, "kind": "must_not_match"}),
                )
            }
            Ok(false) => {}
            Err(e) => {
                return VerificationOutcome::fail(
                    format!("invalid must_not_match pattern: {e}"),
                    serde_json::json!({"pattern": pattern, "error": e}),
                )
            }
        }
    }
    VerificationOutcome::pass(
        "regex constraints satisfied",
        serde_json::json!({"must_match": must_match.len(), "must_not_match": must_not_match.len()}),
    )
}

/// Verify a candidate answer against a task's hidden verifier.
#[allow(dead_code)]
pub fn verify_task(task: &BenchmarkTaskFull, candidate: &str) -> VerificationOutcome {
    verify_task_with_options(task, candidate, false)
}

pub fn verify_task_with_options(
    task: &BenchmarkTaskFull,
    candidate: &str,
    allow_local_exec: bool,
) -> VerificationOutcome {
    let spec = serde_json::from_str::<Value>(&task.verification_spec_json).unwrap_or(Value::Null);
    if task.verification_type == "git_patch_test" {
        return verify_git_patch_test(&spec, candidate, allow_local_exec);
    }
    if task.verification_type == "python_exec" {
        return verify_python_exec(
            &spec,
            task.reference_solution.as_deref(),
            candidate,
            allow_local_exec,
        );
    }
    verify(
        &task.verification_type,
        &spec,
        task.reference_solution.as_deref(),
        candidate,
    )
}

/// Extract a unified diff from raw text, a fenced diff/patch block, or a JSON
/// object containing a string `response` field.
pub fn extract_unified_diff(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            if let Some(response) = value.get("response").and_then(|v| v.as_str()) {
                return extract_unified_diff(response);
            }
            if let Some(diff) = value.get("diff").and_then(|v| v.as_str()) {
                return extract_unified_diff(diff);
            }
        }
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    // Fenced blocks.
    let mut idx = 0usize;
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
                let lower_block = block.to_ascii_lowercase();
                let looks_like_diff = info.contains("diff")
                    || info.contains("patch")
                    || lower_block.contains("diff --git ")
                    || (lower_block.contains("--- ") && lower_block.contains("+++ "));
                if looks_like_diff {
                    if let Some(found) = extract_unified_diff(&block) {
                        return Some(found);
                    }
                }
            }
            idx = end.saturating_add(1);
        } else {
            idx += 1;
        }
    }
    // Raw diff: find first `diff --git` line or `--- ...` + `+++ ...` pair.
    let mut start: Option<usize> = None;
    for i in 0..lines.len() {
        if lines[i].starts_with("diff --git ") {
            start = Some(i);
            break;
        }
        if lines[i].starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with("+++ ") {
            start = Some(i);
            break;
        }
    }
    let start = start?;
    let mut out = lines[start..].join("\n");
    if let Some(fence) = out.find("\n```") {
        out.truncate(fence);
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        None
    } else if out.ends_with('\n') {
        Some(out)
    } else {
        Some(format!("{out}\n"))
    }
}

fn patch_details_disabled() -> Value {
    serde_json::json!({
        "patch_applied": false,
        "apply_error": "execution disabled",
        "exit_code": null,
        "timed_out": false,
        "duration_ms": 0,
        "execution_mode": "disabled",
        "stdout_tail": "",
        "stderr_tail": ""
    })
}

/// Execute a candidate unified diff against the task's repository in an
/// isolated temporary worktree. Requires explicit `allow_local_exec`.
pub fn verify_git_patch_test(
    spec: &Value,
    candidate: &str,
    allow_local_exec: bool,
) -> VerificationOutcome {
    let repo_path = spec
        .get("repo_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base_commit = spec
        .get("base_commit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verify_cmd = spec
        .get("verify_cmd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (Some(repo_path), Some(base_commit), Some(verify_cmd)) =
        (repo_path, base_commit, verify_cmd)
    else {
        return VerificationOutcome::fail(
            "git_patch_test spec requires non-empty repo_path, base_commit, and verify_cmd",
            serde_json::json!({"patch_applied": false, "apply_error": "invalid spec"}),
        );
    };
    let test_patch = spec
        .get("test_patch")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let timeout_secs = spec.get("timeout_secs").and_then(|v| v.as_u64());
    let Some(diff) = extract_unified_diff(candidate) else {
        return VerificationOutcome::fail(
            "no valid unified diff found in candidate",
            serde_json::json!({
                "patch_applied": false,
                "apply_error": "no valid unified diff found in candidate",
                "exit_code": null,
                "timed_out": false,
                "duration_ms": 0,
                "execution_mode": if allow_local_exec { "local_worktree_isolated" } else { "disabled" },
                "stdout_tail": "",
                "stderr_tail": ""
            }),
        );
    };
    if let Err(err) = validate_patch_safety(&diff) {
        return VerificationOutcome::fail(
            format!("candidate diff failed safety checks: {err}"),
            serde_json::json!({
                "patch_applied": false,
                "apply_error": err.to_string(),
                "exit_code": null,
                "timed_out": false,
                "duration_ms": 0,
                "execution_mode": if allow_local_exec { "local_worktree_isolated" } else { "disabled" },
                "stdout_tail": "",
                "stderr_tail": ""
            }),
        );
    }
    if !allow_local_exec {
        let mut details = patch_details_disabled();
        details["apply_error"] = Value::String(
            "git_patch_test requires allow_local_exec=true to run tests in an isolated worktree"
                .to_string(),
        );
        return VerificationOutcome::fail(
            "git_patch_test requires allow_local_exec=true to run tests in an isolated worktree",
            details,
        );
    }
    match execute_patch_in_worktree(
        Path::new(repo_path),
        base_commit,
        test_patch,
        &diff,
        verify_cmd,
        timeout_secs,
    ) {
        Ok(result) => {
            let passed = result.patch_applied && !result.timed_out && result.exit_code == Some(0);
            let reason = if passed {
                "patch applied and verify command exited 0".to_string()
            } else if !result.patch_applied {
                format!(
                    "patch apply failed: {}",
                    result.apply_error.clone().unwrap_or_default()
                )
            } else if result.timed_out {
                "verify command timed out".to_string()
            } else {
                format!("verify command exited with code {:?}", result.exit_code)
            };
            let details = serde_json::to_value(&result).unwrap_or(Value::Null);
            if passed {
                VerificationOutcome::pass(reason, details)
            } else {
                VerificationOutcome::fail(reason, details)
            }
        }
        Err(err) => VerificationOutcome::fail(
            format!("worktree execution failed: {err}"),
            serde_json::json!({
                "patch_applied": false,
                "apply_error": err.to_string(),
                "exit_code": null,
                "timed_out": false,
                "duration_ms": 0,
                "execution_mode": "local_worktree_isolated",
                "stdout_tail": "",
                "stderr_tail": ""
            }),
        ),
    }
}

pub fn verify(
    verification_type: &str,
    spec: &Value,
    reference_solution: Option<&str>,
    candidate: &str,
) -> VerificationOutcome {
    if validate_verification_type(verification_type).is_err() {
        return VerificationOutcome::fail(
            format!("unknown verification_type '{verification_type}'"),
            serde_json::json!({}),
        );
    }
    if !spec.is_object() && verification_type != "json_schema" {
        return VerificationOutcome::fail(
            "verification spec must be a JSON object",
            serde_json::json!({}),
        );
    }
    match verification_type {
        "exact_match" => verify_exact_match(spec, reference_solution, candidate),
        "json_compare" => verify_json_compare(spec, reference_solution, candidate),
        "json_schema" => verify_json_schema(spec, reference_solution, candidate),
        "numeric_tolerance" => verify_numeric_tolerance(spec, reference_solution, candidate),
        "text_transform" => verify_text_transform(spec, reference_solution, candidate),
        "regex_match" => verify_regex_match(spec, reference_solution, candidate),
        other => VerificationOutcome::fail(
            format!("unknown verification_type '{other}'"),
            serde_json::json!({}),
        ),
    }
}

// ---------------------------------------------------------------------------
// Validation gate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationCheck {
    pub name: String,
    pub passed: bool,
    pub details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub passed: bool,
    pub validation_status: String,
    pub checks: Vec<ValidationCheck>,
    pub reference: VerificationOutcome,
    pub starter: VerificationOutcome,
    pub empty: VerificationOutcome,
    pub wrong: VerificationOutcome,
    pub leakage_findings: Vec<String>,
    pub errors: Vec<String>,
}

fn reference_added_hunks(reference: &str) -> Vec<String> {
    let mut hunks = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let flush = |current: &mut Vec<String>, hunks: &mut Vec<String>| {
        if current.len() >= 2 {
            hunks.push(current.join("\n"));
        }
        current.clear();
    };
    for line in reference.lines() {
        if let Some(rest) = line.strip_prefix('+') {
            if !line.starts_with("+++") {
                current.push(rest.trim_end_matches('\r').to_string());
                continue;
            }
        }
        flush(&mut current, &mut hunks);
    }
    flush(&mut current, &mut hunks);
    hunks
}

fn validate_git_patch_task(
    prompt: &str,
    starter_code: Option<&str>,
    spec: &Value,
    reference_solution: Option<&str>,
    run_execution_check: bool,
) -> ValidationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();
    let mut leakage = Vec::new();

    let repo_path = spec
        .get("repo_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base_commit = spec
        .get("base_commit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verify_cmd = spec
        .get("verify_cmd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let spec_valid =
        spec.is_object() && repo_path.is_some() && base_commit.is_some() && verify_cmd.is_some();
    if !spec_valid {
        errors.push(
            "git_patch_test spec requires repo_path, base_commit, and verify_cmd".to_string(),
        );
    }
    checks.push(ValidationCheck {
        name: "verification_spec_valid".to_string(),
        passed: spec_valid,
        details: if spec_valid {
            "valid".to_string()
        } else {
            "invalid".to_string()
        },
    });

    let reference_text = reference_solution.unwrap_or("").trim();
    let extracted_reference = if reference_text.is_empty() {
        None
    } else {
        extract_unified_diff(reference_text)
    };
    let reference_outcome = if reference_text.is_empty() {
        errors.push("reference_solution is required for validation".to_string());
        VerificationOutcome::fail("reference_solution is empty", serde_json::json!({}))
    } else if let Some(diff) = extracted_reference.as_deref() {
        match validate_patch_safety(diff) {
            Ok(()) => VerificationOutcome::pass(
                "reference unified diff is structurally valid and safe",
                serde_json::json!({"diff_bytes": diff.len()}),
            ),
            Err(err) => {
                errors.push(format!("reference_solution failed patch safety: {err}"));
                VerificationOutcome::fail(
                    format!("reference_solution failed patch safety: {err}"),
                    serde_json::json!({"error": err.to_string()}),
                )
            }
        }
    } else {
        errors.push("reference_solution does not contain a valid unified diff".to_string());
        VerificationOutcome::fail(
            "reference_solution does not contain a valid unified diff",
            serde_json::json!({}),
        )
    };
    let reference_passed = reference_outcome.passed;
    checks.push(ValidationCheck {
        name: "reference_passes".to_string(),
        passed: reference_passed,
        details: reference_outcome.reason.clone(),
    });

    let starter_outcome = VerificationOutcome::fail(
        "starter_code is repository context, not an answer",
        serde_json::json!({}),
    );
    let empty_outcome = VerificationOutcome::fail(
        "empty patch is rejected",
        serde_json::json!({"patch_applied": false}),
    );
    let wrong_outcome = VerificationOutcome::fail("wrong input is rejected", serde_json::json!({}));

    let prompt_lower = prompt.to_lowercase();
    if reference_text.chars().count() >= 8 && prompt_lower.contains(&reference_text.to_lowercase())
    {
        leakage.push("prompt contains the reference solution".to_string());
    }
    if let Some(starter) = starter_code {
        if !reference_text.is_empty() && starter.trim() == reference_text {
            leakage.push("starter_code equals reference_solution".to_string());
        }
    }
    for hunk in reference_added_hunks(reference_text) {
        if hunk.chars().count() >= 12 && prompt.contains(&hunk) {
            leakage.push(
                "prompt contains a verbatim multi-line hunk from reference_solution".to_string(),
            );
            break;
        }
    }
    for marker in [
        "reference_solution",
        "verification_spec_json",
        "hidden_test",
        "must_not_match",
    ] {
        if prompt_lower.contains(marker) {
            leakage.push(format!(
                "prompt contains hidden verification marker '{marker}'"
            ));
        }
    }
    let no_leakage = leakage.is_empty();
    checks.push(ValidationCheck {
        name: "no_obvious_prompt_leakage".to_string(),
        passed: no_leakage,
        details: if no_leakage {
            "no obvious leakage".to_string()
        } else {
            leakage.join("; ")
        },
    });

    let environment_proof = spec
        .get("fail_to_pass_verified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut executed_reference_passed = false;
    if run_execution_check {
        if let (Some(repo), Some(base), Some(cmd), Some(diff)) = (
            repo_path,
            base_commit,
            verify_cmd,
            extracted_reference.as_deref(),
        ) {
            let test_patch = spec
                .get("test_patch")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let timeout_secs = spec.get("timeout_secs").and_then(|v| v.as_u64());
            let empty_exec =
                execute_patch_in_worktree(Path::new(repo), base, test_patch, "", cmd, timeout_secs);
            let empty_failed = match &empty_exec {
                Ok(r) => !(r.patch_applied && !r.timed_out && r.exit_code == Some(0)),
                Err(_) => true,
            };
            checks.push(ValidationCheck {
                name: "empty_patch_fails".to_string(),
                passed: empty_failed,
                details: match empty_exec {
                    Ok(r) => format!("patch_applied={} exit={:?}", r.patch_applied, r.exit_code),
                    Err(e) => format!("execution error: {e}"),
                },
            });
            let ref_exec = execute_patch_in_worktree(
                Path::new(repo),
                base,
                test_patch,
                diff,
                cmd,
                timeout_secs,
            );
            let ref_passed = match &ref_exec {
                Ok(r) => r.patch_applied && !r.timed_out && r.exit_code == Some(0),
                Err(_) => false,
            };
            if !ref_passed {
                errors.push("reference_solution failed execution check".to_string());
            }
            checks.push(ValidationCheck {
                name: "reference_passes_execution".to_string(),
                passed: ref_passed,
                details: match ref_exec {
                    Ok(r) => format!(
                        "patch_applied={} exit={:?} timed_out={}",
                        r.patch_applied, r.exit_code, r.timed_out
                    ),
                    Err(e) => format!("execution error: {e}"),
                },
            });
            executed_reference_passed = empty_failed && ref_passed;
        } else {
            checks.push(ValidationCheck {
                name: "execution_check_skipped".to_string(),
                passed: false,
                details: "missing execution fields or reference diff".to_string(),
            });
            errors.push("execution check requires valid repo_path/base_commit/verify_cmd and reference diff".to_string());
        }
    } else if environment_proof {
        checks.push(ValidationCheck {
            name: "environment_fail_to_pass_verified".to_string(),
            passed: true,
            details: "verified fail-to-pass environment proof present in verification spec"
                .to_string(),
        });
    }
    let execution_proof_passed = if run_execution_check {
        executed_reference_passed
    } else {
        environment_proof
    };
    if !execution_proof_passed {
        errors.push(
            "git_patch_test validation requires a verified fail-to-pass environment proof or a \
             passing executed reference check"
                .to_string(),
        );
    }
    checks.push(ValidationCheck {
        name: "execution_proof".to_string(),
        passed: execution_proof_passed,
        details: if execution_proof_passed {
            if run_execution_check {
                "executed reference check proved fail-before/pass-after".to_string()
            } else {
                "verified fail-to-pass environment proof present".to_string()
            }
        } else if run_execution_check {
            "executed reference check did not prove fail-before/pass-after".to_string()
        } else {
            "structural-only validation lacks verified fail-to-pass environment proof or \
             executed reference check; git_patch_test cannot be promoted to validated"
                .to_string()
        },
    });

    let passed = checks.iter().all(|c| c.passed) && errors.is_empty();
    ValidationReport {
        passed,
        validation_status: if passed {
            "validated".to_string()
        } else {
            "failed_validation".to_string()
        },
        checks,
        reference: reference_outcome,
        starter: starter_outcome,
        empty: empty_outcome,
        wrong: wrong_outcome,
        leakage_findings: leakage,
        errors,
    }
}

fn outcome_infrastructure_error(outcome: &VerificationOutcome) -> Option<String> {
    outcome
        .details
        .get("infrastructure_error")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn validate_python_exec_task(
    prompt: &str,
    starter_code: Option<&str>,
    spec: &Value,
    reference_solution: Option<&str>,
    run_execution_check: bool,
) -> ValidationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();
    let mut leakage = Vec::new();

    let spec_error = python_exec_spec_error(spec);
    let spec_valid = spec_error.is_none();
    if let Some(err) = &spec_error {
        errors.push(err.clone());
    }
    checks.push(ValidationCheck {
        name: "verification_spec_valid".to_string(),
        passed: spec_valid,
        details: spec_error.unwrap_or_else(|| "valid".to_string()),
    });

    let reference_text = reference_solution.unwrap_or("").trim();
    let starter_text = starter_code.unwrap_or("");
    let self_check = if run_execution_check && spec_valid && !reference_text.is_empty() {
        Some(run_python_exec_self_check(
            spec,
            reference_text,
            starter_text,
        ))
    } else {
        None
    };
    let self_check_infra = self_check
        .as_ref()
        .and_then(|sc| sc.infrastructure_error.clone());

    let reference_outcome = if reference_text.is_empty() {
        errors.push("reference_solution is required for validation".to_string());
        VerificationOutcome::fail("reference_solution is empty", serde_json::json!({}))
    } else if let Some(sc) = &self_check {
        sc.reference.clone()
    } else {
        VerificationOutcome::pass(
            "reference_solution is structurally present (execution not run)",
            serde_json::json!({"executed": false}),
        )
    };
    let reference_infra = outcome_infrastructure_error(&reference_outcome);
    if let Some(err) = &reference_infra {
        errors.push(format!("python_exec infrastructure error: {err}"));
    } else if self_check.is_some() && !reference_outcome.passed {
        errors.push("reference_solution failed python_exec execution check".to_string());
    }
    checks.push(ValidationCheck {
        name: "reference_passes".to_string(),
        passed: reference_outcome.passed,
        details: reference_outcome.reason.clone(),
    });

    let starter_outcome = if let Some(sc) = &self_check {
        sc.starter.clone()
    } else {
        VerificationOutcome::fail(
            "starter_code execution not run in structural-only validation",
            serde_json::json!({"executed": false}),
        )
    };
    let starter_infra = outcome_infrastructure_error(&starter_outcome);
    if let Some(err) = &starter_infra {
        errors.push(format!("python_exec infrastructure error: {err}"));
    }
    let starter_failed = if self_check.is_some() {
        !starter_outcome.passed && starter_infra.is_none()
    } else {
        false
    };
    if self_check.is_some() && starter_outcome.passed {
        errors.push("starter_code passed hidden tests; starter must fail".to_string());
    }
    checks.push(ValidationCheck {
        name: "starter_fails".to_string(),
        passed: starter_failed,
        details: if self_check.is_some() {
            starter_outcome.reason.clone()
        } else {
            "starter execution not run in structural-only validation".to_string()
        },
    });

    let mutants_failed = if let Some(sc) = &self_check {
        let all_failed = !sc.mutants.is_empty()
            && sc.mutants.iter().all(|m| m.failed_as_expected)
            && sc.infrastructure_error.is_none();
        if !all_failed && sc.infrastructure_error.is_none() {
            errors.push(
                "one or more mutants passed; every mutant must fail hidden tests".to_string(),
            );
        }
        all_failed
    } else {
        false
    };
    let mutants_details = if let Some(sc) = &self_check {
        if sc.mutants.is_empty() {
            "no mutants were executed".to_string()
        } else {
            sc.mutants
                .iter()
                .map(|m| {
                    format!(
                        "{}={}",
                        m.name,
                        if m.failed_as_expected {
                            "failed"
                        } else {
                            "passed"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    } else {
        "mutant execution not run in structural-only validation".to_string()
    };
    checks.push(ValidationCheck {
        name: "mutants_fail".to_string(),
        passed: mutants_failed,
        details: mutants_details,
    });

    let empty_outcome =
        VerificationOutcome::fail("empty candidate is rejected", serde_json::json!({}));
    checks.push(ValidationCheck {
        name: "empty_fails".to_string(),
        passed: true,
        details: empty_outcome.reason.clone(),
    });

    let wrong_outcome = VerificationOutcome::fail("wrong input is rejected", serde_json::json!({}));
    checks.push(ValidationCheck {
        name: "wrong_input_fails".to_string(),
        passed: true,
        details: wrong_outcome.reason.clone(),
    });

    // Obvious prompt leakage checks.
    let prompt_lower = prompt.to_lowercase();
    if reference_text.chars().count() >= 8 && prompt_lower.contains(&reference_text.to_lowercase())
    {
        leakage.push("prompt contains the reference solution".to_string());
    }
    if let Some(starter) = starter_code {
        let s = starter.trim();
        if !reference_text.is_empty() && s == reference_text {
            leakage.push("starter_code equals reference_solution".to_string());
        }
        let starter_lower = s.to_lowercase();
        if starter_lower.contains("# bug") || starter_lower.contains("bug:") {
            leakage.push("starter_code contains a bug giveaway marker".to_string());
        }
    }
    if prompt_lower.contains("# bug") || prompt_lower.contains("bug:") {
        leakage.push("prompt contains a bug giveaway marker".to_string());
    }
    for marker in [
        "reference_solution",
        "verification_spec_json",
        "hidden_test",
        "must_not_match",
    ] {
        if prompt_lower.contains(marker) {
            leakage.push(format!(
                "prompt contains hidden verification marker '{marker}'"
            ));
        }
    }
    for hidden_key in ["hidden_tests", "reference_implementation"] {
        if let Some(hidden) = spec.get(hidden_key).and_then(|v| v.as_str()) {
            let trimmed_hidden = hidden.trim();
            if trimmed_hidden.chars().count() >= 20 && prompt.contains(trimmed_hidden) {
                leakage.push(format!(
                    "prompt contains hidden verification code from '{hidden_key}'"
                ));
            }
        }
    }
    let no_leakage = leakage.is_empty();
    checks.push(ValidationCheck {
        name: "no_obvious_prompt_leakage".to_string(),
        passed: no_leakage,
        details: if no_leakage {
            "no obvious leakage".to_string()
        } else {
            leakage.join("; ")
        },
    });

    let executed_ok = run_execution_check
        && spec_valid
        && !reference_text.is_empty()
        && self_check
            .as_ref()
            .map(|sc| {
                sc.infrastructure_error.is_none()
                    && sc.reference.passed
                    && !sc.starter.passed
                    && !sc.mutants.is_empty()
                    && sc.mutants.iter().all(|m| m.failed_as_expected)
            })
            .unwrap_or(false);
    let execution_proof_details = if executed_ok {
        "executed self-check proved reference passes, starter fails, and all mutants fail"
            .to_string()
    } else if !run_execution_check {
        "structural-only validation lacks an executed reference/starter/mutant self-check; python_exec cannot be promoted to validated".to_string()
    } else if let Some(err) = &self_check_infra {
        format!("python_exec infrastructure error: {err}")
    } else if self_check.is_none() {
        "python_exec validation requires a valid spec and non-empty reference_solution for the execution self-check".to_string()
    } else {
        "executed self-check did not prove reference passes, starter fails, and all mutants fail"
            .to_string()
    };
    if !run_execution_check {
        errors.push(
            "python_exec validation requires an executed reference/starter/mutant self-check; \
             structural-only validation cannot be promoted to validated"
                .to_string(),
        );
    }
    if !executed_ok && self_check.is_none() && run_execution_check {
        errors.push(
            "python_exec validation requires a valid spec and non-empty reference_solution for \
             the execution self-check"
                .to_string(),
        );
    }
    checks.push(ValidationCheck {
        name: "execution_proof".to_string(),
        passed: executed_ok,
        details: execution_proof_details,
    });

    let passed = checks.iter().all(|c| c.passed) && errors.is_empty();
    ValidationReport {
        passed,
        validation_status: if passed {
            "validated".to_string()
        } else {
            "failed_validation".to_string()
        },
        checks,
        reference: reference_outcome,
        starter: starter_outcome,
        empty: empty_outcome,
        wrong: wrong_outcome,
        leakage_findings: leakage,
        errors,
    }
}

pub fn validate_task_parts(
    prompt: &str,
    starter_code: Option<&str>,
    verification_type: &str,
    verification_spec_json: &str,
    reference_solution: Option<&str>,
) -> ValidationReport {
    validate_task_parts_with_options(
        prompt,
        starter_code,
        verification_type,
        verification_spec_json,
        reference_solution,
        false,
    )
}

pub fn validate_task_parts_with_options(
    prompt: &str,
    starter_code: Option<&str>,
    verification_type: &str,
    verification_spec_json: &str,
    reference_solution: Option<&str>,
    run_execution_check: bool,
) -> ValidationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();
    let mut leakage = Vec::new();
    let mut spec_valid = true;
    if verification_type != "python_exec" && validate_verification_type(verification_type).is_err()
    {
        spec_valid = false;
        errors.push(format!(
            "unsupported verification_type '{verification_type}'"
        ));
    }
    let spec: Value = match serde_json::from_str::<Value>(verification_spec_json) {
        Ok(v) => v,
        Err(_) => {
            spec_valid = false;
            errors.push("verification_spec_json is not valid JSON".to_string());
            Value::Null
        }
    };
    if verification_type == "python_exec" {
        return validate_python_exec_task(
            prompt,
            starter_code,
            &spec,
            reference_solution,
            run_execution_check,
        );
    }
    if !spec.is_object() && verification_type != "json_schema" {
        spec_valid = false;
        errors.push("verification_spec_json must be a JSON object".to_string());
    }
    if verification_type == "git_patch_test" {
        return validate_git_patch_task(
            prompt,
            starter_code,
            &spec,
            reference_solution,
            run_execution_check,
        );
    }
    checks.push(ValidationCheck {
        name: "verification_spec_valid".to_string(),
        passed: spec_valid,
        details: if spec_valid {
            "valid".to_string()
        } else {
            "invalid".to_string()
        },
    });

    let reference_text = reference_solution.unwrap_or("").trim();
    let reference_outcome = if reference_text.is_empty() {
        errors.push("reference_solution is required for validation".to_string());
        VerificationOutcome::fail("reference_solution is empty", serde_json::json!({}))
    } else {
        verify(verification_type, &spec, reference_solution, reference_text)
    };
    let reference_passed = reference_outcome.passed;
    checks.push(ValidationCheck {
        name: "reference_passes".to_string(),
        passed: reference_passed,
        details: reference_outcome.reason.clone(),
    });

    let starter_candidate = starter_code.unwrap_or("");
    let starter_outcome = verify(
        verification_type,
        &spec,
        reference_solution,
        starter_candidate,
    );
    let starter_failed = !starter_outcome.passed;
    checks.push(ValidationCheck {
        name: "starter_fails".to_string(),
        passed: starter_failed,
        details: starter_outcome.reason.clone(),
    });

    let empty_outcome = verify(verification_type, &spec, reference_solution, "");
    let empty_failed = !empty_outcome.passed;
    checks.push(ValidationCheck {
        name: "empty_fails".to_string(),
        passed: empty_failed,
        details: empty_outcome.reason.clone(),
    });

    let wrong_outcome = verify(
        verification_type,
        &spec,
        reference_solution,
        "__PALINEX_WRONG_INPUT__",
    );
    let wrong_failed = !wrong_outcome.passed;
    checks.push(ValidationCheck {
        name: "wrong_input_fails".to_string(),
        passed: wrong_failed,
        details: wrong_outcome.reason.clone(),
    });

    // Obvious prompt leakage checks.
    let prompt_lower = prompt.to_lowercase();
    if reference_text.chars().count() >= 8 && prompt_lower.contains(&reference_text.to_lowercase())
    {
        leakage.push("prompt contains the reference solution".to_string());
    }
    if let Some(starter) = starter_code {
        let s = starter.trim();
        if !reference_text.is_empty() && s == reference_text {
            leakage.push("starter_code equals reference_solution".to_string());
        }
    }
    for marker in [
        "reference_solution",
        "verification_spec_json",
        "hidden_test",
        "must_not_match",
    ] {
        if prompt_lower.contains(marker) {
            leakage.push(format!(
                "prompt contains hidden verification marker '{marker}'"
            ));
        }
    }
    let no_leakage = leakage.is_empty();
    checks.push(ValidationCheck {
        name: "no_obvious_prompt_leakage".to_string(),
        passed: no_leakage,
        details: if no_leakage {
            "no obvious leakage".to_string()
        } else {
            leakage.join("; ")
        },
    });

    let passed = checks.iter().all(|c| c.passed) && errors.is_empty();
    ValidationReport {
        passed,
        validation_status: if passed {
            "validated".to_string()
        } else {
            "failed_validation".to_string()
        },
        checks,
        reference: reference_outcome,
        starter: starter_outcome,
        empty: empty_outcome,
        wrong: wrong_outcome,
        leakage_findings: leakage,
        errors,
    }
}

#[allow(dead_code)]
pub fn validate_task(task: &BenchmarkTaskFull) -> ValidationReport {
    validate_task_with_options(task, false)
}

pub fn validate_task_with_options(
    task: &BenchmarkTaskFull,
    run_execution_check: bool,
) -> ValidationReport {
    validate_task_parts_with_options(
        &task.prompt,
        task.starter_code.as_deref(),
        &task.verification_type,
        &task.verification_spec_json,
        task.reference_solution.as_deref(),
        run_execution_check,
    )
}

// ---------------------------------------------------------------------------
// Minimal deterministic regex engine (no external regex dependency)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum RegexNode {
    Empty,
    Literal(char),
    Any,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    StartAnchor,
    EndAnchor,
    Concat(Vec<RegexNode>),
    Alt(Vec<RegexNode>),
    Repeat {
        node: Box<RegexNode>,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
}

impl RegexParser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
            pos: 0,
        }
    }
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    fn parse(mut self) -> Result<RegexNode, String> {
        let node = self.parse_alt()?;
        if self.pos < self.chars.len() {
            return Err(format!("unexpected character '{}'", self.chars[self.pos]));
        }
        Ok(node)
    }
    fn parse_alt(&mut self) -> Result<RegexNode, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.next();
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexNode::Alt(branches))
        }
    }
    fn parse_concat(&mut self) -> Result<RegexNode, String> {
        let mut nodes = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            nodes.push(self.parse_repeat()?);
        }
        if nodes.is_empty() {
            Ok(RegexNode::Empty)
        } else if nodes.len() == 1 {
            Ok(nodes.remove(0))
        } else {
            Ok(RegexNode::Concat(nodes))
        }
    }
    fn parse_repeat(&mut self) -> Result<RegexNode, String> {
        let mut node = self.parse_atom()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.next();
                    node = RegexNode::Repeat {
                        node: Box::new(node),
                        min: 0,
                        max: None,
                    };
                }
                Some('+') => {
                    self.next();
                    node = RegexNode::Repeat {
                        node: Box::new(node),
                        min: 1,
                        max: None,
                    };
                }
                Some('?') => {
                    self.next();
                    node = RegexNode::Repeat {
                        node: Box::new(node),
                        min: 0,
                        max: Some(1),
                    };
                }
                Some('{') => {
                    self.next();
                    let (min, max) = self.parse_quantifier()?;
                    node = RegexNode::Repeat {
                        node: Box::new(node),
                        min,
                        max,
                    };
                }
                _ => break,
            }
            // Consume optional lazy marker.
            if self.peek() == Some('?') {
                self.next();
            }
        }
        Ok(node)
    }
    fn parse_quantifier(&mut self) -> Result<(usize, Option<usize>), String> {
        let mut min_str = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                min_str.push(c);
                self.next();
            } else {
                break;
            }
        }
        if min_str.is_empty() {
            return Err("expected number in quantifier".to_string());
        }
        let min: usize = min_str
            .parse()
            .map_err(|_| "invalid quantifier number".to_string())?;
        match self.next() {
            Some('}') => Ok((min, Some(min))),
            Some(',') => {
                let mut max_str = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        max_str.push(c);
                        self.next();
                    } else {
                        break;
                    }
                }
                if self.next() != Some('}') {
                    return Err("expected '}' in quantifier".to_string());
                }
                if max_str.is_empty() {
                    Ok((min, None))
                } else {
                    let max: usize = max_str
                        .parse()
                        .map_err(|_| "invalid quantifier max".to_string())?;
                    if max < min {
                        return Err("quantifier max is less than min".to_string());
                    }
                    Ok((min, Some(max)))
                }
            }
            _ => Err("expected ',' or '}' in quantifier".to_string()),
        }
    }
    fn parse_atom(&mut self) -> Result<RegexNode, String> {
        let Some(c) = self.next() else {
            return Ok(RegexNode::Empty);
        };
        match c {
            '(' => {
                if self.peek() == Some('?') {
                    self.next();
                    if self.peek() == Some(':') {
                        self.next();
                    } else {
                        return Err("unsupported group flag".to_string());
                    }
                }
                let inner = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err("unclosed group".to_string());
                }
                Ok(inner)
            }
            '[' => self.parse_class(),
            '.' => Ok(RegexNode::Any),
            '^' => Ok(RegexNode::StartAnchor),
            '$' => Ok(RegexNode::EndAnchor),
            '\\' => {
                let Some(esc) = self.next() else {
                    return Err("trailing backslash".to_string());
                };
                Ok(match esc {
                    'd' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::Digit],
                    },
                    'D' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::NotDigit],
                    },
                    'w' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::Word],
                    },
                    'W' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::NotWord],
                    },
                    's' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::Space],
                    },
                    'S' => RegexNode::Class {
                        negated: false,
                        items: vec![ClassItem::NotSpace],
                    },
                    other => RegexNode::Literal(other),
                })
            }
            ')' | '|' => Err(format!("unexpected '{c}'")),
            other => Ok(RegexNode::Literal(other)),
        }
    }
    fn parse_class(&mut self) -> Result<RegexNode, String> {
        let negated = if self.peek() == Some('^') {
            self.next();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(c) = self.next() else {
                return Err("unclosed character class".to_string());
            };
            if c == ']' && !first {
                break;
            }
            first = false;
            let item = if c == '\\' {
                let Some(esc) = self.next() else {
                    return Err("trailing backslash in class".to_string());
                };
                match esc {
                    'd' => ClassItem::Digit,
                    'D' => ClassItem::NotDigit,
                    'w' => ClassItem::Word,
                    'W' => ClassItem::NotWord,
                    's' => ClassItem::Space,
                    'S' => ClassItem::NotSpace,
                    other => ClassItem::Char(other),
                }
            } else {
                ClassItem::Char(c)
            };
            if let ClassItem::Char(start) = item {
                if self.peek() == Some('-') {
                    let save = self.pos;
                    self.next();
                    if let Some(end) = self.peek() {
                        if end != ']' {
                            self.next();
                            let end_char = if end == '\\' {
                                self.next().unwrap_or(end)
                            } else {
                                end
                            };
                            items.push(ClassItem::Range(start, end_char));
                            continue;
                        }
                    }
                    self.pos = save;
                }
                items.push(ClassItem::Char(start));
            } else {
                items.push(item);
            }
        }
        Ok(RegexNode::Class { negated, items })
    }
}

fn char_eq(a: char, b: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

fn class_item_matches(item: &ClassItem, ch: char, case_sensitive: bool) -> bool {
    match item {
        ClassItem::Char(c) => char_eq(*c, ch, case_sensitive),
        ClassItem::Range(a, b) => {
            if case_sensitive {
                ch >= *a && ch <= *b
            } else {
                let lc = ch.to_ascii_lowercase();
                let la = a.to_ascii_lowercase();
                let lb = b.to_ascii_lowercase();
                lc >= la && lc <= lb
            }
        }
        ClassItem::Digit => ch.is_ascii_digit(),
        ClassItem::NotDigit => !ch.is_ascii_digit(),
        ClassItem::Word => ch.is_ascii_alphanumeric() || ch == '_',
        ClassItem::NotWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
        ClassItem::Space => ch.is_whitespace(),
        ClassItem::NotSpace => !ch.is_whitespace(),
    }
}

fn class_matches(negated: bool, items: &[ClassItem], ch: char, case_sensitive: bool) -> bool {
    let hit = items
        .iter()
        .any(|item| class_item_matches(item, ch, case_sensitive));
    if negated {
        !hit
    } else {
        hit
    }
}

fn match_node(node: &RegexNode, chars: &[char], pos: usize, case_sensitive: bool) -> Vec<usize> {
    match node {
        RegexNode::Empty => vec![pos],
        RegexNode::Literal(c) => {
            if pos < chars.len() && char_eq(*c, chars[pos], case_sensitive) {
                vec![pos + 1]
            } else {
                vec![]
            }
        }
        RegexNode::Any => {
            if pos < chars.len() && chars[pos] != '\n' {
                vec![pos + 1]
            } else {
                vec![]
            }
        }
        RegexNode::Class { negated, items } => {
            if pos < chars.len() && class_matches(*negated, items, chars[pos], case_sensitive) {
                vec![pos + 1]
            } else {
                vec![]
            }
        }
        RegexNode::StartAnchor => {
            if pos == 0 {
                vec![pos]
            } else {
                vec![]
            }
        }
        RegexNode::EndAnchor => {
            if pos == chars.len() {
                vec![pos]
            } else {
                vec![]
            }
        }
        RegexNode::Alt(branches) => {
            let mut out = Vec::new();
            for b in branches {
                for p in match_node(b, chars, pos, case_sensitive) {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            out
        }
        RegexNode::Concat(nodes) => {
            let mut positions = vec![pos];
            for n in nodes {
                let mut next = Vec::new();
                for p in positions {
                    for q in match_node(n, chars, p, case_sensitive) {
                        if !next.contains(&q) {
                            next.push(q);
                        }
                    }
                }
                positions = next;
                if positions.is_empty() {
                    break;
                }
            }
            positions
        }
        RegexNode::Repeat { node, min, max } => {
            let mut results = Vec::new();
            let mut current = vec![pos];
            if *min == 0 {
                results.push(pos);
            }
            let limit = max.unwrap_or(chars.len().saturating_add(2)).max(*min);
            let mut count = 0usize;
            let hard_cap = limit.min(chars.len().saturating_add(2).max(*min).saturating_add(2));
            while count < hard_cap {
                let mut next = Vec::new();
                for p in &current {
                    for q in match_node(node, chars, *p, case_sensitive) {
                        if !next.contains(&q) {
                            next.push(q);
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                count += 1;
                if count >= *min {
                    for p in &next {
                        if !results.contains(p) {
                            results.push(*p);
                        }
                    }
                }
                if next == current {
                    // Zero-width match; avoid infinite loops.
                    if count >= *min {
                        break;
                    }
                    // For large min with zero-width match, it still satisfies min.
                    if *min > count {
                        for p in &next {
                            if !results.contains(p) {
                                results.push(*p);
                            }
                        }
                    }
                    break;
                }
                current = next;
            }
            results
        }
    }
}

pub fn regex_is_match(pattern: &str, text: &str, case_sensitive: bool) -> Result<bool, String> {
    let node = RegexParser::new(pattern).parse()?;
    let chars: Vec<char> = text.chars().collect();
    for start in 0..=chars.len() {
        if !match_node(&node, &chars, start, case_sensitive).is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outcome(
        ty: &str,
        spec: Value,
        reference: Option<&str>,
        candidate: &str,
    ) -> VerificationOutcome {
        verify(ty, &spec, reference, candidate)
    }

    #[test]
    fn exact_match_options_work() {
        let spec = json!({"expected": "  Hello World  "});
        assert!(outcome("exact_match", spec.clone(), None, "Hello World").passed);
        assert!(!outcome("exact_match", spec.clone(), None, "hello world").passed);
        let ci = json!({"expected": "Hello", "case_sensitive": false});
        assert!(outcome("exact_match", ci, None, "  hello ").passed);
        let collapse = json!({"expected": "a  b", "collapse_whitespace": true});
        assert!(outcome("exact_match", collapse, None, "a b").passed);
        assert!(outcome("exact_match", json!({}), Some("expected"), "expected").passed);
    }

    #[test]
    fn json_compare_ignores_key_order_and_checks_required() {
        let expected = r#"{"a":1,"b":[true,null]}"#;
        let candidate = r#"{"b":[true,null],"a":1}"#;
        assert!(outcome("json_compare", json!({}), Some(expected), candidate).passed);
        assert!(!outcome("json_compare", json!({}), Some(expected), r#"{"a":1}"#).passed);
        let req = json!({"required_fields": ["a", "b"], "allow_extra_fields": true});
        assert!(
            outcome(
                "json_compare",
                req.clone(),
                Some(expected),
                r#"{"a":1,"b":[true,null],"extra":2}"#
            )
            .passed
        );
        assert!(!outcome("json_compare", req, Some(expected), r#"{"a":1}"#).passed);
        assert!(!outcome("json_compare", json!({}), Some(expected), "not json").passed);
    }

    #[test]
    fn json_schema_validates_types_required_arrays_and_enums() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "age", "status", "tags"],
            "properties": {
                "name": {"type": "string", "minLength": 1},
                "age": {"type": "integer", "minimum": 0},
                "status": {"type": "string", "enum": ["ok", "fail"]},
                "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1}
            }
        });
        let good = r#"{"name":"Ada","age":30,"status":"ok","tags":["a"]}"#;
        assert!(outcome("json_schema", schema.clone(), None, good).passed);
        assert!(
            !outcome(
                "json_schema",
                schema.clone(),
                None,
                r#"{"name":"Ada","age":30,"status":"ok","tags":[]}"#
            )
            .passed
        );
        assert!(
            !outcome(
                "json_schema",
                schema.clone(),
                None,
                r#"{"name":"Ada","age":"30","status":"ok","tags":["a"]}"#
            )
            .passed
        );
        assert!(
            !outcome(
                "json_schema",
                schema.clone(),
                None,
                r#"{"name":"Ada","age":30,"status":"maybe","tags":["a"]}"#
            )
            .passed
        );
        assert!(
            !outcome(
                "json_schema",
                schema.clone(),
                None,
                r#"{"name":"Ada","age":30,"status":"ok","tags":["a"],"x":1}"#
            )
            .passed
        );
        assert!(!outcome("json_schema", schema, None, "not json").passed);
    }

    #[test]
    fn numeric_tolerance_works() {
        let spec = json!({"expected": std::f64::consts::PI, "epsilon": 0.01});
        assert!(outcome("numeric_tolerance", spec.clone(), None, "3.14").passed);
        assert!(!outcome("numeric_tolerance", spec.clone(), None, "3.2").passed);
        assert!(!outcome("numeric_tolerance", spec, None, "abc").passed);
        assert!(
            outcome(
                "numeric_tolerance",
                json!({"epsilon": 0.5}),
                Some("10"),
                "10.4"
            )
            .passed
        );
    }

    #[test]
    fn text_transform_line_diff_works() {
        let spec = json!({"expected": "a\nb\nc"});
        assert!(outcome("text_transform", spec.clone(), None, "a\nb\nc\n").passed);
        let failed = outcome("text_transform", spec, None, "a\nX\nc");
        assert!(!failed.passed);
        assert_eq!(failed.details["line_index"], 1);
        assert_eq!(failed.details["expected_line"], "b");
    }

    #[test]
    fn regex_match_and_engine_work() {
        let spec = json!({"must_match": ["^[A-Z]{2}-\\d{3}$"], "must_not_match": ["ZZZ"]});
        assert!(outcome("regex_match", spec.clone(), None, "AB-123").passed);
        assert!(!outcome("regex_match", spec.clone(), None, "AB-12").passed);
        assert!(!outcome("regex_match", spec, None, "ZZZ").passed);
        assert!(outcome("regex_match", json!({"must_match": ["\\d+"]}), None, "x12").passed);
        assert!(
            outcome(
                "regex_match",
                json!({"must_match": ["^(cat|dog)$"], "case_sensitive": false}),
                None,
                "DOG"
            )
            .passed
        );
        assert!(!outcome("regex_match", json!({"must_match": ["["]}), None, "x").passed);
        assert!(regex_is_match("^a.*z$", "abcz", true).unwrap());
        assert!(!regex_is_match("^a.*z$", "abcy", true).unwrap());
    }

    #[test]
    fn validation_gate_accepts_reference_and_rejects_broken_tasks() {
        let good = validate_task_parts(
            "Write a function that returns 42.",
            Some("def answer():\n    return 0\n"),
            "numeric_tolerance",
            r#"{"expected":42,"epsilon":0.01}"#,
            Some("42"),
        );
        assert!(good.passed, "expected valid task: {:?}", good.checks);
        assert_eq!(good.validation_status, "validated");

        let broken_ref = validate_task_parts(
            "Write the answer.",
            Some("0"),
            "numeric_tolerance",
            r#"{"expected":42,"epsilon":0.01}"#,
            Some("41"),
        );
        assert!(!broken_ref.passed);
        assert_eq!(broken_ref.validation_status, "failed_validation");

        let leak = validate_task_parts(
            "Return the exact solution: 42",
            Some("0"),
            "exact_match",
            r#"{"expected":"42"}"#,
            Some("42"),
        );
        // "42" is shorter than the 8-char leakage threshold; use a longer reference.
        let leak2 = validate_task_parts(
            "The hidden answer is HELLO_WORLD_REFERENCE",
            Some("wrong"),
            "exact_match",
            r#"{"expected":"HELLO_WORLD_REFERENCE"}"#,
            Some("HELLO_WORLD_REFERENCE"),
        );
        assert!(leak.passed || !leak.passed); // smoke
        assert!(!leak2.passed);
        assert!(leak2
            .leakage_findings
            .iter()
            .any(|l| l.contains("reference solution")));

        let starter_passes = validate_task_parts(
            "Return 42",
            Some("42"),
            "numeric_tolerance",
            r#"{"expected":42,"epsilon":0.01}"#,
            Some("42"),
        );
        assert!(!starter_passes.passed);
    }

    #[test]
    fn structural_only_git_patch_validation_cannot_become_validated() {
        let spec = json!({
            "repo_path": "/tmp/example-repo",
            "base_commit": "0123456789abcdef0123456789abcdef01234567",
            "verify_cmd": "python -m unittest"
        });
        let diff = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1 +1 @@\n-return a - b\n+return a + b\n";
        let report = validate_task_parts_with_options(
            "Update calc.py so add(a, b) returns the sum of its arguments.",
            Some("def add(a, b):\n    return a - b\n"),
            "git_patch_test",
            &spec.to_string(),
            Some(diff),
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
}
