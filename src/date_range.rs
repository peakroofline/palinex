use chrono::{Datelike, Duration, NaiveDate, Utc};

/// Inclusive UTC calendar-day date range used by historical analytics.
///
/// All date boundaries are interpreted as UTC days (YYYY-MM-DD) and compared
/// against the UTC date prefix of stored ISO-8601 timestamps or `model_usage.day`.
/// Records without a timestamp are excluded from dated ranges and counted in
/// data-quality reporting instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateRange {
    pub kind: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

impl Default for DateRange {
    fn default() -> Self {
        Self {
            kind: "all".to_string(),
            from: None,
            to: None,
        }
    }
}

fn parse_day(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 {
        return None;
    }
    NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()
}

fn day_string(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

impl DateRange {
    pub fn resolve(range: Option<&str>, from: Option<&str>, to: Option<&str>) -> Self {
        Self::resolve_at(range, from, to, Utc::now().date_naive())
    }

    pub fn resolve_at(
        range: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        today: NaiveDate,
    ) -> Self {
        let normalized_kind = range
            .unwrap_or("")
            .trim()
            .to_lowercase()
            .replace(['-', ' '], "_");
        let kind = match normalized_kind.as_str() {
            "24h" | "last_24h" => "24h",
            "today" => "today",
            "yesterday" => "yesterday",
            "7d" | "last_7" | "last_7_days" => "7d",
            "30d" | "last_30" | "last_30_days" => "30d",
            "90d" | "last_90" | "last_90_days" => "90d",
            "180d" | "last_180" | "last_180_days" => "180d",
            "365d" | "1y" | "last_365" | "last_365_days" => "365d",
            "this_month" => "this_month",
            "previous_month" | "prev_month" => "previous_month",
            "this_year" => "this_year",
            "all" | "all_time" => "all",
            "custom" => "custom",
            _ => {
                if from.is_some() || to.is_some() {
                    "custom"
                } else {
                    "all"
                }
            }
        };

        let (start, end): (Option<NaiveDate>, Option<NaiveDate>) = match kind {
            "today" => (Some(today), Some(today)),
            "yesterday" => {
                let d = today - Duration::days(1);
                (Some(d), Some(d))
            }
            // Narrowed to the exact time by `window::apply`.
            "24h" => (Some(today - Duration::days(1)), Some(today)),
            "7d" => (Some(today - Duration::days(6)), Some(today)),
            "30d" => (Some(today - Duration::days(29)), Some(today)),
            "90d" => (Some(today - Duration::days(89)), Some(today)),
            "180d" => (Some(today - Duration::days(179)), Some(today)),
            "365d" => (Some(today - Duration::days(364)), Some(today)),
            "this_month" => {
                let first =
                    NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
                (Some(first), Some(today))
            }
            "previous_month" => {
                let first_this =
                    NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
                let last_prev = first_this - Duration::days(1);
                let first_prev = NaiveDate::from_ymd_opt(last_prev.year(), last_prev.month(), 1)
                    .unwrap_or(last_prev);
                (Some(first_prev), Some(last_prev))
            }
            "this_year" => {
                let first = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
                (Some(first), Some(today))
            }
            "custom" => {
                let mut start = from.and_then(parse_day);
                let mut end = to.and_then(parse_day);
                if let (Some(s), Some(e)) = (start, end) {
                    if s > e {
                        std::mem::swap(&mut start, &mut end);
                    }
                }
                (start, end)
            }
            _ => (None, None),
        };

        Self {
            kind: kind.to_string(),
            from: start.map(day_string),
            to: end.map(day_string),
        }
    }

    pub fn from_strs(from: Option<&str>, to: Option<&str>) -> Self {
        Self {
            kind: if from.is_some() || to.is_some() {
                "custom".to_string()
            } else {
                "all".to_string()
            },
            from: from.and_then(parse_day).map(day_string),
            to: to.and_then(parse_day).map(day_string),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.to.is_none()
    }

    #[allow(dead_code)]
    pub fn day_count(&self) -> Option<i64> {
        let from = parse_day(self.from.as_deref()?)?;
        let to = parse_day(self.to.as_deref()?)?;
        Some((to - from).num_days() + 1)
    }

    /// Previous period with the same inclusive day count.
    pub fn previous_equivalent(&self) -> Self {
        let (Some(from), Some(to)) = (
            self.from.as_deref().and_then(parse_day),
            self.to.as_deref().and_then(parse_day),
        ) else {
            return Self::default();
        };
        let days = (to - from).num_days() + 1;
        let prev_to = from - Duration::days(1);
        let prev_from = prev_to - Duration::days(days - 1);
        Self {
            kind: "previous_equivalent".to_string(),
            from: Some(day_string(prev_from)),
            to: Some(day_string(prev_to)),
        }
    }

    pub fn previous_month(&self, today: NaiveDate) -> Self {
        let anchor = self.to.as_deref().and_then(parse_day).unwrap_or(today);
        let first_this =
            NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1).unwrap_or(anchor);
        let last_prev = first_this - Duration::days(1);
        let first_prev =
            NaiveDate::from_ymd_opt(last_prev.year(), last_prev.month(), 1).unwrap_or(last_prev);
        Self {
            kind: "previous_month".to_string(),
            from: Some(day_string(first_prev)),
            to: Some(day_string(last_prev)),
        }
    }

    pub fn previous_year(&self, today: NaiveDate) -> Self {
        let (from, to) = match (
            self.from.as_deref().and_then(parse_day),
            self.to.as_deref().and_then(parse_day),
        ) {
            (Some(f), Some(t)) => (
                NaiveDate::from_ymd_opt(f.year() - 1, f.month(), f.day()),
                NaiveDate::from_ymd_opt(t.year() - 1, t.month(), t.day()),
            ),
            _ => {
                let last_year = today.year() - 1;
                (
                    NaiveDate::from_ymd_opt(last_year, 1, 1),
                    NaiveDate::from_ymd_opt(last_year, 12, 31),
                )
            }
        };
        Self {
            kind: "previous_year".to_string(),
            from: from.map(day_string),
            to: to.map(day_string),
        }
    }

    pub fn comparison(&self, mode: &str, today: NaiveDate) -> Option<Self> {
        // Nothing comes before "all time", so there is nothing to compare.
        // Older data is not loaded for the 24-hour view either.
        if self.is_empty() || self.kind == "24h" {
            return None;
        }
        match mode.trim().to_lowercase().as_str() {
            "" | "none" | "off" => None,
            "previous" | "previous_period" | "previous_equivalent" => {
                Some(self.previous_equivalent())
            }
            "previous_month" | "month" => Some(self.previous_month(today)),
            "previous_year" | "year" => Some(self.previous_year(today)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn resolves_named_ranges_with_exact_inclusive_boundaries() {
        let today = date(2026, 12, 16);
        let r = DateRange::resolve_at(Some("7d"), None, None, today);
        assert_eq!(r.from.as_deref(), Some("2026-12-10"));
        assert_eq!(r.to.as_deref(), Some("2026-12-16"));
        assert_eq!(r.day_count(), Some(7));

        let r30 = DateRange::resolve_at(Some("30d"), None, None, today);
        assert_eq!(r30.from.as_deref(), Some("2026-11-17"));
        assert_eq!(r30.to.as_deref(), Some("2026-12-16"));

        let r90 = DateRange::resolve_at(Some("90d"), None, None, today);
        assert_eq!(r90.from.as_deref(), Some("2026-09-18"));
        let r365 = DateRange::resolve_at(Some("1y"), None, None, today);
        assert_eq!(r365.from.as_deref(), Some("2025-12-17"));
        assert_eq!(r365.day_count(), Some(365));

        let today_r = DateRange::resolve_at(Some("today"), None, None, today);
        assert_eq!(today_r.from.as_deref(), Some("2026-12-16"));
        assert_eq!(today_r.to.as_deref(), Some("2026-12-16"));

        let y = DateRange::resolve_at(Some("yesterday"), None, None, today);
        assert_eq!(y.from.as_deref(), Some("2026-12-15"));
        assert_eq!(y.to.as_deref(), Some("2026-12-15"));
    }

    #[test]
    fn resolves_month_year_and_custom_ranges() {
        let today = date(2026, 1, 15);
        let this_month = DateRange::resolve_at(Some("this_month"), None, None, today);
        assert_eq!(this_month.from.as_deref(), Some("2026-01-01"));
        assert_eq!(this_month.to.as_deref(), Some("2026-01-15"));

        let prev_month = DateRange::resolve_at(Some("previous_month"), None, None, today);
        assert_eq!(prev_month.from.as_deref(), Some("2025-12-01"));
        assert_eq!(prev_month.to.as_deref(), Some("2025-12-31"));

        let this_year = DateRange::resolve_at(Some("this_year"), None, None, today);
        assert_eq!(this_year.from.as_deref(), Some("2026-01-01"));
        assert_eq!(this_year.to.as_deref(), Some("2026-01-15"));

        let custom = DateRange::resolve_at(
            Some("custom"),
            Some("2026-02-01"),
            Some("2026-02-10"),
            today,
        );
        assert_eq!(custom.from.as_deref(), Some("2026-02-01"));
        assert_eq!(custom.to.as_deref(), Some("2026-02-10"));

        let reversed = DateRange::resolve_at(
            Some("custom"),
            Some("2026-02-10"),
            Some("2026-02-01"),
            today,
        );
        assert_eq!(reversed.from.as_deref(), Some("2026-02-01"));
        assert_eq!(reversed.to.as_deref(), Some("2026-02-10"));

        let all = DateRange::resolve_at(Some("all"), None, None, today);
        assert!(all.is_empty());
    }

    #[test]
    fn computes_previous_equivalent_month_and_year() {
        let today = date(2026, 12, 16);
        let r = DateRange::resolve_at(
            Some("custom"),
            Some("2026-03-01"),
            Some("2026-03-10"),
            today,
        );
        let prev = r.previous_equivalent();
        assert_eq!(prev.from.as_deref(), Some("2026-02-19"));
        assert_eq!(prev.to.as_deref(), Some("2026-02-28"));

        let prev_month = r.previous_month(today);
        assert_eq!(prev_month.from.as_deref(), Some("2026-02-01"));
        assert_eq!(prev_month.to.as_deref(), Some("2026-02-28"));

        let prev_year = r.previous_year(today);
        assert_eq!(prev_year.from.as_deref(), Some("2025-03-01"));
        assert_eq!(prev_year.to.as_deref(), Some("2025-03-10"));
    }
}
