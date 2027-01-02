//! SPEC §22.2 and §22.8 — precomputed market state.
//!
//! Do not compute market structure when a signal arrives: maintain it
//! incrementally on every bar close, when nothing is waiting. State is
//! **per timeframe**, with derived fields on top. Trend reads H1,
//! structure reads M5, PDH/PDL reads D1, the spread filter reads M1 —
//! a single flat struct cannot hold them.
//!
//! The two gates PHASE2 §19 singles out:
//!
//! - [`incremental_matches_batch`] — an incremental state that drifts
//!   from a batch rebuild invalidates every backtest, silently
//!   (PHASE2 pitfall 13).
//! - [`higher_tf_never_reads_a_forming_bar`] — a forming H1 bar
//!   reaching a detector is lookahead at the cross-timeframe seam,
//!   which the §1 no-repaint test does NOT catch (PHASE2 pitfall 17).
//!
//! A forming bar lives on [`TimeframeState::forming`]; detectors read
//! through [`TimeframeState::bars`], and the [`super::ring::RingBuffer`]
//! behind it only holds closed bars (it panics on a non-closed input),
//! so the forming bar is unreachable by construction, not by
//! convention.
//!
//! The FVG call site uses [`detect_fvg_per_atr`] (PHASE2 pitfall 24):
//! the size floor must be measured against the ATR at *each* middle
//! candle, not one ATR for the whole slice. The scalar variant is
//! wrong for every gap but one.
//!
//! [`detect_fvg_per_atr`]: crate::detectors::detect_fvg_per_atr
//! [`incremental_matches_batch`]: tests::incremental_matches_batch
//! [`higher_tf_never_reads_a_forming_bar`]: tests::higher_tf_never_reads_a_forming_bar

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::detectors::fvg::{detect_fvg_per_atr, Fvg};
use crate::detectors::indicators::atr as atr_series;
use crate::detectors::liquidity::{
    asian_range, detect_equal_levels, detect_sweeps, previous_day_levels, EqualLevel,
    LiquidityLevel, Sweep,
};
use crate::detectors::orderblock::{detect_order_blocks, OrderBlock};
use crate::detectors::regime::{classify_regime, Regime};
use crate::detectors::structure::{detect_structure, trend_state, StructureEvent, Trend};
use crate::detectors::swing::{detect_swings, Swing};
use crate::model::{Candle, Timeframe};
use crate::state::calendar::Calendar;
use crate::state::ring::{GapError, RingBuffer};

/// Default session reset hour (SPEC §25.1 and `config/default.toml`).
const DEFAULT_SESSION_RESET_HOUR: u32 = 20;

/// Max gap in bars for clustering same-kind swings into equal levels
/// (SPEC §5). 50 bars of M5 ≈ 4 hours — enough to cover a killzone
/// without straying across multiple sessions.
const EQUAL_LEVEL_MAX_GAP_BARS: usize = 50;

/// Per-TF readiness. `Warming` until the bar count crosses the
/// timeframe's minimum (§22.8 warmup gate). `Invalid` after a gap that
/// cannot be backfilled (§24.2); the timeframe rebuilds from scratch
/// in that state, and the warmup gate re-applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TfStatus {
    Warming,
    Ready,
    Invalid,
}

/// Account-wide warmup (§22.8 — all TFs Ready, or the signal rejects).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmupStatus {
    Warming,
    Ready,
}

/// Retention and warmup minimums from SPEC §22.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TfDefaults {
    capacity: usize,
    warmup_min: usize,
}

const fn defaults_for(tf: Timeframe) -> TfDefaults {
    match tf {
        Timeframe::M1 => TfDefaults {
            capacity: 720,
            warmup_min: 100,
        },
        Timeframe::M5 => TfDefaults {
            capacity: 2_880,
            warmup_min: 200,
        },
        Timeframe::M15 => TfDefaults {
            capacity: 960,
            warmup_min: 200,
        },
        Timeframe::H1 => TfDefaults {
            capacity: 720,
            warmup_min: 200,
        },
        Timeframe::H4 => TfDefaults {
            capacity: 360,
            warmup_min: 100,
        },
        Timeframe::D1 => TfDefaults {
            capacity: 120,
            warmup_min: 10,
        },
    }
}

