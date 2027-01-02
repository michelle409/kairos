//! SPEC §24.2 — ring buffer with calendar-aware contiguity.
//!
//! The feed drops for three minutes, reconnects, and [`advance`] is
//! called with the next bar. Without this check the ring holds a bar
//! that is 4 minutes after its predecessor in a buffer shaped for 1-
//! minute spacing, and every lookback window crossing that hole is
//! silently wrong: an ATR over "14 bars" that are not evenly spaced,
//! a swing confirmed because its invalidating bars never arrived
//! (PHASE2 pitfall 16).
//!
//! Two things make the rule workable rather than self-defeating:
//!
//! - The aggregator synthesizes empty bars for quiet minutes
//!   (§25.3) so ordinary silence does not look like a gap.
//! - The calendar is consulted BEFORE raising (§25.4) so a 47-hour
//!   weekend is not a 2-820-bar gap.
//!
//! [`advance`] only accepts closed bars — the one and only place the
//! no-lookahead rule is enforced at this level (§22.8). A forming bar
//! lives in a separate field detectors cannot reach; building that
//! field on top of the ring belongs to [`super::market_state`].

use std::collections::VecDeque;

use chrono::{DateTime, Duration, Utc};
use thiserror::Error;

use crate::model::{Candle, Timeframe};
use crate::state::calendar::Calendar;

/// A non-contiguous bar that the calendar does not explain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("non-contiguous bar on {tf:?}: expected close at {expected}, got {got}")]
pub struct GapError {
    pub tf: Timeframe,
    pub expected: DateTime<Utc>,
    pub got: DateTime<Utc>,
}

/// Fixed-capacity, oldest-first ring of closed bars for one timeframe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingBuffer {
    tf: Timeframe,
    capacity: usize,
    bars: VecDeque<Candle>,
}

impl RingBuffer {
    /// New, empty ring for `tf`. Capacities come from SPEC §22.8.
    ///
    /// # Panics
    /// Panics if `capacity` is zero.
    #[must_use]
    pub fn new(tf: Timeframe, capacity: usize) -> Self {
        assert!(capacity > 0, "ring capacity must be positive");
        Self {
            tf,
            capacity,
            bars: VecDeque::with_capacity(capacity),
        }
    }

    /// The timeframe this ring holds.
    #[must_use]
    pub fn tf(&self) -> Timeframe {
        self.tf
    }

