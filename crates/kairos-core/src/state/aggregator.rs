//! SPEC §25.1–25.3 — bar aggregator.
//!
//! One tick stream in; six timeframes out by cascade. `BarAggregator` is
//! the only writer of bars into the higher timeframes (SPEC §25.1 — "one
//! writer, one cascade"): independent pollers per timeframe can produce
//! an H1 trend that contradicts the M5 bars beneath it while each
//! timeframe is individually correct and no test fails (PHASE2 pitfall
//! 23).
//!
//! Two rules the aggregator owns absolutely:
//!
//! - **Closes are driven by the clock** (SPEC §25.2, pitfall 20). A
//!   quiet minute at 03:00 UTC is not a broken feed. [`on_tick`] only
//!   accumulates into the forming bar; [`on_clock`] is the one and only
//!   path that emits a closed bar.
//! - **Empty bars are synthesized** (SPEC §25.3, pitfall 21). A minute
//!   with no ticks still produces an M1 bar with OHLC all equal to the
//!   previous close and volume 0. Without this, [`super::ring::advance`]'s
//!   contiguity check would invalidate the timeframe every quiet minute
//!   overnight.
//!
//! The cascade is fixed-ratio: 5 M1 → 1 M5, 3 M5 → 1 M15, 4 M15 → 1 H1,
//! 4 H1 → 1 H4, 6 H4 → 1 D1. Because M5 *is* the five M1 bars in memory,
//! cross-timeframe disagreement is unrepresentable by construction
//! (SPEC §25.1). For the cascade to align to the clock, the aggregator
//! must be started at an H4-aligned time whose hour equals the
//! `session_reset_hour` (§25.1 — D1 closes at the broker day boundary,
//! default 20 UTC, not midnight).
//!
//! [`on_tick`]: BarAggregator::on_tick
//! [`on_clock`]: BarAggregator::on_clock

use chrono::{DateTime, Duration, Timelike, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::model::{Candle, Timeframe};

/// A single tick. `bid`/`ask` make the mid used for OHLC
/// (`(bid + ask) / 2`). Future work may prefer the side that
/// corresponds to the intended execution side, but the research
/// signals price on mid and the simulated executor fills on mid, so
/// mid is consistent through Phase 2.
#[derive(Debug, Clone)]
pub struct Tick {
    pub ts: DateTime<Utc>,
    pub bid: Decimal,
    pub ask: Decimal,
}

impl Tick {
    #[must_use]
    pub fn mid(&self) -> Decimal {
        (self.bid + self.ask) / dec!(2)
    }
}

/// D1 session boundary (SPEC §25.1). Defaults to 20 UTC — the broker
/// day boundary from `sessions.session_reset_hour` in config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReset {
    pub hour_utc: u32,
}

impl Default for SessionReset {
    fn default() -> Self {
        Self { hour_utc: 20 }
    }
}

#[derive(Debug, Clone)]
struct FormingM1 {
    open: Decimal,
    high: Decimal,
    low: Decimal,
    close: Decimal,
    volume: u32,
}

/// The aggregator. Holds the forming M1 bar plus cascade buffers for
/// each higher timeframe.
#[derive(Debug, Clone)]
pub struct BarAggregator {
    session_reset: SessionReset,
    /// Close time of the M1 bar currently being filled.
    m1_end: DateTime<Utc>,
    m1_forming: Option<FormingM1>,
    /// Last known M1 close — the synthesizer's OHLC when a minute has
    /// no ticks.
    last_m1_close: Decimal,
    to_m5: Vec<Candle>,
    to_m15: Vec<Candle>,
    to_h1: Vec<Candle>,
    to_h4: Vec<Candle>,
    to_d1: Vec<Candle>,
}

