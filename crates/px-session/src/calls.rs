//! What a tool call did, in one line and in full. Ported from `session.js`.
//! Log text can hold anything, and the preview of long arguments is cut JSON.

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

const COMMAND: &[&str] = &["command", "CommandLine", "cmd", "script", "code"];
const FILE: &[&str] = &[
    "file_path",
    "filePath",
    "TargetFile",
    "targetFile",
    "target_file",
    "AbsolutePath",
    "relativeWorkspacePath",
    "path",
    "Path",
    "notebook_path",
];
const QUERY: &[&str] = &[
    "pattern",
    "Query",
    "query",
    "globPattern",
    "glob_pattern",
    "regex",
];
const FOLDER: &[&str] = &[
    "path",
    "SearchPath",
    "DirectoryPath",
    "dir_path",
    "directory",
    "SearchDirectory",
];
const TASK: &[&str] = &[
    "description",
    "task_name",
    "task",
    "prompt",
    "message",
    "Prompt",
];
const OLD: &[&str] = &[
    "old_string",
    "oldString",
    "TargetContent",
    "Target",
    "old_str",
];
const NEW: &[&str] = &[
    "new_string",
    "newString",
    "ReplacementContent",
    "Replacement",
    "new_str",
];
const TEXT: &[&str] = &["content", "contents", "CodeContent", "Content", "file_text"];
const PATCH: &[&str] = &["patch", "patchText", "input"];

/// The arguments of a call, in the order of the log.
#[derive(Default)]
pub struct Args(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Args {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Args;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Args, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry()? {
                    fields.push(field);
                }
                Ok(Args(fields))
            }
        }
        d.deserialize_map(Fields)
    }
}

impl Args {
    fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// The first of `keys` that holds text. A list of words is a command line.
    fn pick(&self, keys: &[&str]) -> String {
        for key in keys {
            match self.get(key) {
                Some(Value::String(text)) if !text.trim().is_empty() => return text.clone(),
                Some(Value::Array(words)) if !words.is_empty() => {
                    let Some(words) = words.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
                    else {
                        continue;
                    };
                    // ["bash", "-lc", "make test"]
                    let shell = words
                        .get(1)
                        .is_some_and(|w| w.starts_with('-') && w.ends_with('c'));
                    return words[if shell { 2 } else { 0 }..].join(" ");
                }
                _ => {}
            }
        }
        String::new()
    }
}

pub fn parse(content: &str) -> Option<Args> {
    let text = content.trim();
    if !text.starts_with('{') {
        return None;
    }
    Some(serde_json::from_str(text).unwrap_or_else(|_| parse_cut(text)))
}

/// The text values of cut JSON, with the one that the cut ends.
fn parse_cut(text: &str) -> Args {
    let bytes = text.as_bytes();
    // The end of the string that starts at `from`, after its closing quote.
    let string_end = |from: usize| -> Option<usize> {
        let mut i = from + 1;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'"' => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    };
    let skip = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut found = Args::default();
    let mut i = 0;
    while let Some(start) = bytes[i..].iter().position(|b| *b == b'"').map(|at| i + at) {
        let Some(end) = string_end(start) else { break };
        i = end;
        let colon = skip(end);
        if bytes.get(colon) != Some(&b':') {
            continue;
        }
        let value = skip(colon + 1);
        i = colon + 1;
        if bytes.get(value) != Some(&b'"') {
            continue;
        }
        let key = &text[start + 1..end - 1];
        let raw = match string_end(value) {
            Some(end) => {
                i = end;
                text[value..end].to_string()
            }
            None => {
                i = bytes.len();
                let mut cut = text[value..].to_string();
                // Without half an escape at its end.
                if let Some(at) = cut.rfind("\\u").filter(|at| cut.len() - at < 6) {
                    cut.truncate(at);
                }
                let slashes = cut.bytes().rev().take_while(|b| *b == b'\\').count();
                if slashes % 2 == 1 {
                    cut.pop();
                }
                cut + "\""
            }
        };
        if found.get(key).is_none()
            && let Ok(value) = serde_json::from_str(&raw)
        {
            found.0.push((key.to_string(), value));
        }
    }
    found
}

