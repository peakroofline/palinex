//! Numbers, money and dates, written as in the dashboard.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};

/// The name of the system in a message, such as "Windows did not save it".
pub fn system_name() -> &'static str {
    system_name_of(std::env::consts::OS)
}

pub fn system_name_of(os: &str) -> &'static str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        _ => "The system",
    }
}

/// What this program is called on `os`, such as "Windows app".
pub fn app_name_of(os: &str) -> &'static str {
    match os {
        "windows" => "Windows app",
        "macos" => "macOS app",
        _ => "Desktop app",
    }
}

pub fn number(n: impl Into<f64>) -> String {
    let n = n.into();
    let (whole, part) = (n.abs().trunc() as u64, n.abs().fract());
    let mut out = group(whole);
    if part > 0.0005 {
        let digits = format!("{part:.3}");
        out.push_str(digits.trim_start_matches('0').trim_end_matches('0'));
    }
    if n < 0.0 { format!("-{out}") } else { out }
}

fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn compact(n: impl Into<f64>) -> String {
    let n = n.into();
    match n.abs() {
        a if a >= 1e9 => format!("{:.2}B", n / 1e9),
        a if a >= 1e6 => format!("{:.1}M", n / 1e6),
        a if a >= 1e3 => format!("{:.1}K", n / 1e3),
        _ => number(n),
    }
}

pub fn usd(n: f64) -> String {
    let cents = (n.abs() * 100.0).round() as u64;
    format!(
        "{}${}.{:02}",
        if n < 0.0 && cents > 0 { "-" } else { "" },
        group(cents / 100),
        cents % 100
    )
}

pub fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}

/// "3 sessions", "1 session".
pub fn count(n: i64, one: &str) -> String {
    count_as(n, one, &format!("{one}s"))
}

pub fn count_as(n: i64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        number(n as f64),
        if n.abs() == 1 { one } else { many }
    )
}

pub fn or_dash<T>(value: Option<T>, write: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|| "—".into(), write)
}

pub fn date(iso: &str) -> Option<DateTime<Local>> {
    if let Ok(d) = DateTime::parse_from_rfc3339(iso) {
        return Some(d.with_timezone(&Local));
    }
    for form in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(iso, form) {
            return Some(d.and_utc().with_timezone(&Local));
        }
    }
    NaiveDate::parse_from_str(iso, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().with_timezone(&Local))
}

fn write(iso: &str, form: &str, keep: usize) -> String {
    if iso.is_empty() {
        return "—".into();
    }
    date(iso).map_or_else(
        || iso.chars().take(keep).collect(),
        |d| d.format(form).to_string(),
    )
}

/// "Dec 21, 14:05"
pub fn short_date(iso: &str) -> String {
    write(iso, "%b %-d, %H:%M", 16)
}
/// "Dec 21, 2026, 14:05"
pub fn full_date(iso: &str) -> String {
    write(iso, "%b %-d, %Y, %H:%M", 19)
}
pub fn time(iso: &str) -> String {
    write(iso, "%H:%M:%S", 19)
}
/// "Dec 21"
pub fn day(iso: &str) -> String {
    NaiveDate::parse_from_str(iso.get(..10).unwrap_or(iso), "%Y-%m-%d")
        .map_or_else(|_| iso.into(), |d| d.format("%b %-d").to_string())
}

/// "just now", "5 min ago", "3 hr ago", "2 d ago", then the date.
pub fn ago(iso: &str) -> String {
    let Some(d) = date(iso) else {
        return iso.chars().take(19).collect();
    };
    let minutes = (Utc::now() - d.with_timezone(&Utc)).num_minutes();
    match minutes {
        ..1 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} hr ago", minutes / 60),
        1440..20160 => format!("{} d ago", minutes / 1440),
        _ => d.format("%b %-d, %Y").to_string(),
    }
}

/// "850 ms", "12.4 s", "3 min 20 s", "2 hr 5 min"
pub fn duration_ms(ms: f64) -> String {
    let s = ms / 1000.0;
    match s {
        s if s < 1.0 => format!("{ms:.0} ms"),
        s if s < 60.0 => format!("{s:.1} s"),
        s if s < 3600.0 => format!("{} min {} s", s as u64 / 60, s as u64 % 60),
        s => format!("{} hr {} min", s as u64 / 3600, s as u64 % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_in_the_dashboard() {
        assert_eq!(
            [number(1234567), number(0), number(-1200), number(2.5)],
            ["1,234,567", "0", "-1,200", "2.5"]
        );
        assert_eq!(
            [
                compact(999),
                compact(1234),
                compact(2_500_000),
                compact(3.1e9)
            ],
            ["999", "1.2K", "2.5M", "3.10B"]
        );
        assert_eq!(
            [usd(0.0), usd(1234.5), usd(-0.004), usd(-3.0)],
            ["$0.00", "$1,234.50", "$0.00", "-$3.00"]
        );
        assert_eq!(
            [count(1, "session"), count(42, "session")],
            ["1 session", "42 sessions"]
        );
    }
}