/// Per-timeframe state. Bars, detector outputs, and status.
///
/// All detector outputs are cached — recomputed on `advance`. Scorers
/// read them via [`MarketState`], which holds an `Arc<Self>` snapshot
/// (§22.2), so concurrent signals share one allocation and cannot race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeframeState {
    pub tf: Timeframe,
    pub bars: RingBuffer,
    /// Forming bar, held separately from [`Self::bars`]. Detectors read
    /// [`Self::bars`] which only contains closed bars; this field is a
    /// slot for the aggregator's in-progress bar so it is observable
    /// (e.g., for the staleness gate) without being detector input.
    pub forming: Option<Candle>,
    pub atr: Vec<Option<Decimal>>,
    pub swings: Vec<Swing>,
    pub structure: Vec<(usize, StructureEvent)>,
    pub fvgs: Vec<Fvg>,
    pub order_blocks: Vec<OrderBlock>,
    pub status: TfStatus,
    pub warmup_min: usize,
    pub swing_lookback: usize,
    pub atr_period: usize,
}

impl TimeframeState {
    fn new_default(tf: Timeframe) -> Self {
        let d = defaults_for(tf);
        Self {
            tf,
            bars: RingBuffer::new(tf, d.capacity),
            forming: None,
            atr: Vec::new(),
            swings: Vec::new(),
            structure: Vec::new(),
            fvgs: Vec::new(),
            order_blocks: Vec::new(),
            status: TfStatus::Warming,
            warmup_min: d.warmup_min,
            swing_lookback: 3,
            atr_period: 14,
        }
    }

    /// Rebuild all detector outputs from the current bars. Incremental
    /// and batch paths both go through this: on every advance we
    /// recompute from scratch (§22.2 — O(detectors), not O(bars ×
    /// detectors) per signal because signals arrive much less often
    /// than bar closes). Equality between incremental and batch is by
    /// construction: same bars in, same rebuild, same output.
    fn recompute(&mut self) {
        let bars = self.bars.as_slice().to_vec();
        self.atr = atr_series(&bars, self.atr_period);
        self.swings = detect_swings(&bars, self.swing_lookback);
        self.structure = detect_structure(&bars, &self.swings);
        // PHASE2 pitfall 24 — per-index ATR, not scalar.
        self.fvgs = detect_fvg_per_atr(&bars, &self.atr);
        self.order_blocks = detect_order_blocks(&bars, &self.swings, &self.fvgs);
        self.status = if bars.len() >= self.warmup_min {
            TfStatus::Ready
        } else {
            TfStatus::Warming
        };
    }
}

/// Derived liquidity view assembled from D1 and intraday (SPEC §6 and
/// §22.2 `liquidity: LiquidityMap`). Scoring reads each field; leaving
/// any unpopulated makes its scoring component silently zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiquidityMap {
    /// Previous-day high/low from D1 (SPEC §6.1). Updated on every D1
    /// advance.
    pub pdh_pdl: Vec<LiquidityLevel>,
    /// Today's Asian-session high/low from intraday (SPEC §6.1, §11 —
    /// UTC 00:00–07:00). Recomputed on every M5 advance because the
    /// window accumulates throughout the Asian session; once the NY
    /// session starts the range is frozen.
    pub asian: Vec<LiquidityLevel>,
    /// Equal-highs / equal-lows clusters from M5 swings, with an
    /// ATR-scaled tolerance (SPEC §5, PHASE2 pitfall 3 — tolerance is
    /// ATR-scaled, never a fraction of dataset range).
    pub equal_levels: Vec<EqualLevel>,
    /// Sweeps of any known liquidity level detected against M5 bars
    /// (SPEC §6.2, §6.3 — wick measured from body so dojis do not
    /// misclassify).
    pub sweeps: Vec<Sweep>,
}

