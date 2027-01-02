//! SPEC §11 — sessions and killzones.
//!
//! Killzones are in UTC by construction: gold's liquidity windows are
//! global. The "broker day" boundary, by contrast, is
//! `session_reset_hour` UTC (default 20:00), not midnight — see SPEC §6.1.
//! PDH/PDL read across the broker-day boundary; sessions themselves are
//! independent of it.

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};

/// Session buckets (SPEC §11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Session {
    Asian,
    London,
    NyAm,
    /// London / NY overlap — 12:00–16:00 UTC, highest-weight window.
    Overlap,
    NyPm,
    Dead,
}

impl Session {
    /// Timing points for the scoring table (SPEC §14, §11).
    #[must_use]
    pub const fn score(self) -> u32 {
        match self {
            Self::Overlap => 10,
            Self::London => 9,
            Self::NyAm => 8,
            Self::Asian | Self::NyPm => 2,
            Self::Dead => 0,
        }
    }
}

/// Classify a UTC timestamp into its session bucket.
///
/// The killzones overlap — e.g. London 07:00–10:00 and Overlap 12:00–16:00
/// both cover 13:00 in principle (they don't really, London ends at 10:00).
/// The scoring table in SPEC §11 implies a single-label classification, so
/// check the highest-weight bucket first: Overlap → NyAm → London → NyPm
/// → Asian → Dead.
///
/// Boundaries are inclusive at the start, exclusive at the end: 12:00 UTC
/// is Overlap, 16:00 UTC is NyPm.
#[must_use]
pub fn classify_session(ts: DateTime<Utc>) -> Session {
    let h = ts.hour();
    if (12..16).contains(&h) {
        // Overlap covers 12:00–16:00. NY AM killzone (12:00–15:00) is a
        // subset; the higher-weighted Overlap label wins.
        Session::Overlap
    } else if (16..20).contains(&h) {
        Session::NyPm
    } else if (7..10).contains(&h) {
        Session::London
    } else if h < 7 {
        Session::Asian
    } else {
        Session::Dead
    }
}