pub fn kind_of(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    let n = lower.rsplit(['.', '/']).next().unwrap_or("");
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let agent = |s: &str| matches!(s, "agent" | "subagent" | "sub_agent");
    if has(&["todo", "plan"]) {
        return "Plan";
    }
    if n == "js"
        || has(&[
            "bash",
            "shell",
            "exec",
            "terminal",
            "run_command",
            "pwsh",
            "run_code",
            "run_script",
        ])
    {
        return "Run";
    }
    if has(&["edit", "replace", "patch"]) {
        return "Edit";
    }
    if has(&["write", "create_file"]) {
        return "Write";
    }
    if has(&["webfetch", "web_fetch", "fetch_url", "read_url"]) {
        return "Fetch";
    }
    if has(&["grep", "search", "glob", "find"]) {
        return "Search";
    }
    if n == "ls" || has(&["listdir", "list_dir", "list_files"]) {
        return "List";
    }
    if has(&["read", "view"]) {
        return "Read";
    }
    let started = ["invoke", "start", "create", "run"]
        .iter()
        .filter_map(|verb| n.strip_prefix(verb))
        .map(|rest| rest.trim_start_matches('_'));
    if agent(n)
        || n == "task"
        || n.starts_with("spawn")
        || started.into_iter().any(|rest| {
            ["agent", "subagent", "sub_agent"]
                .iter()
                .any(|a| rest.starts_with(a))
        })
    {
        return "Agent";
    }
    ""
}

/// The first line with text, at most 160 characters.
pub fn one_line(text: &str) -> String {
    let line = text
        .trim()
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    match line.char_indices().nth(160) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.trim().to_string(),
    }
}

/// A path without the folder of the session.
fn short_path(path: &str, cwd: &str) -> String {
    let clean = path.replace('\\', "/");
    let clean = clean.strip_prefix("file://").unwrap_or(&clean);
    // file:///C:/work
    let drive = |p: &str| p.as_bytes().get(2) == Some(&b':') && p.starts_with('/');
    let clean = if drive(clean) { &clean[1..] } else { clean };
    let base = cwd.replace('\\', "/");
    let base = base.trim_end_matches('/');
    let inside = !base.is_empty()
        && clean.is_char_boundary(base.len())
        && clean.len() > base.len()
        && clean[..base.len()].eq_ignore_ascii_case(base)
        && clean.as_bytes()[base.len()] == b'/';
    if inside {
        clean[base.len() + 1..].to_string()
    } else {
        clean.to_string()
    }
}

fn patch_files(patch: &str) -> Vec<&str> {
    patch
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("*** ")?;
            ["Update File: ", "Add File: ", "Delete File: "]
                .iter()
                .find_map(|w| rest.strip_prefix(w))
                .map(str::trim)
        })
        .filter(|f| !f.is_empty())
        .collect()
}

pub struct Summary {
    pub kind: &'static str,
    pub text: String,
}