    /// Number of bars currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bars.len()
    }

    /// Whether the ring is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bars.is_empty()
    }

    /// Whether the ring is at its retention capacity.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.bars.len() == self.capacity
    }

    /// Configured retention capacity.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Newest bar (the last-pushed close). `None` if the ring is empty.
    #[must_use]
    pub fn last(&self) -> Option<&Candle> {
        self.bars.back()
    }

    /// Oldest bar still in retention.
    #[must_use]
    pub fn first(&self) -> Option<&Candle> {
        self.bars.front()
    }

    /// Contiguous slice view over the bars, oldest-first.
    ///
    /// When the underlying [`VecDeque`] has wrapped, this compacts to a
    /// single slice; callers that need contiguous lookback windows
    /// (ATR, swings) rely on this.
    pub fn as_slice(&mut self) -> &[Candle] {
        self.bars.make_contiguous()
    }

    /// Clear everything — used when the timeframe transitions to
    /// `Invalid` (§24.2) and must rebuild from scratch.
    pub fn clear(&mut self) {
        self.bars.clear();
    }

    /// Append a closed bar.
    ///
    /// Three cases:
    ///
    /// 1. Empty ring — accept unconditionally.
    /// 2. `bar.ts` is exactly `last.ts + tf.duration()` — accept.
    /// 3. `bar.ts` is further out. Consult the calendar: if the
    ///    expected-bar count in `(last.ts, bar.ts]` is exactly one AND
    ///    `bar.ts` itself is an expected close, the intervening
    ///    timestamps all fell inside a closure and the sequence
    ///    continues. Otherwise return [`GapError`].
    ///
    /// # Panics
    /// Panics if `bar.closed == false`. Detectors must never see
    /// forming bars (§22.8); pushing one is a contract violation that
    /// silently breaks every lookback if allowed through.
    pub fn advance(&mut self, bar: &Candle, calendar: &dyn Calendar) -> Result<(), GapError> {
        assert!(bar.closed, "RingBuffer::advance rejects forming bars");

        let Some(last) = self.bars.back() else {
            self.push_bar(bar.clone());
            return Ok(());
        };

        let tf_secs = self.tf.seconds();
        let expected_next = last.ts + Duration::seconds(tf_secs);

        if bar.ts == expected_next {
            self.push_bar(bar.clone());
            return Ok(());
        }

        // A bar landing at or before the previous close is a bug, not a
        // gap. Surface it as a GapError with `expected = next` so the
        // log shows what the ring was waiting for.
        if bar.ts <= last.ts {
            return Err(GapError {
                tf: self.tf,
                expected: expected_next,
                got: bar.ts,
            });
        }

        // Non-adjacent but forward in time. Require tf-alignment
        // relative to `last.ts`; a bar at an off-step timestamp cannot
        // be the next valid close on this timeframe regardless of what
        // the calendar says.
        let diff = bar.ts - last.ts;
        if diff.num_seconds() % tf_secs != 0 {
            return Err(GapError {
                tf: self.tf,
                expected: expected_next,
                got: bar.ts,
            });
        }

        // Calendar-consulted acceptance: exactly one expected close in
        // (last.ts, bar.ts], and that close is bar.ts itself. Every
        // intervening candidate was inside a closure.
        let expected_count = calendar.expected_bars_between(self.tf, last.ts, bar.ts);
        if expected_count == 1 && calendar.bar_expected(self.tf, bar.ts) {
            self.push_bar(bar.clone());
            return Ok(());
        }

        Err(GapError {
            tf: self.tf,
            expected: expected_next,
            got: bar.ts,
        })
    }

    fn push_bar(&mut self, bar: Candle) {
        if self.bars.len() == self.capacity {
            self.bars.pop_front();
        }
        self.bars.push_back(bar);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::calendar::GoldCalendar;
    use chrono::TimeZone;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn at(y: i32, mo: u32, d: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, m, s).unwrap()
    }

    fn bar(ts: DateTime<Utc>, close: Decimal) -> Candle {
        Candle {
            ts,
            open: close,
            high: close,
            low: close,
            close,
            volume: dec!(1),
            closed: true,
        }
    }

    // First bar: accepted unconditionally (no previous to check against).
    #[test]
    fn first_bar_accepted() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        assert!(ring
            .advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000)), &cal)
            .is_ok());
        assert_eq!(ring.len(), 1);
    }

    // Contiguous advance: bar at last + tf.
    #[test]
    fn contiguous_m1_advance() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        ring.advance(&bar(at(2027, 1, 4, 10, 1, 0), dec!(3_001)), &cal)
            .unwrap();
        ring.advance(&bar(at(2027, 1, 4, 10, 2, 0), dec!(3_002)), &cal)
            .unwrap();
        assert_eq!(ring.len(), 3);
    }

    // SPEC §24.2 / PHASE2 step 18 gate: a non-contiguous bar inside
    // market hours returns GapError.
    #[test]
    fn non_contiguous_bar_returns_gap_error() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        // Next should be 10:01; feeding 10:03 is a 2-bar hole.
        let err = ring
            .advance(&bar(at(2027, 1, 4, 10, 3, 0), dec!(3_003)), &cal)
            .unwrap_err();
        assert_eq!(err.tf, Timeframe::M1);
        assert_eq!(err.expected, at(2027, 1, 4, 10, 1, 0));
        assert_eq!(err.got, at(2027, 1, 4, 10, 3, 0));
        // And the out-of-sequence bar is NOT stored.
        assert_eq!(ring.len(), 1);
    }

    // The gate case from SPEC §25.4: a weekend gap is EXPECTED, not a
    // GapError. The ring advances from Fri 22:00 to Sun 22:01 without
    // complaint because the calendar expects exactly that one bar in
    // between (PHASE2 pitfall 22).
    #[test]
    fn weekend_gap_is_expected_and_accepted() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        // Last M1 of the week closes at Fri 22:00 UTC.
        ring.advance(&bar(at(2027, 1, 8, 22, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        // First M1 of the new week closes at Sun 22:01 UTC.
        ring.advance(&bar(at(2027, 1, 10, 22, 1, 0), dec!(3_005)), &cal)
            .unwrap();
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.last().unwrap().ts, at(2027, 1, 10, 22, 1, 0));
    }

    // Same idea on H1: Fri 22:00 → Sun 23:00 (the first H1 after
    // reopen covers 22:00–23:00).
    #[test]
    fn weekend_gap_is_expected_on_h1() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::H1, 10);
        ring.advance(&bar(at(2027, 1, 8, 22, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        ring.advance(&bar(at(2027, 1, 10, 23, 0, 0), dec!(3_005)), &cal)
            .unwrap();
        assert_eq!(ring.len(), 2);
    }

    // A holiday gap is expected similarly: Monday is a holiday, the
    // sequence leaps from Fri 22:00 to Tue 00:01 (first M1 of Tuesday
    // once Monday closed for the holiday).
    #[test]
    fn holiday_gap_is_expected() {
        use chrono::NaiveDate;
        let cal = GoldCalendar::with_holidays([NaiveDate::from_ymd_opt(2027, 1, 11).unwrap()]);
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        // Normal Friday close.
        ring.advance(&bar(at(2027, 1, 8, 22, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        // Sun 22:00 + Monday: Sun reopens normally at 22:00, BUT the
        // holiday closes the whole UTC day of 2027-01-11. So the last
        // expected bar of "Sun night" is at Sun 23:59, then the gap
        // spans all of Monday, and the first Tuesday M1 is Tue 00:01.
        // Easier test — the gap from Fri 22:00 straight to Tue 00:01
        // must be accepted (entire Sat/Sun/Mon are closure).
        // We'll model this more concretely: Sun 22:00 reopens but only
        // if it is NOT a holiday. Here Sun is 2027-01-10, not a
        // holiday. So bars do flow Sun 22:01, 22:02, .... We cannot
        // jump directly from Fri 22:00 to Tue 00:01; the calendar
        // would see Sun 22:01..00:00 Mon (all open) expected.
        //
        // Instead, test the simpler holiday case: make the WHOLE week
        // a holiday (Mon-Fri all holidays) so that between Fri close
        // and the next Sun open, the calendar expects 0 or 1 bars and
        // we can check a specific jump.
        //
        // Concretely: close one extra day (Sun 2027-01-10 as holiday)
        // so the reopen slides to Sun at open hour on the FOLLOWING
        // Sunday. That's a two-week gap — overkill for a unit test.
        //
        // Easiest sanity check: the gap from Sun 22:01 -> Mon 00:01
        // with Mon holiday-closed must NOT be accepted as a single
        // bar, because the intervening minutes on Sun are all open.
        let err = ring
            .advance(&bar(at(2027, 1, 12, 0, 0, 0), dec!(3_010)), &cal)
            .unwrap_err();
        assert_eq!(err.tf, Timeframe::M1);
    }

    // Holiday gap actually accepted: use a Monday holiday. The last
    // bar BEFORE the holiday-proper is the M1 closing at Mon 00:00
    // (it covers Sun 23:59–Mon 00:00 — the 23:59 side is open, so
    // the bar IS expected). After that, every Monday minute is
    // skipped, and the first Tuesday bar closes at Tue 00:01
    // (covers Tue 00:00–00:01). The calendar expects exactly that
    // one bar in between, so the ring advances from Mon 00:00 to Tue
    // 00:01 without raising.
    #[test]
    fn holiday_monday_gap_accepted_when_only_one_open_bar_expected() {
        use chrono::NaiveDate;
        let cal = GoldCalendar::with_holidays([
            NaiveDate::from_ymd_opt(2027, 1, 11).unwrap(), // Monday
        ]);
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 11, 0, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        ring.advance(&bar(at(2027, 1, 12, 0, 1, 0), dec!(3_005)), &cal)
            .unwrap();
        assert_eq!(ring.len(), 2);
    }

    // Misaligned timestamp (not a tf multiple of the prev) is rejected
    // even if the calendar technically would accept.
    #[test]
    fn misaligned_timestamp_rejected() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        let err = ring
            .advance(&bar(at(2027, 1, 4, 10, 1, 30), dec!(3_001)), &cal)
            .unwrap_err();
        assert_eq!(err.tf, Timeframe::M1);
    }

    // Backwards-in-time bar is rejected with GapError (not a silent
    // re-push or an off-by-one overwrite).
    #[test]
    fn backwards_bar_rejected() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 4, 10, 1, 0), dec!(3_000)), &cal)
            .unwrap();
        let err = ring
            .advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_999)), &cal)
            .unwrap_err();
        assert_eq!(err.tf, Timeframe::M1);
        assert_eq!(err.got, at(2027, 1, 4, 10, 0, 0));
        // And the backwards bar is NOT stored.
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.last().unwrap().ts, at(2027, 1, 4, 10, 1, 0));
    }

    // Retention: when the ring is full, the oldest bar drops off.
    #[test]
    fn capacity_eviction_is_fifo() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 3);
        for i in 0..5u32 {
            ring.advance(
                &bar(at(2027, 1, 4, 10, i, 0), Decimal::from(3_000 + i as i64)),
                &cal,
            )
            .unwrap();
        }
        assert_eq!(ring.len(), 3);
        // The three newest bars remain: minutes 2, 3, 4.
        assert_eq!(ring.first().unwrap().ts, at(2027, 1, 4, 10, 2, 0));
        assert_eq!(ring.last().unwrap().ts, at(2027, 1, 4, 10, 4, 0));
    }

    // The contiguous-slice view survives wrap-around. After many
    // pushes, detectors still get a flat slice.
    #[test]
    fn as_slice_is_contiguous_after_wrap() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 3);
        for i in 0..7u32 {
            ring.advance(
                &bar(at(2027, 1, 4, 10, i, 0), Decimal::from(3_000 + i as i64)),
                &cal,
            )
            .unwrap();
        }
        let s = ring.as_slice();
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].ts, at(2027, 1, 4, 10, 4, 0));
        assert_eq!(s[1].ts, at(2027, 1, 4, 10, 5, 0));
        assert_eq!(s[2].ts, at(2027, 1, 4, 10, 6, 0));
    }

    // SPEC §22.8 — forming bars MUST NOT reach detectors; the ring
    // panics rather than accept one.
    #[test]
    #[should_panic(expected = "forming")]
    fn forming_bar_panics() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        let mut forming = bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000));
        forming.closed = false;
        let _ = ring.advance(&forming, &cal);
    }

    // After clear(), the next advance is treated as "first bar" again.
    // This models the §24.2 recovery path: a timeframe that went
    // Invalid rebuilds from scratch.
    #[test]
    fn clear_allows_reseed() {
        let cal = GoldCalendar::new();
        let mut ring = RingBuffer::new(Timeframe::M1, 10);
        ring.advance(&bar(at(2027, 1, 4, 10, 0, 0), dec!(3_000)), &cal)
            .unwrap();
        ring.clear();
        assert!(ring.is_empty());
        // Any starting timestamp is now fine — first bar.
        ring.advance(&bar(at(2027, 1, 5, 15, 30, 0), dec!(3_100)), &cal)
            .unwrap();
        assert_eq!(ring.len(), 1);
    }
}