/// Full market snapshot — the object scorers receive as
/// `Arc<MarketState>` (§22.2). Mutated only by the aggregator's single
/// writer (§25.1); every reader is lock-free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketState {
    pub as_of: Option<DateTime<Utc>>,
    pub m1: TimeframeState,
    pub m5: TimeframeState,
    pub m15: TimeframeState,
    pub h1: TimeframeState,
    pub h4: TimeframeState,
    pub d1: TimeframeState,
    /// Trend derived from H1 swings (SPEC §2).
    pub trend: Trend,
    /// Regime derived from M5 bars (SPEC §12).
    pub regime: Regime,
    /// Liquidity derived from D1 + intraday (SPEC §6).
    pub liquidity: LiquidityMap,
    /// Account-level warmup: every TF must be Ready.
    pub warmup: WarmupStatus,
    /// Broker day boundary, UTC hour (SPEC §25.1). Shared with the
    /// aggregator so D1/liquidity align the same way.
    pub session_reset_hour: u32,
}

impl MarketState {
    /// Empty state with the SPEC-default session reset hour. Every TF
    /// is `Warming`; `as_of` is `None` until the first bar advances;
    /// derived fields take their safe defaults (`Trend::Neutral`,
    /// `Regime::Ranging`, empty liquidity).
    #[must_use]
    pub fn new() -> Self {
        Self::with_session_reset(DEFAULT_SESSION_RESET_HOUR)
    }

    /// Empty state with a specified broker day boundary. Use this when
    /// the deployment's `session_reset_hour` diverges from the SPEC
    /// default of 20 UTC.
    #[must_use]
    pub fn with_session_reset(session_reset_hour: u32) -> Self {
        Self {
            as_of: None,
            m1: TimeframeState::new_default(Timeframe::M1),
            m5: TimeframeState::new_default(Timeframe::M5),
            m15: TimeframeState::new_default(Timeframe::M15),
            h1: TimeframeState::new_default(Timeframe::H1),
            h4: TimeframeState::new_default(Timeframe::H4),
            d1: TimeframeState::new_default(Timeframe::D1),
            trend: Trend::Neutral,
            regime: Regime::Ranging,
            liquidity: LiquidityMap::default(),
            warmup: WarmupStatus::Warming,
            session_reset_hour,
        }
    }

    /// Immutable view of one timeframe.
    #[must_use]
    pub fn tf(&self, tf: Timeframe) -> &TimeframeState {
        match tf {
            Timeframe::M1 => &self.m1,
            Timeframe::M5 => &self.m5,
            Timeframe::M15 => &self.m15,
            Timeframe::H1 => &self.h1,
            Timeframe::H4 => &self.h4,
            Timeframe::D1 => &self.d1,
        }
    }

    fn tf_mut(&mut self, tf: Timeframe) -> &mut TimeframeState {
        match tf {
            Timeframe::M1 => &mut self.m1,
            Timeframe::M5 => &mut self.m5,
            Timeframe::M15 => &mut self.m15,
            Timeframe::H1 => &mut self.h1,
            Timeframe::H4 => &mut self.h4,
            Timeframe::D1 => &mut self.d1,
        }
    }

