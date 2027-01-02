//! SPEC §25.4 — market calendar.
//!
//! A weekend is a 47-hour gap. Without a calendar every timeframe
//! invalidates and rebuilds each Monday because [`advance()`] cannot
//! distinguish "feed dropped" from "market closed" (PHASE2 pitfall 22).
//!
//! [`Calendar::is_open`] answers "is a bar expected with close time t?";
//! [`Calendar::expected_bars_between`] counts how many bar-close
//! timestamps the calendar expects strictly after `a` and up to and
//! including `b`. The ring buffer uses the second to decide whether a
//! gap is expected or real.
//!
//! [`GoldCalendar`] encodes the default XAUUSD session — Sunday 22:00
//! UTC open, Friday 22:00 UTC close — with an optional set of holiday
//! dates (treated as closed for the whole UTC day). Real deployments
//! load this from `~/.kairos/calendar.toml` (§25.4).
//!
//! [`advance()`]: super::ring::RingBuffer::advance

use std::collections::HashSet;

use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc, Weekday};

use crate::model::Timeframe;

/// A market calendar.
///
/// Implementations answer two questions: whether a specific bar-close
/// time is during open hours, and — integrating over that — how many
/// bar closes are expected strictly after `a` and at or before `b`.
pub trait Calendar: std::fmt::Debug {
    /// Whether the market is considered open at UTC time `t`. The answer
    /// is used for bar-close times: if `is_open(t)` is false, no bar
    /// with close time `t` is expected on any timeframe.
    fn is_open(&self, t: DateTime<Utc>) -> bool;

    /// Whether a bar with close time `close` on `tf` is expected.
    ///
    /// A bar covers the half-open interval `(close - tf, close]`. The
    /// broker convention is that the bar is emitted iff some of that
    /// interval is open — equivalently, iff the instant just before
    /// close is open. Probing at `close - 1 s` matches that convention
    /// and settles the two boundary cases of [`GoldCalendar`]: the
    /// Friday 22:00 bar IS expected (the last minute of the week); the
    /// Sunday 22:00 bar is NOT (its minute lies entirely before reopen).
    fn bar_expected(&self, _tf: Timeframe, close: DateTime<Utc>) -> bool {
        self.is_open(close - chrono::Duration::seconds(1))
    }

    /// Number of bar-close timestamps expected in `(a, b]` for `tf`.
    ///
    /// Default implementation walks the interval in `tf`-aligned steps
    /// and counts the expected ones via [`bar_expected`]. `O((b - a) /
    /// tf)` — fine for the typical use of checking a gap of up to a
    /// few hundred bars.
    ///
    /// [`bar_expected`]: Calendar::bar_expected
    fn expected_bars_between(&self, tf: Timeframe, a: DateTime<Utc>, b: DateTime<Utc>) -> usize {
        if b <= a {
            return 0;
        }
        let step = chrono::Duration::seconds(tf.seconds());
        let mut count: usize = 0;
        let mut t = a + step;
        while t <= b {
            if self.bar_expected(tf, t) {
                count += 1;
            }
            t += step;
        }
        count
    }
}

/// The default gold (XAUUSD) calendar: Sunday 22:00 UTC → Friday 22:00
/// UTC, with an explicit holiday set. Holidays are identified by the UTC
/// date (`NaiveDate`); the whole 24 h UTC day is treated as closed.
///
/// Boundary convention:
///
/// - Sunday 22:00:00 UTC is OPEN (the first bar close of the week is the
///   M1 bar covering 21:59–22:00).
/// - Friday 22:00:00 UTC is CLOSED (the last M1 bar of the week closes
///   at 22:00:00 — at exactly 22:00, the market has just closed and no
///   further bars are expected).
///
/// These are the boundaries PHASE2 pitfall 22 is about: any other choice
/// makes every Monday morning look like a feed drop.
#[derive(Debug, Clone, Default)]
pub struct GoldCalendar {
    holidays: HashSet<NaiveDate>,
    open_weekday_hour: u32,
    close_weekday_hour: u32,
}

impl GoldCalendar {
    /// New calendar with no holidays, default gold hours.
    #[must_use]
    pub fn new() -> Self {
        Self {
            holidays: HashSet::new(),
            open_weekday_hour: 22,  // Sunday reopens at 22:00 UTC
            close_weekday_hour: 22, // Friday closes at 22:00 UTC
        }
    }

    /// Calendar with an explicit set of UTC holiday dates.
    #[must_use]
    pub fn with_holidays(holidays: impl IntoIterator<Item = NaiveDate>) -> Self {
        Self {
            holidays: holidays.into_iter().collect(),
            open_weekday_hour: 22,
            close_weekday_hour: 22,
        }
    }

