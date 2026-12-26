//! Names defined in a source file, read from disk at query time.

use std::collections::HashSet;
use std::path::Path;

use super::query::{stem, tokenize};

const MAX_SYMBOL_SCAN_BYTES: u64 = 1_500_000;
const MAX_NAME_CHARS: usize = 48;

/// `(name, line)` for each definition, by keyword. A light scan for common
/// languages, not a parser: it only has to point an agent at the right place.
pub(crate) fn defined_symbols(path: &Path) -> Vec<(String, usize)> {
    let readable =
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_SYMBOL_SCAN_BYTES);
    let prose = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "md" | "txt" | "json" | "html" | "css" | "lock" | "toml"));
    if !readable || prose {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        // Tests restate the task in their names but are rarely where the
        // work starts, and in Rust they follow the code.
        if line.trim() == "#[cfg(test)]" {
            break;
        }
        if line.trim_start().starts_with(['/', '#', '*']) {
            continue;
        }
        let mut words = line
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty());
        // The definition keyword must be near the start of the line.
        let is_definition = words.by_ref().take(5).any(|w| {
            matches!(
                w,
                "fn" | "def"
                    | "class"
                    | "function"
                    | "struct"
                    | "enum"
                    | "trait"
                    | "interface"
                    | "func"
                    | "type"
            )
        });
        if let Some(name) = words.next().filter(|_| is_definition) {
            if name.chars().count() <= MAX_NAME_CHARS {
                out.push((name.to_string(), idx + 1));
            }
        }
    }
    out
}

/// Word stems of an identifier: `redact_text` gives `redact` and `text`.
pub(crate) fn name_stems(name: &str) -> HashSet<String> {
    tokenize(name).iter().map(|t| stem(t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_definitions_before_tests_with_current_lines() {
        let path = std::env::temp_dir().join(format!("palinex_symbols_{}.rs", std::process::id()));
        std::fs::write(
            &path,
            "// fn commented() {}\npub(crate) async fn redact_text() {}\nlet x = redact_text();\nstruct Policy;\n#[cfg(test)]\nmod tests { fn redact_test() {} }\n",
        )
        .unwrap();
        let found = defined_symbols(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            found,
            vec![("redact_text".to_string(), 2), ("Policy".to_string(), 4)]
        );
        assert!(name_stems("redact_text").contains("redact"));
    }
}