impl BarAggregator {
    /// New aggregator whose first M1 bar closes at `start + 1 minute`.
    ///
    /// `start` must be a minute boundary, and its hour must equal
    /// `session_reset.hour_utc` (which must divide 4). This aligns the
    /// whole cascade to the clock: M5 bars close at minute-0/5/…/55,
    /// H4 bars at hours 00/04/…/20, and the first D1 closes 24 h after
    /// `start` at the session boundary. The caller backfills to an
    /// aligned start from persisted M1 history on boot (§25.5 startup).
    ///
    /// # Panics
    /// Panics if `start` is not aligned to the session boundary.
    #[must_use]
    pub fn new(start: DateTime<Utc>, seed_price: Decimal, session_reset: SessionReset) -> Self {
        assert_eq!(
            start.second(),
            0,
            "aggregator start must be a minute boundary"
        );
        assert_eq!(
            start.nanosecond(),
            0,
            "aggregator start must be a minute boundary"
        );
        assert_eq!(
            start.minute(),
            0,
            "aggregator start must be an hour boundary"
        );
        assert_eq!(
            session_reset.hour_utc % 4,
            0,
            "session_reset_hour must divide 4 for H4/D1 alignment"
        );
        assert_eq!(
            start.hour(),
            session_reset.hour_utc,
            "aggregator start hour must equal session_reset_hour"
        );
        Self {
            session_reset,
            m1_end: start + Duration::minutes(1),
            m1_forming: None,
            last_m1_close: seed_price,
            to_m5: Vec::with_capacity(5),
            to_m15: Vec::with_capacity(3),
            to_h1: Vec::with_capacity(4),
            to_h4: Vec::with_capacity(4),
            to_d1: Vec::with_capacity(6),
        }
    }

    /// The close time of the currently forming M1 bar.
    #[must_use]
    pub fn m1_end(&self) -> DateTime<Utc> {
        self.m1_end
    }

    /// The configured session-reset hour (§25.1). Used by callers that
    /// need to match an emitted D1's alignment against the broker day
    /// boundary before journalling.
    #[must_use]
    pub fn session_reset(&self) -> SessionReset {
        self.session_reset
    }

    /// A tick arrived. First advances the clock to `tick.ts`, closing
    /// any bars whose windows already ended (synthesizing empty M1s
    /// where needed) and returning them in order; then applies the
    /// tick to the forming M1.
    ///
    /// Clock-driven closes remain the invariant (SPEC §25.2, pitfall
    /// 20) — the bar closes because time advanced past its window end,
    /// not because the tick itself was a close trigger. The tick only
    /// carries the time signal. A separate wall-clock caller still
    /// needs to poke [`on_clock`] during quiet markets (at 03:00 UTC
    /// the minute may elapse without a tick), or the cascade stalls.
    ///
    /// A tick whose timestamp falls before the current M1 window after
    /// advancing — a late or misordered tick — is dropped.
    ///
    /// [`on_clock`]: BarAggregator::on_clock
    pub fn on_tick(&mut self, tick: &Tick) -> Vec<(Timeframe, Candle)> {
        let mut out = Vec::new();
        while self.m1_end <= tick.ts {
            self.close_one_m1(&mut out);
        }
        let m1_start = self.m1_end - Duration::minutes(1);
        if tick.ts < m1_start {
            return out;
        }
        let px = tick.mid();
        match &mut self.m1_forming {
            None => {
                self.m1_forming = Some(FormingM1 {
                    open: px,
                    high: px,
                    low: px,
                    close: px,
                    volume: 1,
                });
            }
            Some(f) => {
                if px > f.high {
                    f.high = px;
                }
                if px < f.low {
                    f.low = px;
                }
                f.close = px;
                f.volume += 1;
            }
        }
        out
    }

    /// The clock advanced to `now`. Closes every bar whose close time
    /// is `<= now`, synthesizing empty M1 bars where the minute had no
    /// ticks, and cascading up through M5/M15/H1/H4/D1 as each
    /// accumulator fills. Returns the emitted bars in order.
    pub fn on_clock(&mut self, now: DateTime<Utc>) -> Vec<(Timeframe, Candle)> {
        let mut out = Vec::new();
        while self.m1_end <= now {
            self.close_one_m1(&mut out);
        }
        out
    }

