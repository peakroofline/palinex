//! A readable title for a session. Agents often record none, or record the
//! first message with the text that the agent itself put around it.

use super::ParsedEvent;

const MAX_CHARS: usize = 120;

/// These hold the words of the user. Other wrappers hold text of the agent.
const USER_TAGS: [&str; 2] = ["user_request", "user_query"];
/// Codex puts open files and settings before the request.
const REQUEST_MARK: &str = "## My request for Codex:";

/// The title from the log if it is readable, else the first request of the
/// user, else the first answer.
pub fn session_title<'a>(
    logged: Option<&str>,
    events: impl Iterator<Item = (&'a ParsedEvent, &'a str)> + Clone,
) -> String {
    if let Some(title) = settled_title(logged, events.clone()) {
        return title;
    }
    let messages = events.filter(|(e, _)| e.event_type == "message");
    let of = |role: &'static str| {
        let mut texts = messages.clone().filter(move |(e, _)| e.role == role);
        texts.find_map(|(_, text)| readable(text))
    };
    // A command such as /review is all that some sessions start with.
    let mut user = messages.clone().filter(|(e, _)| e.role == "user");
    user.find_map(|(_, text)| command(text))
        .or_else(|| of("assistant"))
        .unwrap_or_else(|| "Session without messages".to_string())
}

/// "Codex rollout-2026-…" or "Session 3f2a…": a name that Palinex made up.
/// A title that later messages cannot change.
pub fn settled_title<'a>(
    logged: Option<&str>,
    events: impl Iterator<Item = (&'a ParsedEvent, &'a str)>,
) -> Option<String> {
    let logged = logged.filter(|t| !is_generated(t)).and_then(readable);
    logged.or_else(|| {
        events
            .filter(|(e, _)| e.event_type == "message" && e.role == "user")
            .find_map(|(_, text)| readable(text))
    })
}

fn is_generated(title: &str) -> bool {
    let mut words = title.split_whitespace();
    let first = words.next().unwrap_or_default();
    let (Some(id), None) = (words.next(), words.next()) else {
        return false;
    };
    ["Antigravity", "Codex", "Session"].contains(&first)
        && id.len() >= 6
        && id.bytes().any(|b| b.is_ascii_digit())
}

/// The name of the tag that the text starts with.
fn leading_tag(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('<')?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "_-:".contains(c)))?;
    let next = rest[end..].chars().next()?;
    (end > 0 && (next == '>' || next.is_whitespace())).then(|| &rest[..end])
}

/// The text inside and after the tag that the text starts with.
fn split_tag<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let start = text.find('>')? + 1;
    let close = format!("</{tag}>");
    let end = start + text[start..].find(&close)?;
    Some((&text[start..end], &text[end + close.len()..]))
}

fn inner<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let at = text.find(&format!("<{tag}>"))?;
    Some(split_tag(&text[at..], tag)?.0.trim())
}

/// A slash command with its arguments.
fn command(text: &str) -> Option<String> {
    let name = inner(text, "command-name").filter(|n| !n.is_empty())?;
    let args = inner(text, "command-args").unwrap_or_default();
    first_line(&format!("/{} {args}", name.trim_start_matches('/')))
}

/// The first line that a person wrote.
pub(super) fn readable(text: &str) -> Option<String> {
    if inner(text, "command-args").is_some_and(|args| !args.is_empty()) {
        return command(text);
    }
    let mut text = match text.split_once(REQUEST_MARK) {
        Some((_, request)) => request,
        None => text,
    }
    .trim_start();
    loop {
        if text.starts_with("# AGENTS.md instructions") {
            text = text.split_once("</INSTRUCTIONS>")?.1.trim_start();
            continue;
        }
        let Some(tag) = leading_tag(text) else { break };
        if USER_TAGS.contains(&tag.to_lowercase().as_str()) {
            // The text of a cut message has no end tag.
            text = match split_tag(text, tag) {
                Some((request, _)) => request.trim_start(),
                None => text.split_once('>')?.1.trim_start(),
            };
        } else if tag.contains(['-', '_']) {
            text = split_tag(text, tag)?.1.trim_start();
        } else {
            break;
        }
    }
    if text.starts_with("[Request interrupted") || text.starts_with("Caveat: The messages below") {
        return None;
    }
    first_line(text)
}

fn first_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(|line| line.trim_start_matches(['#', '>', '*', '-', ' ']).trim())
        .find(|line| line.chars().any(char::is_alphanumeric))?;
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = line.chars().take(MAX_CHARS).collect();
    if title.len() < line.len() {
        title.push('…');
    }
    Some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(logged: Option<&str>, messages: &[(&str, &str)]) -> String {
        let events: Vec<ParsedEvent> = messages
            .iter()
            .map(|(role, text)| ParsedEvent::new(0, role, "message", *text))
            .collect();
        session_title(logged, events.iter().map(|e| (e, e.content.as_str())))
    }

    #[test]
    fn a_title_is_what_the_user_asked() {
        let ask = [("user", "Fix the login page")];
        assert_eq!(title(Some("Login work"), &ask), "Login work");
        for generated in ["Antigravity c4ce977b…", "Codex rollout-2026-01-02", " "] {
            assert_eq!(title(Some(generated), &ask), "Fix the login page");
        }
        assert_eq!(title(Some("Codex refactoring"), &ask), "Codex refactoring");
        for wrapped in [
            "<environment_context>\n<cwd>/x</cwd></environment_context>\nFix it",
            "<system-reminder>a</system-reminder>\n<system-reminder>b</system-reminder> Fix it",
            "<t3_code_instructions>x</t3_code_instructions><user_request>\nFix it\n</user_request><runtime_info>y</runtime_info>",
            "<user_query>Fix it",
            "# AGENTS.md instructions for /x\n<INSTRUCTIONS>rules</INSTRUCTIONS>\n\n# Fix it",
            "# Context from my IDE setup:\n- a.rs\n## My request for Codex:\nFix it",
        ] {
            assert_eq!(title(Some(wrapped), &[("user", wrapped)]), "Fix it", "{wrapped}");
        }
    }

    #[test]
    fn a_wrapper_alone_is_not_a_title() {
        let reminder = ("user", "<system-reminder>only this</system-reminder>");
        assert_eq!(title(None, &[reminder, ("user", "Then this")]), "Then this");
        assert_eq!(
            title(None, &[reminder, ("assistant", "I will help")]),
            "I will help"
        );
        assert_eq!(title(None, &[reminder]), "Session without messages");
        let review =
            "<command-message>review</command-message>\n<command-name>/review</command-name>";
        assert_eq!(title(None, &[("user", review)]), "/review");
        let with_args = format!("{review}\n<command-args>PR 12</command-args>");
        assert_eq!(title(None, &[("user", &with_args)]), "/review PR 12");
        // The user can start with HTML.
        assert_eq!(
            title(None, &[("user", "<div>x</div> is wrong")]),
            "<div>x</div> is wrong"
        );
    }
}
