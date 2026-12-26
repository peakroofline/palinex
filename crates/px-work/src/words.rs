//! Text of the logs in a form that a person reads, and small parts of the page.

use px_ui::theme::{digits, size};
use px_ui::{App, Theme, widgets};
use rune::{El, TextStyle, Tx, col, el, row, text};

pub const MONO: TextStyle = TextStyle::new(12.0, 450.0).mono();

/// Titles can hold HTML entities.
pub fn heading(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The last request, or nothing when the log holds only text of the agent.
pub fn objective(raw: Option<&str>) -> Option<String> {
    let text = heading(raw.unwrap_or("")).trim().to_string();
    (!text.is_empty()
        && !text.starts_with(['<', '[', '{'])
        && !text.starts_with("Base directory for this skill"))
    .then_some(text)
}

/// The part of a command that says what it does.
pub fn short_command(command: &str) -> String {
    let all = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if all.is_empty() {
        return "—".into();
    }
    let lower_starts = |p: &str| {
        let low = p.to_lowercase();
        [
            "cd ", "call ", "set ", "export ", "echo ", "git ", "source ",
        ]
        .iter()
        .any(|w| low.starts_with(w))
            || low.contains("vcvars")
            || p.trim_start_matches('$')
                .split_once('=')
                .is_some_and(|(name, _)| {
                    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                })
    };
    let parts: Vec<&str> = all
        .split("&&")
        .flat_map(|p| p.split(';'))
        .map(|p| {
            p.split('|')
                .next()
                .unwrap_or(p)
                .split("2>&1")
                .next()
                .unwrap_or(p)
                .trim_matches(|c: char| c.is_whitespace() || "'\"`()".contains(c))
        })
        .filter(|p| !p.is_empty() && !lower_starts(p))
        .collect();
    let checks = |p: &&&str| {
        p.to_lowercase()
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| ["test", "pytest", "check", "build", "lint", "clippy"].contains(&w))
    };
    parts
        .iter()
        .find(checks)
        .or(parts.first())
        .map_or(all.clone(), |p| p.to_string())
}

/// `1 file(s)` of the reports as `1 file`.
pub fn plain(raw: &str) -> String {
    let raw = raw
        .replace('`', "")
        .replace(">= ", "at least ")
        .replace(">=", "at least ");
    let mut out: Vec<String> = Vec::new();
    let mut number = None;
    for word in raw.split(' ') {
        let next = match word.find("(s)").or_else(|| word.find("(es)")) {
            Some(at) => {
                let (stem, rest) = (&word[..at], word[at..].split_once(')').map_or("", |r| r.1));
                let es = word[at..].starts_with("(es)");
                if number == Some(1) {
                    format!("{stem}{rest}")
                } else {
                    format!("{stem}{}{rest}", if es { "es" } else { "s" })
                }
            }
            None => word.to_string(),
        };
        // The number can stand some words before: "1 repeated file(s)".
        if let Ok(n) = word.parse::<i64>() {
            number = Some(n)
        } else if next != word || word.ends_with([',', '.']) {
            number = None
        }
        out.push(next);
    }
    out.join(" ")
}

pub fn monogram(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || "_-./".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    match words[..] {
        [] => "PX".into(),
        [one] => one.chars().take(2).collect::<String>().to_uppercase(),
        [a, b, ..] => a
            .chars()
            .take(1)
            .chain(b.chars().take(1))
            .collect::<String>()
            .to_uppercase(),
    }
}

/// A snippet without its marks, and where the marks were.
pub fn snippet(raw: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let (open, close) = if raw.contains("[match]") {
        ("[match]", "[/match]")
    } else {
        ("[", "]")
    };
    let (mut out, mut marks, mut rest) = (String::new(), Vec::new(), raw);
    while let Some((before, after)) = rest.split_once(open) {
        let Some((hit, tail)) = after.split_once(close) else {
            break;
        };
        out.push_str(before);
        marks.push(out.len()..out.len() + hit.len());
        out.push_str(hit);
        rest = tail;
    }
    out.push_str(rest);
    (out, marks)
}

pub fn link(
    t: &Theme,
    key: &str,
    label: impl Into<String>,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    row().child(
        el().key(key)
            .role("button")
            .label(label.clone())
            .focusable(true)
            .radius(4.0)
            .cursor(rune::Cursor::Pointer)
            .on_press(press)
            .child(text(label).font(size::SMALL).color(t.accent)),
    )
}

pub fn mark(t: &Theme, name: &str) -> El {
    el().size(24.0, 24.0)
        .radius(7.0)
        .center()
        .fill(t.raised)
        .border(1.0, t.border)
        .child(
            text(monogram(name))
                .font(TextStyle::new(10.5, 650.0))
                .color(t.text_2),
        )
}

pub fn problem(
    t: &Theme,
    key: &str,
    message: &str,
    retry: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .w_full()
        .center_y()
        .gap(12.0)
        .padding(14.0)
        .radius(12.0)
        .fill(t.bad.alpha(0.10))
        .border(1.0, t.bad.alpha(0.25))
        .child(widgets::body(t, message.to_string()).grow(1.0).w(0.0))
        .child(widgets::button(
            t,
            key,
            "Try again",
            widgets::Look::Plain,
            retry,
        ))
}

/// A small table: the first column takes the room, the others hold figures.
pub fn table(
    t: &Theme,
    names: &[&str],
    rows: impl IntoIterator<Item = (String, String, Vec<String>)>,
) -> El {
    let figure = |s: String, ink| {
        row()
            .w(64.0)
            .justify_end()
            .child(text(s).font(digits(size::SMALL)).color(ink))
    };
    let head = row()
        .w_full()
        .h(26.0)
        .center_y()
        .child(widgets::muted(t, names[0].to_string()).grow(1.0))
        .children(names[1..].iter().map(|n| figure(n.to_string(), t.muted)));
    col()
        .w_full()
        .child(head)
        .children(rows.into_iter().map(|(name, full, figures)| {
            row()
                .w_full()
                .h(32.0)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(
                    text(name)
                        .font(MONO)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .w(0.0)
                        .help(full),
                )
                .children(figures.into_iter().map(|f| figure(f, t.text_2)))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_shows_what_it_does() {
        assert_eq!(
            short_command("cd /a && RUST_LOG=1 && cargo test -p x 2>&1 | tail -3"),
            "cargo test -p x"
        );
        assert_eq!(short_command("npm install; npm run build"), "npm run build");
        assert_eq!(short_command("ls -la"), "ls -la");
        assert_eq!(short_command("git status"), "git status");
        assert_eq!(short_command(" "), "—");
    }

    #[test]
    fn report_text_has_real_plurals() {
        assert_eq!(
            plain("1 file(s) with 22 event(s), and 2 patch(es)."),
            "1 file with 22 events, and 2 patches."
        );
        assert_eq!(plain("`x` >= 3"), "x at least 3");
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn marks_of_a_snippet_become_ranges() {
        assert_eq!(
            snippet("a [match]b[/match] [c]"),
            ("a b [c]".into(), vec![2..3])
        );
        assert_eq!(
            snippet("the [retry] loop"),
            ("the retry loop".into(), vec![4..9])
        );
        assert_eq!(snippet("open ["), ("open [".into(), vec![]));
    }

    #[test]
    fn text_of_the_agent_is_no_objective() {
        assert_eq!(objective(Some("<command>x")), None);
        assert_eq!(
            objective(Some("Fix a &amp; b")).as_deref(),
            Some("Fix a & b")
        );
        assert_eq!(monogram("acme-api"), "AA");
        assert_eq!(monogram("web"), "WE");
    }
}
