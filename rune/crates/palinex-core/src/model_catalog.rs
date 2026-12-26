//! What a recorded model id stands for: the model without its effort and
//! routing variants, and whether its weights are open.
//!
//! Open or closed comes from models.dev (MIT, see NOTICE). A model that is not
//! on the list is "unknown"; it is never guessed.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::adapters::antigravity_usage::rate_model;

#[derive(Deserialize)]
struct WeightList {
    open: HashSet<String>,
    closed: HashSet<String>,
}

fn weight_list() -> &'static WeightList {
    static LIST: OnceLock<WeightList> = OnceLock::new();
    LIST.get_or_init(|| {
        serde_json::from_str(include_str!("../assets/model-weights.json"))
            .expect("the built-in model list is valid")
    })
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// "zai-glm-5p3-flash" and "glm-5.3-flash-free" to "glm-5-3-flash".
fn plain_id(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    let mut id = lower.rsplit('/').next().unwrap_or(&lower).to_string();
    for suffix in [":free", "-free", "-contributor"] {
        if let Some(rest) = id.strip_suffix(suffix) {
            id = rest.to_string();
        }
    }
    if let Some(rest) = id.strip_prefix("zai-") {
        id = rest.to_string();
    }
    // A release date, such as -20251001 or -1214.
    if let Some((rest, last)) = id.rsplit_once('-') {
        if is_digits(last) && (last.len() == 4 || (last.len() == 8 && last.starts_with("20"))) {
            id = rest.to_string();
        }
    }
    if id.starts_with("glm-") || id.starts_with("claude-") {
        let bytes = id.clone().into_bytes();
        id = bytes
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let digit = |at: Option<usize>| {
                    at.and_then(|at| bytes.get(at))
                        .is_some_and(u8::is_ascii_digit)
                };
                let between = digit(i.checked_sub(1)) && digit(Some(i + 1));
                if between && (*b == b'.' || *b == b'p') {
                    '-'
                } else {
                    *b as char
                }
            })
            .collect();
    }
    // "mistral-5-0-flash" is "mistral-5-flash".
    let parts: Vec<&str> = id.split('-').collect();
    let mut kept: Vec<&str> = Vec::new();
    for part in parts {
        let after_version = kept.last().is_some_and(|last| is_digits(last));
        if !(part == "0" && after_version) {
            kept.push(part);
        }
    }
    kept.join("-")
}

/// The model without effort, routing and price variants.
pub fn base_model(raw: &str) -> String {
    let id = plain_id(raw);
    let vendor = ["gemini-", "claude-", "gpt-"]
        .iter()
        .any(|v| id.starts_with(v));
    if !vendor {
        return id;
    }
    let mut base = id.as_str();
    loop {
        let mut shorter = rate_model(base);
        for suffix in ["-xhigh", "-max", "-preview"] {
            shorter = shorter.strip_suffix(suffix).unwrap_or(shorter);
        }
        // Antigravity numbers its test variants with a letter.
        if base.starts_with("gemini-") {
            for suffix in ["-a", "-b", "-d", "-e", "-h"] {
                shorter = shorter.strip_suffix(suffix).unwrap_or(shorter);
            }
        }
        // Nothing left to take off.
        if shorter == base {
            return base.to_string();
        }
        base = shorter;
    }
}

/// "open", "closed" or "unknown", for a name from `base_model`.
pub fn weights(base: &str) -> &'static str {
    let list = weight_list();
    if base == "auto" {
        // A router. The log does not say which model answered.
        return "unknown";
    }
    if list.open.contains(base) {
        return "open";
    }
    let closed_family = ["claude-", "gemini-", "gpt-", "codex-", "composer-"]
        .iter()
        .any(|family| base.starts_with(family));
    if closed_family || list.closed.contains(base) {
        return "closed";
    }
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_belong_to_one_model() {
        for (raw, base) in [
            ("gemini-4-neon-h", "gemini-4-neon"),
            ("gemini-4-neon-medium", "gemini-4-neon"),
            ("gemini-4-neon-xhigh", "gemini-4-neon"),
            ("gemini-4-hydrogen-tiered-high", "gemini-4-hydrogen"),
            ("gemini-3-flash-preview", "gemini-3-flash"),
            ("gemini-3-flash", "gemini-3-flash"),
            ("gemini-3.8-flash-n", "gemini-3.8-flash"),
            ("gemini-2.5-pro", "gemini-2.5-pro"),
            ("claude-opus-4-6-thinking", "claude-opus-4-6"),
            ("claude-opus-5-5-medium", "claude-opus-5-5"),
            ("claude-haiku-4.5", "claude-haiku-4-5"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("gpt-5.4-mini", "gpt-5.4-mini"),
            ("accounts/fireworks/models/glm-5p3-flash", "glm-5-3-flash"),
            ("zai-glm-5-3-flash", "glm-5-3-flash"),
            ("glm-5.3-flash-free", "glm-5-3-flash"),
            ("deepseek/deepseek-v4.1-flash-1214", "deepseek-v4.1-flash"),
            ("mistral-5-0-flash", "mistral-5-flash"),
        ] {
            assert_eq!(base_model(raw), base, "{raw}");
        }
    }

    #[test]
    fn open_and_closed_are_not_guessed() {
        assert_eq!(weights("glm-5-3-flash"), "open");
        assert_eq!(weights("deepseek-v4.1-flash"), "open");
        assert_eq!(weights("claude-opus-5-5"), "closed");
        assert_eq!(weights("gpt-oss-120b"), "open");
        assert_eq!(weights("auto"), "unknown");
        assert_eq!(weights("a-model-nobody-knows"), "unknown");
    }
}