    /// Advance one closed bar on `tf`. Pushes to the ring, recomputes
    /// that TF's detectors, updates derived fields, and moves `as_of`
    /// to the bar's close time. Returns [`GapError`] if the bar is
    /// non-contiguous and the calendar does not explain the gap.
    pub fn advance(
        &mut self,
        tf: Timeframe,
        bar: &Candle,
        calendar: &dyn Calendar,
    ) -> Result<(), GapError> {
        self.tf_mut(tf).bars.advance(bar, calendar)?;
        self.tf_mut(tf).recompute();
        // A close of any TF means the forming bar of that TF is no
        // longer forming — it just closed and is now in the ring.
        self.tf_mut(tf).forming = None;

        // Derived fields depend on specific timeframes.
        if tf == Timeframe::H1 {
            self.trend = trend_state(&self.h1.swings);
        }
        if tf == Timeframe::M5 {
            let m5_bars = self.m5.bars.as_slice().to_vec();
            self.regime = classify_regime(&m5_bars, m5_bars.len().max(1));
        }

        // Liquidity (SPEC §6) — D1 feeds PDH/PDL, M5 feeds the rest.
        if tf == Timeframe::D1 {
            let d1_bars = self.d1.bars.as_slice().to_vec();
            self.liquidity.pdh_pdl = previous_day_levels(&d1_bars, self.session_reset_hour);
        }
        if tf == Timeframe::M5 {
            let m5_bars = self.m5.bars.as_slice().to_vec();
            let atr = last_some_atr(&self.m5.atr);
            self.liquidity.asian = asian_range(&m5_bars);
            self.liquidity.equal_levels =
                detect_equal_levels(&self.m5.swings, atr, EQUAL_LEVEL_MAX_GAP_BARS);
            // Sweeps are measured against known levels. PDH/PDL sit in
            // their own index; the Asian range moves during the day.
            // Equal levels are clusters of swings so they're separate.
            let mut levels: Vec<LiquidityLevel> =
                Vec::with_capacity(self.liquidity.pdh_pdl.len() + self.liquidity.asian.len());
            levels.extend(self.liquidity.pdh_pdl.iter().cloned());
            levels.extend(self.liquidity.asian.iter().cloned());
            self.liquidity.sweeps = detect_sweeps(&m5_bars, &levels, atr);
        }

        self.warmup = if self.all_tfs_ready() {
            WarmupStatus::Ready
        } else {
            WarmupStatus::Warming
        };
        self.as_of = Some(bar.ts);
        Ok(())
    }

    /// Build a state from a batch of `(tf, candle)` events in order.
    /// Equivalent to calling [`Self::advance`] in a loop — and that is
    /// the invariant the tests check, because anything else is drift.
    pub fn from_bars(
        events: &[(Timeframe, Candle)],
        calendar: &dyn Calendar,
    ) -> Result<Self, GapError> {
        let mut s = Self::new();
        for (tf, bar) in events {
            s.advance(*tf, bar, calendar)?;
        }
        Ok(s)
    }

    /// Record (but do not process) a forming bar on `tf`. Detectors
    /// never see it — they read [`TimeframeState::bars`].
    pub fn set_forming(&mut self, tf: Timeframe, bar: Candle) {
        self.tf_mut(tf).forming = Some(bar);
    }

    fn all_tfs_ready(&self) -> bool {
        [&self.m1, &self.m5, &self.m15, &self.h1, &self.h4, &self.d1]
            .iter()
            .all(|t| t.status == TfStatus::Ready)
    }
}

/// Most recent non-`None` ATR value in the series, or zero if the
/// series is still warming up. Liquidity detectors use this as the
/// tolerance scale; passing a stale `None` would collapse the floor to
/// its raw 1.xx minimums, which is safe but less discriminating.
fn last_some_atr(atr: &[Option<Decimal>]) -> Decimal {
    atr.iter().rev().find_map(|v| *v).unwrap_or(dec!(0))
}