    /// Add a holiday date (whole UTC day treated as closed).
    pub fn add_holiday(&mut self, date: NaiveDate) {
        self.holidays.insert(date);
    }
}

impl Calendar for GoldCalendar {
    fn is_open(&self, t: DateTime<Utc>) -> bool {
        if self.holidays.contains(&t.date_naive()) {
            return false;
        }
        match t.weekday() {
            Weekday::Sat => false,
            // Sunday: closed before the reopen hour, open from the
            // reopen hour onward. At exactly 22:00:00, open.
            Weekday::Sun => t.hour() >= self.open_weekday_hour,
            // Friday: open until the close hour. At exactly 22:00:00,
            // closed.
            Weekday::Fri => t.hour() < self.close_weekday_hour,
            _ => true, // Mon – Thu
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, mo: u32, d: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, m, s).unwrap()
    }

    // 2027-01-02 is a Saturday, 2027-01-03 is a Sunday, 2027-01-04 is Monday.
    // Sanity anchor: confirm the weekday the rest of the tests rest on.
    #[test]
    fn test_anchor_weekdays() {
        assert_eq!(at(2027, 1, 2, 12, 0, 0).weekday(), Weekday::Sat);
        assert_eq!(at(2027, 1, 3, 12, 0, 0).weekday(), Weekday::Sun);
        assert_eq!(at(2027, 1, 4, 12, 0, 0).weekday(), Weekday::Mon);
        assert_eq!(at(2027, 1, 8, 12, 0, 0).weekday(), Weekday::Fri);
    }

    // Saturday: closed all day.
    #[test]
    fn saturday_is_always_closed() {
        let cal = GoldCalendar::new();
        assert!(!cal.is_open(at(2027, 1, 2, 0, 0, 0)));
        assert!(!cal.is_open(at(2027, 1, 2, 12, 0, 0)));
        assert!(!cal.is_open(at(2027, 1, 2, 23, 59, 59)));
    }

    // Sunday: closed before 22:00 UTC, open from 22:00 onward.
    #[test]
    fn sunday_opens_at_22_utc() {
        let cal = GoldCalendar::new();
        assert!(!cal.is_open(at(2027, 1, 3, 21, 59, 59)));
        assert!(cal.is_open(at(2027, 1, 3, 22, 0, 0)));
        assert!(cal.is_open(at(2027, 1, 3, 23, 59, 59)));
    }

    // Friday: open until 22:00 UTC, closed from 22:00 onward.
    #[test]
    fn friday_closes_at_22_utc() {
        let cal = GoldCalendar::new();
        assert!(cal.is_open(at(2027, 1, 8, 21, 59, 59)));
        assert!(!cal.is_open(at(2027, 1, 8, 22, 0, 0)));
        assert!(!cal.is_open(at(2027, 1, 8, 23, 59, 59)));
    }

    // Mon–Thu: open all day.
    #[test]
    fn midweek_is_open_all_day() {
        let cal = GoldCalendar::new();
        for h in 0..24 {
            assert!(cal.is_open(at(2027, 1, 4, h, 30, 0)), "Mon {h}:30");
            assert!(cal.is_open(at(2027, 1, 7, h, 30, 0)), "Thu {h}:30");
        }
    }

    // Holiday override: the whole UTC day is closed regardless of weekday.
    #[test]
    fn holiday_overrides_weekday_open() {
        let cal = GoldCalendar::with_holidays([NaiveDate::from_ymd_opt(2027, 1, 4).unwrap()]);
        // Monday 2027-01-04 would be open — holiday closes it.
        assert!(!cal.is_open(at(2027, 1, 4, 10, 0, 0)));
        // Adjacent Tuesday still open.
        assert!(cal.is_open(at(2027, 1, 5, 10, 0, 0)));
    }

    // SPEC §25.4 — the gate case. The weekend gap from Friday 22:00
    // UTC (last bar of the week closes here) to Sunday 22:00 UTC (the
    // market reopens here; the first M1 bar of the new week closes at
    // 22:01) has ZERO expected bars on every timeframe. Without this,
    // PHASE2 pitfall 22 fires every Monday.
    #[test]
    fn friday_close_to_sunday_open_has_zero_expected_bars() {
        let cal = GoldCalendar::new();
        let fri_close = at(2027, 1, 8, 22, 0, 0);
        let sun_open = at(2027, 1, 10, 22, 0, 0);
        for tf in [
            Timeframe::M1,
            Timeframe::M5,
            Timeframe::M15,
            Timeframe::H1,
            Timeframe::H4,
            Timeframe::D1,
        ] {
            assert_eq!(
                cal.expected_bars_between(tf, fri_close, sun_open),
                0,
                "{tf:?} over weekend must be 0 expected bars"
            );
        }
    }