/// Start of the broker day containing `ts` (SPEC §6.1).
///
/// A broker day runs from `session_reset_hour` UTC on one calendar day to
/// the same hour the next. This is NOT UTC midnight — using midnight would
/// split the US cash session in half and make PDH/PDL incoherent for half
/// the day.
///
/// `session_reset_hour` of 0 reduces to UTC midnight, which is valid input
/// but probably a configuration mistake.
#[must_use]
pub fn broker_day_start(ts: DateTime<Utc>, session_reset_hour: u32) -> DateTime<Utc> {
    debug_assert!(
        session_reset_hour < 24,
        "session_reset_hour must be 0..24, got {session_reset_hour}"
    );
    let same_day_reset = Utc
        .with_ymd_and_hms(ts.year(), ts.month(), ts.day(), session_reset_hour, 0, 0)
        .single()
        .expect("valid broker-day reset hour");
    if ts.hour() < session_reset_hour {
        same_day_reset - Duration::days(1)
    } else {
        same_day_reset
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, day, h, 0, 0).unwrap()
    }
    fn at_min(day: u32, h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, day, h, m, 0).unwrap()
    }

    // SPEC §11 — killzone table in UTC.
    #[test]
    fn classify_maps_each_hour_to_the_correct_bucket() {
        // Asian: 00–07
        assert_eq!(classify_session(at(2, 0)), Session::Asian);
        assert_eq!(classify_session(at(2, 3)), Session::Asian);
        assert_eq!(classify_session(at(2, 6)), Session::Asian);
        // London: 07–10
        assert_eq!(classify_session(at(2, 7)), Session::London);
        assert_eq!(classify_session(at(2, 9)), Session::London);
        // 10–12: neither London nor NY AM — Dead by SPEC table.
        assert_eq!(classify_session(at(2, 10)), Session::Dead);
        assert_eq!(classify_session(at(2, 11)), Session::Dead);
        // Overlap: 12–16 (NyAm killzone 12–15 is subsumed, wins lowest weight).
        assert_eq!(classify_session(at(2, 12)), Session::Overlap);
        assert_eq!(classify_session(at(2, 14)), Session::Overlap);
        assert_eq!(classify_session(at(2, 15)), Session::Overlap);
        // NyPm: 16–20
        assert_eq!(classify_session(at(2, 16)), Session::NyPm);
        assert_eq!(classify_session(at(2, 19)), Session::NyPm);
        // 20–24: Dead
        assert_eq!(classify_session(at(2, 20)), Session::Dead);
        assert_eq!(classify_session(at(2, 23)), Session::Dead);
    }

    // Boundary handling: inclusive at start, exclusive at end.
    #[test]
    fn boundaries_are_inclusive_start_exclusive_end() {
        // 06:59 Asian, 07:00 London
        assert_eq!(classify_session(at_min(2, 6, 59)), Session::Asian);
        assert_eq!(classify_session(at_min(2, 7, 0)), Session::London);
        // 09:59 London, 10:00 Dead
        assert_eq!(classify_session(at_min(2, 9, 59)), Session::London);
        assert_eq!(classify_session(at_min(2, 10, 0)), Session::Dead);
        // 11:59 Dead, 12:00 Overlap
        assert_eq!(classify_session(at_min(2, 11, 59)), Session::Dead);
        assert_eq!(classify_session(at_min(2, 12, 0)), Session::Overlap);
        // 15:59 Overlap, 16:00 NyPm
        assert_eq!(classify_session(at_min(2, 15, 59)), Session::Overlap);
        assert_eq!(classify_session(at_min(2, 16, 0)), Session::NyPm);
        // 19:59 NyPm, 20:00 Dead
        assert_eq!(classify_session(at_min(2, 19, 59)), Session::NyPm);
        assert_eq!(classify_session(at_min(2, 20, 0)), Session::Dead);
    }

    #[test]
    fn scoring_table_matches_spec() {
        assert_eq!(Session::Overlap.score(), 10);
        assert_eq!(Session::London.score(), 9);
        assert_eq!(Session::NyAm.score(), 8);
        assert_eq!(Session::Asian.score(), 2);
        assert_eq!(Session::NyPm.score(), 2);
        assert_eq!(Session::Dead.score(), 0);
    }

    // Broker day boundary: reset at 20:00 UTC. A bar at 19:59 belongs to
    // the broker day that started yesterday at 20:00; a bar at 20:00
    // belongs to today's.
    #[test]
    fn broker_day_boundary_is_session_reset_hour() {
        // 2027-01-02 19:59 — still yesterday's broker day.
        let before = at_min(2, 19, 59);
        let start = broker_day_start(before, 20);
        assert_eq!(start, at(1, 20));

        // 2027-01-02 20:00 — today's broker day begins.
        let at_reset = at(2, 20);
        let start = broker_day_start(at_reset, 20);
        assert_eq!(start, at(2, 20));

        // 2027-01-02 02:00 — yesterday's broker day.
        let overnight = at(2, 2);
        let start = broker_day_start(overnight, 20);
        assert_eq!(start, at(1, 20));
    }

    // Boundary: if reset hour is 0, broker day == UTC day.
    #[test]
    fn broker_day_with_reset_zero_equals_utc_day() {
        let ts = at_min(2, 15, 30);
        let start = broker_day_start(ts, 0);
        assert_eq!(start, at(2, 0));
        // Midnight itself starts the new day.
        let midnight = at(2, 0);
        assert_eq!(broker_day_start(midnight, 0), midnight);
    }

    // Broker day is independent of UTC midnight — the detector must not
    // reset state at 00:00 UTC by accident.
    #[test]
    fn broker_day_does_not_flip_at_utc_midnight() {
        let before_midnight = at_min(2, 23, 59);
        let after_midnight = at_min(3, 0, 0);
        assert_eq!(
            broker_day_start(before_midnight, 20),
            broker_day_start(after_midnight, 20),
            "23:59 and 00:00 must share the same broker day"
        );
    }
}
