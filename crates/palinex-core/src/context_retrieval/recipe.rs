//! Reduce raw recorded shell strings to the operational command inside them.
//!
//! Agents wrap real commands in logging, process cleanup, output filters and
//! environment setup. A handoff needs `cargo test --release`, not the 300
//! characters around it. The raw command stays available through the item's
//! evidence references.

use crate::project_intel::{
    is_verification_invocation_segment, shell_segments, strip_shell_wrappers,
};

const MAX_RECIPE_CHARS: usize = 140;

/// Text before the first heredoc or PowerShell here-string. Script bodies can
/// mention test commands without running them.
fn before_inline_script(cmd: &str) -> &str {
    let mut end = cmd.len();
    for marker in ["<<", "@'", "@\""] {
        if let Some(pos) = cmd.find(marker) {
            end = end.min(pos);
        }
    }
    &cmd[..end]
}

fn strip_redirections(segment: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut skip_next = false;
    for token in segment.split_whitespace() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let body = token.trim_start_matches(|c: char| c.is_ascii_digit() || c == '*' || c == '&');
        if let Some(target) = body.strip_prefix('>') {
            // `> file` consumes the next token; `2>&1` and `>nul` do not.
            skip_next = target.trim_start_matches('>').is_empty();
            continue;
        }
        out.push(token);
    }
    out.join(" ")
}

/// Drop a trailing quote left over from an outer `cmd /c '...'` wrapper.
fn strip_unbalanced_quote(segment: &str) -> String {
    let mut s = segment.trim().to_string();
    for q in ['\'', '"', '`'] {
        while s.ends_with(q) && s.matches(q).count() % 2 == 1 {
            s.pop();
            s = s.trim_end().to_string();
        }
    }
    s
}

/// The distinct verification invocations inside a recorded command, in order.
pub(crate) fn verification_recipes(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for segment in shell_segments(before_inline_script(cmd)) {
        let cleaned = strip_shell_wrappers(&strip_unbalanced_quote(&strip_redirections(&segment)));
        let cleaned = strip_unbalanced_quote(&cleaned);
        if cleaned.is_empty()
            || cleaned.contains("[REDACTED_")
            || cleaned.contains('$')
            || cleaned.matches('"').count() % 2 == 1
            || cleaned.matches('\'').count() % 2 == 1
            || cleaned.chars().count() > MAX_RECIPE_CHARS
            || !(is_verification_invocation_segment(&cleaned)
                || cleaned.starts_with("node --check "))
        {
            continue;
        }
        if !out.contains(&cleaned) {
            out.push(cleaned);
        }
    }
    out
}

/// Setup and verification steps inside a recorded command.
pub(crate) fn recorded_recipes(cmd: &str) -> Vec<String> {
    msvc_setup_script(cmd)
        .map(|script| msvc_setup_recipe(&script))
        .into_iter()
        .chain(verification_recipes(cmd))
        .collect()
}