impl Default for MarketState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::aggregator::{BarAggregator, SessionReset, Tick};
    use crate::state::calendar::GoldCalendar;
    use chrono::{Duration, TimeZone};
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn at(y: i32, mo: u32, d: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, m, s).unwrap()
    }

    // Generate a deterministic bar stream over `minutes` minutes starting
    // at `start` (which must be session-reset aligned). Returns the
    // aggregator's emitted bars per the cascade.
    fn run_aggregator(start: DateTime<Utc>, minutes: usize) -> Vec<(Timeframe, Candle)> {
        let mut agg = BarAggregator::new(start, dec!(3_000), SessionReset::default());
        let mut emitted = Vec::new();
        for i in 0..minutes {
            let ts = start + Duration::minutes(i as i64) + Duration::seconds(30);
            // Deterministic price walk — sinusoidal-ish over i.
            let shift = Decimal::from((i as i64 * 7) % 41 - 20);
            let mid = dec!(3_000) + shift;
            emitted.extend(agg.on_tick(&Tick {
                ts,
                bid: mid - dec!(1),
                ask: mid + dec!(1),
            }));
        }
        emitted.extend(agg.on_clock(start + Duration::minutes(minutes as i64)));
        emitted
    }

    // SPEC §22.2 — incremental and batch paths MUST produce identical
    // state. One bar at a time, or all at once, no drift (PHASE2
    // pitfall 13). This is PHASE2 step 19's gate #1.
    #[test]
    fn incremental_matches_batch() {
        let cal = GoldCalendar::new();
        let events = run_aggregator(at(2027, 1, 4, 20, 0, 0), 90);
        assert!(!events.is_empty());

        // Walk the event log in increasing prefix lengths and compare
        // the state built incrementally with the one built in batch.
        // Drift is silent; the only way to catch it is to compare.
        for n in 1..=events.len() {
            let prefix = &events[..n];
            let mut inc = MarketState::new();
            for (tf, bar) in prefix {
                inc.advance(*tf, bar, &cal).unwrap();
            }
            let batch = MarketState::from_bars(prefix, &cal).unwrap();
            assert_eq!(
                inc, batch,
                "drift at prefix length {n}: incremental != batch"
            );
        }
    }

    // SPEC §22.8 — no detector reads a forming bar, single- or
    // cross-timeframe. Build a state at various `t`s and verify that,
    // for every TF, the last bar visible to detectors has already
    // closed (its ts ≤ t — under the convention that `Candle.ts` is
    // the close time). This is PHASE2 step 19's gate #2.
    #[test]
    fn higher_tf_never_reads_a_forming_bar() {
        let cal = GoldCalendar::new();
        let start = at(2027, 1, 4, 20, 0, 0);
        let minutes = 300;
        let events = run_aggregator(start, minutes);
        // Build the "current" state by feeding every event. Since the
        // aggregator only emits CLOSED bars, nothing the state receives
        // is forming. The invariant under test: for any snapshot
        // `state.as_of = t`, every tf's last bar has ts ≤ t.
        for n in 1..=events.len() {
            let state = MarketState::from_bars(&events[..n], &cal).unwrap();
            let t = state.as_of.expect("as_of set after first advance");
            for tf in [
                Timeframe::M1,
                Timeframe::M5,
                Timeframe::M15,
                Timeframe::H1,
                Timeframe::H4,
                Timeframe::D1,
            ] {
                if let Some(last) = state.tf(tf).bars.last() {
                    assert!(
                        last.ts <= t,
                        "{tf:?} exposed a bar at {} with state.as_of = {t}",
                        last.ts
                    );
                }
            }
        }
    }

    // And explicitly: a forming bar set via `set_forming` does not
    // appear in the ring, so detectors that read `bars.as_slice()`
    // never see it. This is the cross-TF-repaint defence (pitfall 17).
    #[test]
    fn forming_bar_is_not_in_the_detector_window() {
        let cal = GoldCalendar::new();
        let mut state = MarketState::new();
        // Seed H1 with a single closed bar so the ring is non-empty.
        let closed = Candle {
            ts: at(2027, 1, 4, 21, 0, 0),
            open: dec!(3_000),
            high: dec!(3_010),
            low: dec!(2_990),
            close: dec!(3_005),
            volume: dec!(3600),
            closed: true,
        };
        state.advance(Timeframe::H1, &closed, &cal).unwrap();
        // Add a forming H1 bar.
        let forming = Candle {
            ts: at(2027, 1, 4, 22, 0, 0), // next H1 close — still forming
            open: dec!(3_005),
            high: dec!(3_020),
            low: dec!(3_005),
            close: dec!(3_015),
            volume: dec!(1800),
            closed: false,
        };
        state.set_forming(Timeframe::H1, forming.clone());
        // The ring still reports only the closed bar.
        let tf_state = state.tf(Timeframe::H1);
        assert_eq!(tf_state.bars.len(), 1);
        assert_eq!(tf_state.bars.last().unwrap().close, dec!(3_005));
        // And the forming bar is recorded separately, untouched by
        // the detectors.
        assert_eq!(tf_state.forming.as_ref().unwrap().close, dec!(3_015));
    }

    // TfStatus flips from Warming to Ready at warmup_min.
    #[test]
    fn warmup_flips_at_warmup_min() {
        let cal = GoldCalendar::new();
        let mut state = MarketState::new();
        assert_eq!(state.m1.status, TfStatus::Warming);
        // Push 100 contiguous M1 bars.
        for i in 0..100u32 {
            let bar = Candle {
                ts: at(2027, 1, 4, 20, 0, 0) + Duration::minutes(i as i64 + 1),
                open: dec!(3_000),
                high: dec!(3_001),
                low: dec!(2_999),
                close: dec!(3_000),
                volume: dec!(60),
                closed: true,
            };
            state.advance(Timeframe::M1, &bar, &cal).unwrap();
        }
        assert_eq!(state.m1.status, TfStatus::Ready);
    }

    // The aggregator + state composition: one tick stream producing
    // consistent bars across all six TFs, each advanced into its own
    // ring without any cross-TF disagreement (SPEC §25.1).
    #[test]
    fn aggregator_plus_state_keeps_tfs_consistent() {
        let cal = GoldCalendar::new();
        let events = run_aggregator(at(2027, 1, 4, 20, 0, 0), 60);
        let state = MarketState::from_bars(&events, &cal).unwrap();
        let m1_count = state.m1.bars.len();
        let m5_count = state.m5.bars.len();
        let m15_count = state.m15.bars.len();
        let h1_count = state.h1.bars.len();
        assert_eq!(m1_count, 60);
        assert_eq!(m5_count, 12);
        assert_eq!(m15_count, 4);
        assert_eq!(h1_count, 1);
        // And the final M5 bar's close equals the final M1's close —
        // cross-TF agreement by construction.
        assert_eq!(
            state.m5.bars.last().unwrap().close,
            state.m1.bars.last().unwrap().close
        );
        assert_eq!(
            state.h1.bars.last().unwrap().close,
            state.m1.bars.last().unwrap().close
        );
    }

    // PHASE2 pitfall 24 — per-index FVG ATR is what the state wires in.
    // A controlled 3-candle imbalance: verify the state's FVG list
    // matches what `detect_fvg_per_atr` returns directly.
    #[test]
    fn fvgs_use_per_index_atr_from_the_call_site() {
        let cal = GoldCalendar::new();
        let mut state = MarketState::new();
        // Hand-constructed bull FVG scenario on M5: 3 candles with a
        // directional middle and an adequate gap size relative to ATR.
        // We feed enough early bars to warm up ATR(14).
        let start = at(2027, 1, 4, 20, 0, 0);
        let mut candles: Vec<Candle> = Vec::new();
        // 20 flat bars to warm ATR.
        for i in 0..20u32 {
            candles.push(Candle {
                ts: start + Duration::minutes(5 * (i as i64 + 1)),
                open: dec!(3_000),
                high: dec!(3_001),
                low: dec!(2_999),
                close: dec!(3_000),
                volume: dec!(300),
                closed: true,
            });
        }
        // Then a bull FVG: prev.high=3_001, mid green pushes up,
        // next.low=3_005 ⇒ gap 4 USD. With flat-ATR history, per-index
        // ATR is small, so the size floor is 1.50 (the raw min).
        candles.push(Candle {
            ts: start + Duration::minutes(5 * 21),
            open: dec!(3_000),
            high: dec!(3_005),
            low: dec!(2_999),
            close: dec!(3_005),
            volume: dec!(300),
            closed: true,
        });
        candles.push(Candle {
            ts: start + Duration::minutes(5 * 22),
            open: dec!(3_005),
            high: dec!(3_010),
            low: dec!(3_006),
            close: dec!(3_010),
            volume: dec!(300),
            closed: true,
        });
        for bar in &candles {
            state.advance(Timeframe::M5, bar, &cal).unwrap();
        }
        // The state's FVG list must agree with what the per-index ATR
        // detector would return on the same bars/ATR.
        let bars = state.m5.bars.as_slice().to_vec();
        let expected = detect_fvg_per_atr(&bars, &state.m5.atr);
        assert_eq!(state.m5.fvgs, expected);
    }

    // SPEC §6.1 — the state's PDH/PDL surfaces the previous broker-day
    // high/low. Step 24's scoring reads `state.liquidity.pdh_pdl`;
    // without this wiring it would score zero silently.
    //
    // D1 bars close at session_reset_hour (20 UTC by default) and cover
    // (prev_boundary, this_boundary]. The "previous day" the detector
    // scans is [now − 1d, now) in broker time, keyed off the LAST D1
    // bar's ts. So: two D1 bars at 20 UTC on consecutive days. The
    // older one (ts = day-N 20:00) carries the "previous day" OHLC
    // once the newer one (day-N+1 20:00) arrives.
    #[test]
    fn liquidity_map_surfaces_pdh_and_pdl_from_d1() {
        use crate::detectors::liquidity::LevelKind;
        let cal = GoldCalendar::new();
        let mut state = MarketState::new();
        // Previous broker day — high 3_010, low 2_990.
        let prev = Candle {
            ts: at(2027, 1, 5, 20, 0, 0),
            open: dec!(3_000),
            high: dec!(3_010),
            low: dec!(2_990),
            close: dec!(3_005),
            volume: dec!(86_400),
            closed: true,
        };
        // Current broker day — irrelevant OHLC; its close pushes `now`
        // past the previous-day boundary so previous_day_levels scans
        // `prev`'s window.
        let curr = Candle {
            ts: at(2027, 1, 6, 20, 0, 0),
            open: dec!(3_005),
            high: dec!(3_020),
            low: dec!(2_995),
            close: dec!(3_015),
            volume: dec!(86_400),
            closed: true,
        };
        state.advance(Timeframe::D1, &prev, &cal).unwrap();
        state.advance(Timeframe::D1, &curr, &cal).unwrap();

        // Exactly two levels: PDH and PDL, at 3_010 and 2_990.
        let levels = &state.liquidity.pdh_pdl;
        assert_eq!(levels.len(), 2);
        let pdh = levels.iter().find(|l| l.kind == LevelKind::Pdh).unwrap();
        let pdl = levels.iter().find(|l| l.kind == LevelKind::Pdl).unwrap();
        assert_eq!(pdh.price, dec!(3_010));
        assert_eq!(pdl.price, dec!(2_990));
    }

    // And with a non-default session_reset_hour, the broker-day
    // boundary follows the config. PDH/PDL slice the same way.
    #[test]
    fn liquidity_respects_configured_session_reset_hour() {
        use crate::detectors::liquidity::LevelKind;
        let cal = GoldCalendar::new();
        let mut state = MarketState::with_session_reset(0); // UTC midnight
        let prev = Candle {
            ts: at(2027, 1, 5, 0, 0, 0),
            open: dec!(3_000),
            high: dec!(3_015),
            low: dec!(2_985),
            close: dec!(3_005),
            volume: dec!(86_400),
            closed: true,
        };
        let curr = Candle {
            ts: at(2027, 1, 6, 0, 0, 0),
            open: dec!(3_005),
            high: dec!(3_020),
            low: dec!(2_995),
            close: dec!(3_015),
            volume: dec!(86_400),
            closed: true,
        };
        state.advance(Timeframe::D1, &prev, &cal).unwrap();
        state.advance(Timeframe::D1, &curr, &cal).unwrap();
        let levels = &state.liquidity.pdh_pdl;
        assert_eq!(levels.len(), 2);
        assert_eq!(
            levels
                .iter()
                .find(|l| l.kind == LevelKind::Pdh)
                .unwrap()
                .price,
            dec!(3_015),
        );
        assert_eq!(
            levels
                .iter()
                .find(|l| l.kind == LevelKind::Pdl)
                .unwrap()
                .price,
            dec!(2_985),
        );
    }

    // Empty state has an empty liquidity map — the default — and a
    // single D1 advance does not yet produce PDH/PDL (previous-day
    // window needs at least one earlier D1 bar). This keeps callers
    // from mistakenly believing a single-day warm-up has produced
    // liquidity levels.
    #[test]
    fn liquidity_empty_when_only_one_d1_bar_present() {
        let cal = GoldCalendar::new();
        let mut state = MarketState::new();
        let only = Candle {
            ts: at(2027, 1, 5, 20, 0, 0),
            open: dec!(3_000),
            high: dec!(3_010),
            low: dec!(2_990),
            close: dec!(3_005),
            volume: dec!(86_400),
            closed: true,
        };
        state.advance(Timeframe::D1, &only, &cal).unwrap();
        assert!(state.liquidity.pdh_pdl.is_empty());
    }
}
