//! The colour and the short name of a model, the same on every page. The colour
//! depends only on the name, so a new model never repaints the others. Versions
//! that follow each other are far apart. Ported from `modelColor` of the dashboard.

use rune::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Claude,
    Gemini,
    OpenAi,
    DeepSeek,
    Open,
    Other,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Family::Claude => "Claude",
            Family::Gemini => "Gemini",
            Family::OpenAi => "OpenAI",
            Family::DeepSeek => "DeepSeek",
            Family::Open => "Open models",
            Family::Other => "Other",
        }
    }

    fn palette(self, dark: bool) -> &'static [u32] {
        match (self, dark) {
            (Family::Claude, true) => &[
                0xf4795b, 0xffb84d, 0xffb3a0, 0xb4639a, 0xe0527a, 0xe08a2e, 0xb8433d,
            ],
            (Family::Gemini, true) => &[0x4a63d9, 0x5b8cff, 0xa7b8ff, 0x45c4f0, 0x8b7bff],
            (Family::OpenAi, true) => &[0x2bb3a3, 0xa5d65a, 0x3ecf8e, 0x7fe0c0, 0x1f8a63],
            (Family::DeepSeek, true) => &[0x2aa7b8, 0x7fdbe0, 0x1c7480],
            (Family::Open, true) => &[0xb07cff, 0xe07ad0, 0x7f5bd6, 0xd9a8f5, 0xa8559c],
            (Family::Other, true) => &[0x4a4f58, 0x8a919d, 0xb5bbc5],
            (Family::Claude, false) => &[
                0xec6a49, 0xf2a01f, 0xf59a86, 0xa8558d, 0xd6406b, 0xc9741a, 0xa63a34,
            ],
            (Family::Gemini, false) => &[0x3f55cf, 0x4478f5, 0x8c9ff5, 0x1fa9db, 0x7563f0],
            (Family::OpenAi, false) => &[0x1f9c8e, 0x86bd35, 0x27b575, 0x5cc7a4, 0x17734f],
            (Family::DeepSeek, false) => &[0x1b8fa0, 0x58c0c8, 0x155f6a],
            (Family::Open, false) => &[0x9a5ff0, 0xcf5cbd, 0x6a45c2, 0xbd85e0, 0x8f4085],
            (Family::Other, false) => &[0xc3c8d0, 0x7d8592, 0xa0a7b3],
        }
    }

    /// Where each line of models starts, so that lines that people use
    /// together get different colours.
    fn line_starts(self) -> &'static [(&'static str, usize)] {
        match self {
            Family::Claude => &[("opus", 3), ("fable", 4), ("sonnet", 0), ("haiku", 2)],
            Family::Gemini => &[
                ("neon", 0),
                ("hydrogen", 2),
                ("helium", 3),
                ("pro", 1),
                ("flash", 0),
            ],
            Family::OpenAi => &[("mini", 1), ("luna", 2), ("gpt", 0)],
            _ => &[],
        }
    }
}

pub fn family(name: &str) -> Family {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["claude", "opus", "sonnet", "haiku", "fable"]) {
        return Family::Claude;
    }
    if has(&["gemini", "hydrogen", "neon"]) {
        return Family::Gemini;
    }
    if has(&["gpt", "codex", "o1", "o3", "o4"]) {
        return Family::OpenAi;
    }
    if has(&["deepseek"]) {
        return Family::DeepSeek;
    }
    let open = [
        "minimax",
        "qwen",
        "llama",
        "kimi",
        "mistral",
        "openrouter",
        "space-bunny",
        "muse",
        "beam",
        "auto",
    ];
    if has(&open) {
        Family::Open
    } else {
        Family::Other
    }
}

/// The model without its provider and effort level.
pub fn base_model(name: &str) -> &str {
    let name = if name.is_empty() { "Other" } else { name };
    let mut rest = name.rsplit('/').next().unwrap_or(name);
    let levels = [
        "tiered", "minimal", "low", "medium", "high", "xhigh", "thinking", "preview", "n", "h",
    ];
    while let Some((front, last)) = rest.rsplit_once('-') {
        if !levels.iter().any(|l| last.eq_ignore_ascii_case(l)) {
            break;
        }
        rest = front;
    }
    rest
}