/// Tool and action of a recipe, used to avoid listing many variants of one
/// command (`cargo test`, `npm run build`, `python -m pytest`).
pub(crate) fn recipe_family(recipe: &str) -> String {
    let words: Vec<&str> = recipe
        .split_whitespace()
        .filter(|t| !t.starts_with('-') && !t.starts_with('+'))
        .collect();
    let take = if matches!(words.get(1), Some(&"run") | Some(&"exec")) {
        3
    } else {
        2
    };
    words
        .into_iter()
        .take(take)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// True when the output of a verification command reports failure even though
/// the recorded tool call looks successful. Pipes such as
/// `cargo test | Select-Object -Last 20` hide the real exit code.
pub(crate) fn output_reports_failure(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    [
        "test result: failed",
        "could not compile",
        "npm err!",
        "command not found",
        "is not recognized as",
        "build failed",
    ]
    .iter()
    .any(|m| lower.contains(m))
        || lower.lines().any(|l| {
            // pytest, vitest and jest summaries such as "2 failed, 10 passed".
            let l = l.trim().trim_matches('=').trim();
            l.split([',', '|']).any(|part| {
                let mut it = part.split_whitespace().rev();
                it.next() == Some("failed")
                    && it
                        .next()
                        .and_then(|n| n.parse::<u32>().ok())
                        .is_some_and(|n| n > 0)
            })
        })
}

/// True when the output carries a test runner's own success summary. A filter
/// such as `Select-String` can return exit code 1 after a passing run.
pub(crate) fn output_reports_success(output: &str) -> bool {
    output.to_ascii_lowercase().contains("test result: ok") && !output_reports_failure(output)
}

/// The MSVC environment script a command actually calls. Probing for the file
/// (`Test-Path`, `where`, a candidate list) does not count.
pub(crate) fn msvc_setup_script(cmd: &str) -> Option<String> {
    let cmd = before_inline_script(cmd);
    let lower = cmd.to_ascii_lowercase();
    if !lower.contains("&&") || lower.contains("test-path") || lower.contains("get-childitem") {
        return None;
    }
    for name in [
        "vcvars64.bat",
        "vcvars32.bat",
        "vcvarsall.bat",
        "vsdevcmd.bat",
    ] {
        let Some(pos) = lower.find(name) else {
            continue;
        };
        let end = pos + name.len();
        let head = &cmd[..end];
        let start = head
            .rfind(['"', '\'', '`'])
            .map(|i| i + 1)
            .or_else(|| head.rfind(char::is_whitespace).map(|i| i + 1))
            .unwrap_or(0);
        let path = cmd[start..end].trim();
        if !path.is_empty() {
            return Some(path.to_string());
        }
    }
    None
}

/// Copyable form of the MSVC prerequisite. Install paths under Program Files
/// carry no personal data; any other location is named without its path.
pub(crate) fn msvc_setup_recipe(script: &str) -> String {
    let shown = if script.to_ascii_lowercase().contains("program files") {
        script
    } else {
        script.rsplit(['/', '\\']).next().unwrap_or(script)
    };
    format!("cmd /c 'call \"{shown}\" >nul && <build command>'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_real_command_from_shell_noise() {
        let cases: &[(&str, &[&str])] = &[
            (
                "Stop-Process -Id 21752 -Force; cargo build --release 2>&1 | Select-Object -Last 2; \"BUILD=$LASTEXITCODE\"",
                &["cargo build --release"],
            ),
            (
                "cmd /c 'call \"C:\\Program Files (x86)\\VS\\vcvars64.bat\" >nul && cargo test --release'",
                &["cargo test --release"],
            ),
            (
                "$env:CARGO_TARGET_DIR = \"x\"\ncargo fmt\ncargo test optimizer -- --nocapture 2>&1 | Select-Object -Last 160",
                &["cargo fmt", "cargo test optimizer -- --nocapture"],
            ),
            ("cd web && npm run build > out.txt", &["npm run build"]),
            ("$s='Investigate the failing pytest -q suite'; $s.Length", &[]),
            ("cat > run.sh <<'E'\ncargo test\nE", &[]),
            ("node --check ui/app.js; git status", &["node --check ui/app.js"]),
            ("grep -rn 'cargo test' docs", &[]),
        ];
        for (raw, expected) in cases {
            assert_eq!(&verification_recipes(raw), expected, "raw: {raw}");
        }
    }

    #[test]
    fn detects_failures_hidden_by_pipes() {
        assert!(output_reports_failure(
            "test result: FAILED. 3 passed; 1 failed"
        ));
        assert!(output_reports_failure(
            "===== 2 failed, 10 passed in 3s ====="
        ));
        assert!(!output_reports_failure(
            "test result: ok. 12 passed; 0 failed; 0 ignored"
        ));
        assert!(!output_reports_failure("10 passed, 0 failed"));
    }

    #[test]
    fn msvc_script_must_be_called_not_probed() {
        let path = "C:\\Program Files (x86)\\VS\\vcvars64.bat";
        assert_eq!(
            msvc_setup_script(&format!("cmd /c 'call \"{path}\" >nul && cargo test'")).as_deref(),
            Some(path)
        );
        assert_eq!(
            msvc_setup_script(&format!("cmd /c \"`\"{path}`\" >NUL && cargo check\"")).as_deref(),
            Some(path)
        );
        assert_eq!(msvc_setup_script(&format!("Test-Path \"{path}\"")), None);
        assert!(!msvc_setup_recipe("D:\\jane\\vcvars64.bat").contains("jane"));
    }

    #[test]
    fn families_group_variants() {
        assert_eq!(recipe_family("cargo test --release"), "cargo test");
        assert_eq!(recipe_family("npm run build"), "npm run build");
    }
}
