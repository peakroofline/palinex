//! Numbers, dates and model names, written as on the dashboard's Trends page.

use chrono::{Datelike, NaiveDate};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sept", "Oct", "Nov", "Dec",
];

pub fn date(day: i64) -> NaiveDate {
    chrono::DateTime::from_timestamp(day * super::model::DAY, 0)
        .unwrap_or_default()
        .date_naive()
}
fn month(d: NaiveDate) -> &'static str {
    MONTHS[d.month0() as usize]
}
/// "3 Dec"
pub fn short_day(day: i64) -> String {
    let d = date(day);
    format!("{} {}", d.day(), month(d))
}
/// "3 Dec 2026"
pub fn full_day(day: i64) -> String {
    format!("{} {}", short_day(day), date(day).year())
}
/// "Dec 2026"
pub fn month_name(day: i64) -> String {
    let d = date(day);
    format!("{} {}", month(d), d.year())
}
/// "2026-12-03"
pub fn iso(day: i64) -> String {
    date(day).format("%Y-%m-%d").to_string()
}

/// A number with this many decimals. A half goes up.
fn fixed(v: f64, decimals: i32) -> String {
    let scaled = v * 10f64.powi(decimals);
    let half = scaled.fract() == 0.5 && (v * 2f64.powi(decimals + 1)).fract() == 0.0;
    let v = if half {
        scaled.ceil() / 10f64.powi(decimals)
    } else {
        v
    };
    format!("{v:.0$}", decimals as usize)
}
pub fn round(v: f64) -> f64 {
    (v + 0.5).floor()
}
/// One decimal.
pub fn tenth(v: f64) -> f64 {
    fixed(v, 1).parse().unwrap_or(v)
}

pub fn number(v: f64) -> String {
    if v >= 10.0 || v.fract() == 0.0 {
        px_ui::fmt::number(round(v))
    } else {
        fixed(v, 1)
    }
}
pub fn percent(v: f64) -> String {
    if v > 0.0 && v < 0.01 {
        "<1%".into()
    } else {
        format!("{}%", round(v * 100.0))
    }
}
pub fn tokens(v: f64) -> String {
    match v {
        v if v >= 1e10 => fixed(v / 1e9, 1) + "B",
        v if v >= 1e9 => fixed(v / 1e9, 2) + "B",
        v if v >= 1e7 => format!("{}M", round(v / 1e6)),
        v if v >= 1e6 => fixed(v / 1e6, 1) + "M",
        v if v >= 1000.0 => format!("{}K", round(v / 1000.0)),
        v => round(v).to_string(),
    }
}
pub fn duration(s: f64) -> String {
    match s {
        s if s >= 3600.0 => number(tenth(s / 3600.0)) + " h",
        s if s >= 60.0 => number(tenth(s / 60.0)) + " min",
        s => format!("{} s", round(s)),
    }
}
/// For an axis: "12m", "1.5h".
pub fn brief(s: f64) -> String {
    duration(s).replacen(" min", "m", 1).replacen(' ', "", 1)
}

pub fn change(ratio: f64) -> String {
    match ratio {
        r if r >= 1.995 => format!("▲ {}×", number(tenth(r))),
        r if r >= 1.05 => format!("▲ {}", percent(r - 1.0)),
        r if r <= 0.95 => format!("▼ {}", percent(1.0 - r)),
        _ => "same".into(),
    }
}

/// The log does not name the model.
pub fn unnamed(id: &str) -> bool {
    id.contains("unknown") || id == "default"
}

pub fn model_name(id: &str) -> String {
    if id == "auto" {
        return "Nexus router".into();
    }
    if unnamed(id) {
        return "Not recorded".into();
    }
    // The dash of a version is a point: 4-5 is 4.5, but 4-20250929 is not.
    let chars: Vec<char> = id.chars().collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let (mut dotted, mut i) = (String::new(), 0);
    while i < chars.len() {
        if digit(i) && chars.get(i + 1) == Some(&'-') && digit(i + 2) && !digit(i + 3) {
            dotted.extend([chars[i], '.', chars[i + 2]]);
            i += 3;
        } else {
            dotted.push(chars[i]);
            i += 1;
        }
    }
    let words: Vec<String> = dotted
        .split('-')
        .map(|w| match w {
            "gpt" => "GPT".into(),
            "glm" => "GLM".into(),
            "deepseek" => "DeepSeek".into(),
            "minimax" => "MiniMax".into(),
            w => {
                let mut c = w.chars();
                c.next()
                    .map_or_else(String::new, |first| first.to_uppercase().chain(c).collect())
            }
        })
        .collect();
    let name = words.join(" ");
    match name.strip_prefix("GPT ") {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => format!("GPT-{rest}"),
        _ => name,
    }
}

pub fn agent_name(id: &str) -> String {
    match id {
        "claude_code" => "Claude Code",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "codex_cli" => "Codex CLI",
        "gemini_cli" => "Gemini CLI",
        "deepseek_dsh" => "DeepSeek",
        "mistral_vibe" => "Mistral Vibe",
        "cursor" => "Cursor",
        "copilot_cli" => "Copilot CLI",
        "hermes" => "Hermes",
        "pi" => "Pi",
        other => other,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_go_up_and_small_shares_stay_visible() {
        assert_eq!(
            [fixed(0.25, 1), fixed(0.15, 1), fixed(1.125, 2)],
            ["0.3", "0.1", "1.13"]
        );
        assert_eq!(
            [percent(0.004), percent(0.0), percent(0.125)],
            ["<1%", "0%", "13%"]
        );
        assert_eq!(
            [change(2.0), change(1.2), change(1.0), change(0.5)],
            ["▲ 2×", "▲ 20%", "same", "▼ 50%"]
        );
    }

    #[test]
    fn model_names_read_well() {
        let names = [
            "claude-opus-4-5",
            "gpt-5.1-codex",
            "claude-sonnet-4-20250514",
            "default",
            "auto",
            "deepseek-v3p1",
        ]
        .map(model_name);
        assert_eq!(
            names,
            [
                "Claude Opus 4.5",
                "GPT-5.1 Codex",
                "Claude Sonnet 4 20250514",
                "Not recorded",
                "Nexus router",
                "DeepSeek V3p1"
            ]
        );
    }
}