    fn close_one_m1(&mut self, out: &mut Vec<(Timeframe, Candle)>) {
        let close_ts = self.m1_end;
        let candle = match self.m1_forming.take() {
            Some(f) => Candle {
                ts: close_ts,
                open: f.open,
                high: f.high,
                low: f.low,
                close: f.close,
                volume: Decimal::from(f.volume),
                closed: true,
            },
            // Empty bar: SPEC §25.3 — OHLC all equal to previous close,
            // volume 0. Skipping this fires the contiguity check every
            // quiet minute (PHASE2 pitfall 21).
            None => Candle {
                ts: close_ts,
                open: self.last_m1_close,
                high: self.last_m1_close,
                low: self.last_m1_close,
                close: self.last_m1_close,
                volume: dec!(0),
                closed: true,
            },
        };
        self.last_m1_close = candle.close;
        self.m1_end = close_ts + Duration::minutes(1);

        self.to_m5.push(candle.clone());
        out.push((Timeframe::M1, candle));

        if self.to_m5.len() == 5 {
            let m5 = compose(&self.to_m5, close_ts);
            self.to_m5.clear();
            self.to_m15.push(m5.clone());
            out.push((Timeframe::M5, m5));

            if self.to_m15.len() == 3 {
                let m15 = compose(&self.to_m15, close_ts);
                self.to_m15.clear();
                self.to_h1.push(m15.clone());
                out.push((Timeframe::M15, m15));

                if self.to_h1.len() == 4 {
                    let h1 = compose(&self.to_h1, close_ts);
                    self.to_h1.clear();
                    self.to_h4.push(h1.clone());
                    out.push((Timeframe::H1, h1));

                    if self.to_h4.len() == 4 {
                        let h4 = compose(&self.to_h4, close_ts);
                        self.to_h4.clear();
                        self.to_d1.push(h4.clone());
                        out.push((Timeframe::H4, h4));

                        if self.to_d1.len() == 6 {
                            let d1 = compose(&self.to_d1, close_ts);
                            self.to_d1.clear();
                            out.push((Timeframe::D1, d1));
                        }
                    }
                }
            }
        }
    }
}