/// One line that says what a call did. `file` is its file when the cut
/// arguments end before the name.
pub fn summarize(name: &str, content: &str, cwd: &str, file: Option<&str>) -> Summary {
    let kind = kind_of(name);
    let args = parse(content);
    let pick = |keys: &[&str]| args.as_ref().map_or_else(String::new, |a| a.pick(keys));
    let plain = if args.is_some() { "" } else { content };
    let or = |a: String, b: &str| if a.is_empty() { b.to_string() } else { a };
    let done = |text: &str| Summary {
        kind,
        text: one_line(text),
    };
    if kind == "Edit" {
        let patch = or(pick(PATCH), plain);
        let files = patch_files(&patch);
        if let Some(first) = files.first() {
            let more = if files.len() > 1 {
                format!(" and {} more", files.len() - 1)
            } else {
                String::new()
            };
            return Summary {
                kind,
                text: short_path(first, cwd) + &more,
            };
        }
    }
    let path = |keys: &[&str]| {
        let p = pick(keys);
        if p.is_empty() { p } else { short_path(&p, cwd) }
    };
    let text = match kind {
        "Run" => pick(COMMAND),
        "Search" => {
            let (what, folder) = (pick(QUERY), path(FOLDER));
            if what.is_empty() || folder.is_empty() {
                what
            } else {
                format!("{what} in {folder}")
            }
        }
        "Agent" => pick(TASK),
        "List" => path(FOLDER),
        "Fetch" => pick(&["url", "Url"]),
        _ => path(FILE),
    };
    if !text.is_empty() {
        return done(&text);
    }
    if matches!(kind, "Edit" | "Write") && args.is_some() {
        return Summary {
            kind,
            text: file.map_or_else(String::new, |f| short_path(f, cwd)),
        };
    }
    let any = [COMMAND, QUERY, &["url"], TASK]
        .iter()
        .map(|keys| pick(keys))
        .find(|t| !t.is_empty());
    let raw = if args.as_ref().is_some_and(|a| a.0.is_empty()) {
        ""
    } else {
        content
    };
    done(&any.unwrap_or_else(|| raw.to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Same,
    Add,
    Del,
    Gap,
}

pub type Rows = Vec<(Sign, String)>;

/// Changed lines of two texts, with all lines around them.
fn line_diff(before: &str, after: &str) -> Rows {
    let split = |s: &str| {
        if s.is_empty() {
            Vec::new()
        } else {
            s.replace('\r', "")
                .split('\n')
                .map(String::from)
                .collect::<Vec<_>>()
        }
    };
    let (a, b) = (split(before), split(after));
    let top = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[top..]
        .iter()
        .rev()
        .zip(b[top..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (x, y) = (&a[top..a.len() - end], &b[top..b.len() - end]);
    let mut rows: Rows = a[..top].iter().map(|l| (Sign::Same, l.clone())).collect();
    if x.len() * y.len() > 400_000 {
        // Too long to compare line by line.
        rows.extend(x.iter().map(|l| (Sign::Del, l.clone())));
        rows.extend(y.iter().map(|l| (Sign::Add, l.clone())));
    } else {
        let w = y.len() + 1;
        let mut common = vec![0u32; (x.len() + 1) * w];
        for i in (0..x.len()).rev() {
            for j in (0..y.len()).rev() {
                common[i * w + j] = if x[i] == y[j] {
                    common[(i + 1) * w + j + 1] + 1
                } else {
                    common[(i + 1) * w + j].max(common[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < x.len() || j < y.len() {
            if i < x.len() && j < y.len() && x[i] == y[j] {
                rows.push((Sign::Same, x[i].clone()));
                i += 1;
                j += 1;
            } else if j >= y.len()
                || (i < x.len() && common[(i + 1) * w + j] >= common[i * w + j + 1])
            {
                rows.push((Sign::Del, x[i].clone()));
                i += 1;
            } else {
                rows.push((Sign::Add, y[j].clone()));
                j += 1;
            }
        }
    }
    rows.extend(a[a.len() - end..].iter().map(|l| (Sign::Same, l.clone())));
    rows
}

/// Three lines around each change.
fn trim_context(rows: Rows) -> Rows {
    let mut near = vec![false; rows.len()];
    for (i, (sign, _)) in rows.iter().enumerate() {
        if *sign != Sign::Same {
            let to = (i + 4).min(rows.len());
            near[i.saturating_sub(3)..to].fill(true);
        }
    }
    let mut out = Rows::new();
    for (i, row) in rows.into_iter().enumerate() {
        if near[i] {
            out.push(row)
        } else if i > 0 && near[i - 1] {
            out.push((Sign::Gap, "…".into()))
        }
    }
    if out.last().is_some_and(|r| r.0 == Sign::Gap) {
        out.pop();
    }
    out
}

/// The changes of an edit call, or `None` when it does not record them.
fn edit_rows(kind: &str, args: Option<&Args>, content: &str) -> Option<Rows> {
    if kind != "Edit" {
        return None;
    }
    let patch = args.map_or_else(|| content.to_string(), |a| a.pick(PATCH));
    if patch.lines().any(|l| {
        ["*** ", "@@", "diff --git", "--- "]
            .iter()
            .any(|p| l.starts_with(p))
    }) {
        return Some(
            patch
                .replace('\r', "")
                .split('\n')
                .map(|l| {
                    if ["*** ", "@@", "diff ", "index ", "--- ", "+++ "]
                        .iter()
                        .any(|p| l.starts_with(p))
                    {
                        return (Sign::Gap, l.to_string());
                    }
                    match l.as_bytes().first() {
                        Some(b'+') => (Sign::Add, l[1..].to_string()),
                        Some(b'-') => (Sign::Del, l[1..].to_string()),
                        _ => (Sign::Same, l.strip_prefix(' ').unwrap_or(l).to_string()),
                    }
                })
                .collect(),
        );
    }
    let args = args?;
    let list = ["edits", "Edits", "ReplacementChunks"]
        .iter()
        .find_map(|k| args.get(k)?.as_array());
    let pair = |get: &dyn Fn(&str) -> Option<String>| -> Option<(String, String)> {
        let first = |keys: &[&str]| keys.iter().find_map(|k| get(k));
        let (old, new) = (first(OLD), first(NEW));
        (old.is_some() || new.is_some()).then(|| (old.unwrap_or_default(), new.unwrap_or_default()))
    };
    let own = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    let pairs: Vec<_> = match list {
        Some(list) => list
            .iter()
            .filter_map(|edit| pair(&|k| own(edit.get(k))))
            .collect(),
        None => pair(&|k| own(args.get(k))).into_iter().collect(),
    };
    let mut rows = Rows::new();
    for (old, new) in pairs {
        if !rows.is_empty() {
            rows.push((Sign::Gap, "…".into()));
        }
        rows.extend(trim_context(line_diff(&old, &new)));
    }
    (!rows.is_empty()).then_some(rows)
}

/// What a call was asked to do, for the opened call.
pub enum Input {
    Diff(Rows),
    Text(String),
    Fields(Vec<(String, String)>),
}

pub fn input(name: &str, content: &str) -> Input {
    let (kind, args) = (kind_of(name), parse(content));
    if let Some(rows) = edit_rows(kind, args.as_ref(), content) {
        return Input::Diff(rows);
    }
    let Some(args) = args else {
        return Input::Text(content.to_string());
    };
    let main = match kind {
        "Run" => args.pick(COMMAND),
        "Write" => args.pick(TEXT),
        _ => String::new(),
    };
    if !main.is_empty() {
        return Input::Text(main);
    }
    Input::Fields(
        args.0
            .into_iter()
            .map(|(key, value)| match value {
                Value::String(text) => (key, text),
                other => (
                    key,
                    serde_json::to_string_pretty(&other).unwrap_or_default(),
                ),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str, content: &str) -> (String, String) {
        let s = summarize(name, content, "/work/app", None);
        (s.kind.to_string(), s.text)
    }

    #[test]
    fn a_call_reads_as_one_line() {
        let own = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            line("Read", r#"{"file_path":"/work/app/src/main.rs"}"#),
            own("Read", "src/main.rs")
        );
        assert_eq!(
            line("Bash", r#"{"command":"cargo test\necho done"}"#),
            own("Run", "cargo test")
        );
        assert_eq!(
            line("shell", r#"{"command":["bash","-lc","make test"]}"#),
            own("Run", "make test")
        );
        assert_eq!(
            line("Grep", r#"{"pattern":"fn main","path":"/work/app/src"}"#),
            own("Search", "fn main in src")
        );
        assert_eq!(
            line(
                "functions.apply_patch",
                "*** Begin Patch\n*** Update File: a.rs\n*** Add File: b.rs\n"
            ),
            own("Edit", "a.rs and 1 more")
        );
        assert_eq!(
            line("Task", r#"{"description":"Look at logs"}"#),
            own("Agent", "Look at logs")
        );
        assert_eq!(line("start_sub_agent", "{}"), own("Agent", ""));
        assert_eq!(
            line("Read", r#"{"file_path":"file:///C:/x/y.rs"}"#),
            own("Read", "C:/x/y.rs")
        );
        let cut = summarize("Edit", r#"{"old_string":"abc"#, "/w", Some("/w/a.rs"));
        assert_eq!(cut.text, "a.rs");
    }

    #[test]
    fn cut_arguments_still_give_their_values() {
        let args = parse(r#"{"command":"ls -la","n":3,"note":"half \u00"#).unwrap();
        assert_eq!(args.pick(&["command"]), "ls -la");
        assert_eq!(args.pick(&["note"]), "half ");
        assert_eq!(parse(r#"{"a":"x\"#).unwrap().pick(&["a"]), "x");
        assert!(parse("plain text").is_none());
    }

    #[test]
    fn an_edit_shows_its_changed_lines() {
        let old: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        let new = old.join("\n").replace("line 10", "line ten");
        let call = serde_json::json!({ "file_path": "a", "old_string": old.join("\n"), "new_string": new }).to_string();
        let Input::Diff(rows) = input("Edit", &call) else {
            panic!("an edit is a diff")
        };
        assert_eq!(rows.iter().filter(|r| r.0 == Sign::Add).count(), 1);
        assert_eq!(rows.iter().filter(|r| r.0 == Sign::Del).count(), 1);
        assert_eq!(rows.iter().filter(|r| r.0 == Sign::Same).count(), 6);
        let Input::Diff(rows) = input("apply_patch", "@@ -1 +1 @@\n-a\n+b\n c") else {
            panic!("a patch is a diff")
        };
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            [Sign::Gap, Sign::Del, Sign::Add, Sign::Same]
        );
        assert!(
            matches!(input("Read", r#"{"b":1,"a":"x"}"#), Input::Fields(f) if f[0].0 == "b" && f[1] == ("a".into(), "x".into()))
        );
    }
}