/// Models of one family side by side, in the order they came.
pub fn grouped(names: Vec<String>) -> Vec<String> {
    let mut families: Vec<Family> = Vec::new();
    for name in &names {
        let f = family(name);
        if !families.contains(&f) {
            families.push(f);
        }
    }
    let mut names = names;
    names.sort_by_key(|n| families.iter().position(|f| *f == family(n)));
    names
}

/// The first version in a name: `claude-sonnet-4-5` is 4 and 5. A long number
/// such as a date is no version.
fn version(name: &str) -> (usize, usize) {
    let b = name.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let number = |from: usize, len: usize| {
        (0..len)
            .all(|i| digit(from + i))
            .then(|| name[from..from + len].parse().unwrap_or(0))
    };
    for start in 0..b.len() {
        for len in [2, 1] {
            let Some(major) = number(start, len) else {
                continue;
            };
            let after = start + len;
            if matches!(b.get(after), Some(b'.' | b'-')) {
                for len in [2, 1] {
                    if let Some(minor) = number(after + 1, len).filter(|_| !digit(after + 1 + len))
                    {
                        return (major, minor);
                    }
                }
            }
            if !digit(after) {
                return (major, 0);
            }
        }
    }
    (0, 0)
}

fn hash(text: &str) -> u32 {
    text.chars()
        .fold(2166136261u32, |h, c| (h ^ c as u32).wrapping_mul(16777619))
}

pub fn color(dark: bool, name: &str) -> Color {
    let key = base_model(name).to_lowercase();
    let family = family(&key);
    let palette = family.palette(dark);
    if key == "other" {
        return Color::srgb(palette[0]);
    }
    let (major, minor) = version(&key);
    let start = family
        .line_starts()
        .iter()
        .find(|(word, _)| key.contains(word))
        .map_or_else(
            || {
                let words: Vec<&str> = key
                    .split(|c: char| !c.is_ascii_lowercase())
                    .filter(|w| !w.is_empty())
                    .collect();
                hash(&words.join(" ")) as usize
            },
            |(_, start)| *start,
        );
    Color::srgb(palette[(start + 4 * major + minor) % palette.len()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_match_the_dashboard() {
        // Made with `modelColor` of the original app.js, dark theme.
        for (name, hex) in [
            ("claude-sonnet-4-5", 0xf4795b),
            ("claude-opus-4-5", 0xb4639a),
            ("gemini-3-pro", 0x45c4f0),
            ("gemini-2.5-pro", 0x8b7bff),
            ("gpt-5", 0x2bb3a3),
            ("deepseek-v3p1", 0x2aa7b8),
            ("kimi-k2", 0x7f5bd6),
            ("accounts/fireworks/models/qwen3-coder-480b", 0xe07ad0),
            ("mistral-medium-2508", 0x7f5bd6),
            ("gpt-4o-mini", 0x3ecf8e),
            ("o4-mini-high", 0x3ecf8e),
            ("claude-3-5-sonnet-20241022", 0xb4639a),
            ("glm-4.6", 0x8a919d),
            ("Other", 0x4a4f58),
        ] {
            assert_eq!(color(true, name), Color::srgb(hex), "{name}");
        }
    }

    #[test]
    fn versions_and_levels_are_found() {
        assert_eq!(version("claude-3-5-sonnet-20241022"), (3, 5));
        assert_eq!(version("gpt-4o"), (4, 0));
        assert_eq!(version("gpt-4-0613"), (4, 0));
        assert_eq!(version("gemini-2.5-pro"), (2, 5));
        assert_eq!(version("o"), (0, 0));
        assert_eq!(base_model("openai/gpt-5-high"), "gpt-5");
        assert_eq!(base_model("gemini-3-pro-preview"), "gemini-3-pro");
        assert_eq!(base_model(""), "Other");
    }

    #[test]
    fn families_stay_together() {
        let names = [
            "claude-opus-4-5",
            "gpt-5",
            "claude-sonnet-4-5",
            "gemini-3-pro",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            grouped(names),
            [
                "claude-opus-4-5",
                "claude-sonnet-4-5",
                "gpt-5",
                "gemini-3-pro"
            ]
        );
    }
}