fn compose(children: &[Candle], close_ts: DateTime<Utc>) -> Candle {
    debug_assert!(!children.is_empty(), "compose called on empty slice");
    let open = children[0].open;
    let close = children
        .last()
        .expect("children non-empty by debug_assert")
        .close;
    let high = children
        .iter()
        .map(|c| c.high)
        .max()
        .expect("children non-empty");
    let low = children
        .iter()
        .map(|c| c.low)
        .min()
        .expect("children non-empty");
    let volume = children.iter().map(|c| c.volume).sum();
    Candle {
        ts: close_ts,
        open,
        high,
        low,
        close,
        volume,
        closed: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, mo: u32, d: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, m, s).unwrap()
    }

    fn agg_at_20() -> BarAggregator {
        BarAggregator::new(
            at(2027, 1, 4, 20, 0, 0),
            dec!(3_000),
            SessionReset::default(),
        )
    }

    // Closes are driven by the clock, not the tick (SPEC §25.2, pitfall
    // 20). A tick alone must not produce a closed bar; only the clock
    // advance does.
    #[test]
    fn tick_alone_does_not_close_a_bar() {
        let mut a = agg_at_20();
        a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 0, 30),
            bid: dec!(3_000),
            ask: dec!(3_001),
        });
        // No clock advance yet — nothing emitted.
        let emitted = a.on_clock(at(2027, 1, 4, 20, 0, 59));
        assert!(emitted.is_empty(), "no bar closes before minute end");
    }

    // The clock advance closes the M1 even when ticks did arrive. And
    // the forming bar is consumed exactly once.
    #[test]
    fn clock_closes_m1_after_minute_boundary() {
        let mut a = agg_at_20();
        let mut all = a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 0, 30),
            bid: dec!(3_000),
            ask: dec!(3_002),
        });
        all.extend(a.on_clock(at(2027, 1, 4, 20, 1, 0)));
        let m1s: Vec<_> = all.iter().filter(|(tf, _)| *tf == Timeframe::M1).collect();
        assert_eq!(m1s.len(), 1);
        let (_, c) = m1s[0];
        assert_eq!(c.ts, at(2027, 1, 4, 20, 1, 0));
        assert_eq!(c.open, dec!(3_001)); // mid
        assert_eq!(c.close, dec!(3_001));
        assert_eq!(c.volume, dec!(1));
    }

    // SPEC §25.3 — empty bars are SYNTHESIZED, not skipped (pitfall 21).
    // A minute with no ticks produces a bar with OHLC all equal to the
    // previous close and volume 0.
    #[test]
    fn empty_minute_is_synthesized_from_previous_close() {
        let mut a = agg_at_20();
        let mut all = Vec::new();
        // Minute 0: one tick at 3_002.
        all.extend(a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 0, 30),
            bid: dec!(3_001),
            ask: dec!(3_003),
        }));
        // Minute 1: no ticks.
        // Minute 2: another tick at 3_004. on_tick auto-advances,
        // synthesizing the empty minute-1 bar and closing minute 0.
        all.extend(a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 2, 10),
            bid: dec!(3_003),
            ask: dec!(3_005),
        }));
        all.extend(a.on_clock(at(2027, 1, 4, 20, 3, 0)));
        let m1s: Vec<_> = all
            .iter()
            .filter(|(tf, _)| *tf == Timeframe::M1)
            .map(|(_, c)| c)
            .collect();
        assert_eq!(m1s.len(), 3);
        // Bar 0: close 3_002 from the tick.
        assert_eq!(m1s[0].close, dec!(3_002));
        assert_eq!(m1s[0].volume, dec!(1));
        // Bar 1: synthesized, OHLC all 3_002, volume 0.
        assert_eq!(m1s[1].ts, at(2027, 1, 4, 20, 2, 0));
        assert_eq!(m1s[1].open, dec!(3_002));
        assert_eq!(m1s[1].high, dec!(3_002));
        assert_eq!(m1s[1].low, dec!(3_002));
        assert_eq!(m1s[1].close, dec!(3_002));
        assert_eq!(m1s[1].volume, dec!(0));
        // Bar 2: close 3_004 from the tick, open 3_004.
        assert_eq!(m1s[2].close, dec!(3_004));
        assert_eq!(m1s[2].volume, dec!(1));
    }

    // SPEC §25.1 — cascade: 5 M1 → M5. Composition: O=first.open,
    // C=last.close, H=max(highs), L=min(lows), volume=sum.
    #[test]
    fn cascade_composes_m5_from_five_m1_bars() {
        let mut a = agg_at_20();
        let prices = [
            (dec!(3_000), dec!(3_002)), // minute 0: mid 3_001
            (dec!(3_005), dec!(3_007)), // minute 1: mid 3_006
            (dec!(2_998), dec!(3_000)), // minute 2: mid 2_999 (low of window)
            (dec!(3_010), dec!(3_012)), // minute 3: mid 3_011 (high of window)
            (dec!(3_006), dec!(3_008)), // minute 4: mid 3_007 (close of M5)
        ];
        let mut all = Vec::new();
        for (i, (bid, ask)) in prices.iter().enumerate() {
            all.extend(a.on_tick(&Tick {
                ts: at(2027, 1, 4, 20, i as u32, 30),
                bid: *bid,
                ask: *ask,
            }));
        }
        all.extend(a.on_clock(at(2027, 1, 4, 20, 5, 0)));
        let m1s: Vec<_> = all
            .iter()
            .filter(|(tf, _)| *tf == Timeframe::M1)
            .map(|(_, c)| c.clone())
            .collect();
        let m5s: Vec<_> = all
            .iter()
            .filter(|(tf, _)| *tf == Timeframe::M5)
            .map(|(_, c)| c.clone())
            .collect();
        assert_eq!(m1s.len(), 5);
        assert_eq!(m5s.len(), 1);
        let m5 = &m5s[0];
        assert_eq!(m5.ts, at(2027, 1, 4, 20, 5, 0));
        assert_eq!(m5.open, dec!(3_001));
        assert_eq!(m5.close, dec!(3_007));
        assert_eq!(m5.high, dec!(3_011));
        assert_eq!(m5.low, dec!(2_999));
        assert_eq!(m5.volume, dec!(5)); // one tick per minute
    }

    // Cascade alignment: M15 emits every 3 M5 (15 minutes of M1).
    #[test]
    fn cascade_composes_m15_from_three_m5_bars() {
        let mut a = agg_at_20();
        let mut all = Vec::new();
        for i in 0..15u32 {
            all.extend(a.on_tick(&Tick {
                ts: at(2027, 1, 4, 20, i, 30),
                bid: dec!(3_000),
                ask: dec!(3_002),
            }));
        }
        all.extend(a.on_clock(at(2027, 1, 4, 20, 15, 0)));
        let counts = |tf: Timeframe| all.iter().filter(|(t, _)| *t == tf).count();
        assert_eq!(counts(Timeframe::M1), 15);
        assert_eq!(counts(Timeframe::M5), 3);
        assert_eq!(counts(Timeframe::M15), 1);
    }

    // Four-hour cascade: 240 M1 → 48 M5 → 16 M15 → 4 H1 → 1 H4.
    #[test]
    fn cascade_emits_h4_after_four_hours() {
        let mut a = agg_at_20();
        let mut all = Vec::new();
        for min in 0..240u32 {
            let base = at(2027, 1, 4, 20, 0, 0) + Duration::minutes(min as i64);
            all.extend(a.on_tick(&Tick {
                ts: base + Duration::seconds(30),
                bid: dec!(3_000),
                ask: dec!(3_002),
            }));
        }
        all.extend(a.on_clock(at(2027, 1, 4, 20, 0, 0) + Duration::hours(4)));
        let counts = |tf: Timeframe| all.iter().filter(|(t, _)| *t == tf).count();
        assert_eq!(counts(Timeframe::M1), 240);
        assert_eq!(counts(Timeframe::M5), 48);
        assert_eq!(counts(Timeframe::M15), 16);
        assert_eq!(counts(Timeframe::H1), 4);
        assert_eq!(counts(Timeframe::H4), 1);
        // Not enough H4s yet for D1.
        assert_eq!(counts(Timeframe::D1), 0);
    }

    // Full-day cascade: 24h of ticks → 1 D1 aligned to session boundary.
    #[test]
    fn cascade_emits_d1_at_session_reset_boundary() {
        let mut a = agg_at_20();
        let mut all = Vec::new();
        for min in 0..(24 * 60) as u32 {
            let base = at(2027, 1, 4, 20, 0, 0) + Duration::minutes(min as i64);
            all.extend(a.on_tick(&Tick {
                ts: base + Duration::seconds(30),
                bid: dec!(3_000),
                ask: dec!(3_002),
            }));
        }
        all.extend(a.on_clock(at(2027, 1, 4, 20, 0, 0) + Duration::hours(24)));
        let counts = |tf: Timeframe| all.iter().filter(|(t, _)| *t == tf).count();
        assert_eq!(counts(Timeframe::M1), 24 * 60);
        assert_eq!(counts(Timeframe::M5), 24 * 12);
        assert_eq!(counts(Timeframe::M15), 24 * 4);
        assert_eq!(counts(Timeframe::H1), 24);
        assert_eq!(counts(Timeframe::H4), 6);
        assert_eq!(counts(Timeframe::D1), 1);
        let d1 = all
            .iter()
            .find(|(t, _)| *t == Timeframe::D1)
            .map(|(_, c)| c.clone())
            .unwrap();
        assert_eq!(d1.ts, at(2027, 1, 5, 20, 0, 0));
    }

    // One tick stream → every TF consistent (SPEC §25.1 / pitfall 23).
    // The five M1 bars underneath an M5 must compose to exactly that M5.
    #[test]
    fn m5_is_exactly_the_five_m1_bars_beneath_it() {
        let mut a = agg_at_20();
        let prices = [
            dec!(3_000),
            dec!(3_010),
            dec!(2_990),
            dec!(3_020),
            dec!(3_005),
        ];
        let mut all = Vec::new();
        for (i, p) in prices.iter().enumerate() {
            all.extend(a.on_tick(&Tick {
                ts: at(2027, 1, 4, 20, i as u32, 15),
                bid: *p - dec!(1),
                ask: *p + dec!(1),
            }));
            all.extend(a.on_tick(&Tick {
                ts: at(2027, 1, 4, 20, i as u32, 45),
                bid: *p,
                ask: *p + dec!(2),
            }));
        }
        all.extend(a.on_clock(at(2027, 1, 4, 20, 5, 0)));
        let m1s: Vec<Candle> = all
            .iter()
            .filter(|(t, _)| *t == Timeframe::M1)
            .map(|(_, c)| c.clone())
            .collect();
        let m5 = all
            .iter()
            .find(|(t, _)| *t == Timeframe::M5)
            .map(|(_, c)| c.clone())
            .unwrap();
        assert_eq!(m5.open, m1s[0].open);
        assert_eq!(m5.close, m1s[4].close);
        assert_eq!(m5.high, m1s.iter().map(|c| c.high).max().unwrap());
        assert_eq!(m5.low, m1s.iter().map(|c| c.low).min().unwrap());
        assert_eq!(m5.volume, m1s.iter().map(|c| c.volume).sum::<Decimal>());
    }

    // Ticks that arrive out-of-order and land before the current M1
    // window are dropped — closes do not move backwards.
    #[test]
    fn late_ticks_dropped_by_window_check() {
        let mut a = agg_at_20();
        a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 0, 30),
            bid: dec!(3_000),
            ask: dec!(3_002),
        });
        let _ = a.on_clock(at(2027, 1, 4, 20, 1, 0));
        // Current M1 window is [20:01, 20:02). A late tick dated
        // 20:00:45 is before m1_start and must be discarded.
        let emitted = a.on_tick(&Tick {
            ts: at(2027, 1, 4, 20, 0, 45),
            bid: dec!(9_999),
            ask: dec!(10_001),
        });
        assert!(emitted.is_empty(), "late tick must not close anything");
        let closed = a.on_clock(at(2027, 1, 4, 20, 2, 0));
        let m1 = closed
            .iter()
            .find(|(t, _)| *t == Timeframe::M1)
            .map(|(_, c)| c.clone())
            .unwrap();
        // Second minute synthesized at previous close, not the garbage
        // price from the dropped tick.
        assert_eq!(m1.close, dec!(3_001));
        assert_eq!(m1.volume, dec!(0));
    }

    // Misaligned start panics — the alignment invariant is enforced by
    // construction so cascades can't silently drift.
    #[test]
    #[should_panic(expected = "minute boundary")]
    fn misaligned_start_seconds_panics() {
        let _ = BarAggregator::new(
            at(2027, 1, 4, 20, 0, 5),
            dec!(3_000),
            SessionReset::default(),
        );
    }

    #[test]
    #[should_panic(expected = "hour boundary")]
    fn misaligned_start_minute_panics() {
        let _ = BarAggregator::new(
            at(2027, 1, 4, 20, 5, 0),
            dec!(3_000),
            SessionReset::default(),
        );
    }

    #[test]
    #[should_panic(expected = "session_reset_hour")]
    fn misaligned_start_hour_panics() {
        let _ = BarAggregator::new(
            at(2027, 1, 4, 16, 0, 0),
            dec!(3_000),
            SessionReset::default(),
        );
    }

    #[test]
    #[should_panic(expected = "divide 4")]
    fn session_reset_hour_must_divide_four() {
        let _ = BarAggregator::new(
            at(2027, 1, 4, 5, 0, 0),
            dec!(3_000),
            SessionReset { hour_utc: 5 },
        );
    }
}