    // A gap entirely inside the trading week produces the expected count.
    #[test]
    fn midweek_gap_counts_bars_exactly() {
        let cal = GoldCalendar::new();
        // Monday 10:00 -> Monday 10:05, M1: 5 bars expected.
        let a = at(2027, 1, 4, 10, 0, 0);
        let b = at(2027, 1, 4, 10, 5, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, b), 5);
        assert_eq!(cal.expected_bars_between(Timeframe::M5, a, b), 1);
    }

    // Gap that straddles the Friday close: only the open-hours portion
    // contributes. Fri 21:55 -> Sat 02:00. M1 bar close times in the
    // interval: 21:56, 21:57, 21:58, 21:59, 22:00. Each covers the
    // minute ending at the close: 21:55-21:56, ..., 21:59-22:00 — all
    // within open hours. 22:01 covers 22:00-22:01, which is after the
    // Friday close, so NOT expected. Total: 5.
    #[test]
    fn gap_across_friday_close_counts_only_open_portion() {
        let cal = GoldCalendar::new();
        let a = at(2027, 1, 8, 21, 55, 0);
        let b = at(2027, 1, 9, 2, 0, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, b), 5);
    }

    // Gap that straddles Sunday reopen: only the portion covered by an
    // open minute contributes. Sun 21:55 -> Mon 00:00. Candidate closes
    // Sun 21:56..22:00 cover minutes entirely before reopen — not
    // expected. Sun 22:01 covers 22:00-22:01, the first open M1 bar of
    // the week. Through Mon 00:00: 22:01, 22:02, ..., 23:59, 00:00 =
    // 119 + 1 = 120 bars.
    #[test]
    fn gap_across_sunday_open_counts_only_open_portion() {
        let cal = GoldCalendar::new();
        let a = at(2027, 1, 3, 21, 55, 0);
        let b = at(2027, 1, 4, 0, 0, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, b), 120);
    }

    // Gap entirely inside a holiday: zero.
    #[test]
    fn gap_inside_holiday_is_zero() {
        let cal = GoldCalendar::with_holidays([NaiveDate::from_ymd_opt(2027, 1, 4).unwrap()]);
        let a = at(2027, 1, 4, 10, 0, 0);
        let b = at(2027, 1, 4, 14, 0, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, b), 0);
        assert_eq!(cal.expected_bars_between(Timeframe::H1, a, b), 0);
    }

    // Degenerate: b <= a returns 0.
    #[test]
    fn empty_or_inverted_interval_is_zero() {
        let cal = GoldCalendar::new();
        let a = at(2027, 1, 4, 10, 0, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, a), 0);
        let earlier = at(2027, 1, 4, 9, 0, 0);
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, earlier), 0);
    }

    // expected_bars_between is the count of candidate closes where
    // bar_expected is true. Walk 10 minutes from Fri 21:55 and compare
    // the manual count using bar_expected, not is_open, to keep the
    // semantic consistent (bar-interval-covers-open vs instant-is-open).
    #[test]
    fn expected_bars_between_matches_manual_walk() {
        let cal = GoldCalendar::new();
        let a = at(2027, 1, 8, 21, 55, 0);
        let b = a + chrono::Duration::minutes(10);
        let step = chrono::Duration::minutes(1);
        let mut expected = 0;
        let mut t = a + step;
        while t <= b {
            if cal.bar_expected(Timeframe::M1, t) {
                expected += 1;
            }
            t += step;
        }
        assert_eq!(cal.expected_bars_between(Timeframe::M1, a, b), expected);
    }

    // bar_expected boundary behaviour (SPEC §25.4 / the two edge cases
    // that make or break the weekend check).
    #[test]
    fn bar_expected_at_friday_close_is_true() {
        let cal = GoldCalendar::new();
        // Fri 22:00:00 M1 bar covers 21:59-22:00 — the last minute of
        // the trading week.
        assert!(cal.bar_expected(Timeframe::M1, at(2027, 1, 8, 22, 0, 0)));
    }

    #[test]
    fn bar_expected_at_friday_close_plus_one_is_false() {
        let cal = GoldCalendar::new();
        assert!(!cal.bar_expected(Timeframe::M1, at(2027, 1, 8, 22, 1, 0)));
    }

    #[test]
    fn bar_expected_at_sunday_reopen_is_false() {
        let cal = GoldCalendar::new();
        // Sun 22:00:00 M1 bar covers 21:59-22:00 — all closed.
        assert!(!cal.bar_expected(Timeframe::M1, at(2027, 1, 10, 22, 0, 0)));
    }

    #[test]
    fn bar_expected_at_sunday_reopen_plus_one_is_true() {
        let cal = GoldCalendar::new();
        // Sun 22:01:00 M1 bar covers 22:00-22:01 — first open minute.
        assert!(cal.bar_expected(Timeframe::M1, at(2027, 1, 10, 22, 1, 0)));
    }
}
