//! SPEC §2 trend state, §3 BOS/CHoCH, §4 MSS, §9 displacement.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::detectors::liquidity::{Sweep, SweepDirection};
use crate::detectors::swing::{Swing, SwingKind};
use crate::model::Candle;
use crate::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trend {
    Bullish,
    Bearish,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureEvent {
    BosBull,
    BosBear,
    ChochBull,
    ChochBear,
}

/// H1 trend state from the last four alternating swings (SPEC §2).
///
/// Fewer than four → `Neutral`. Bullish requires strictly higher high AND
/// strictly higher low; bearish is the mirror.
#[must_use]
pub fn trend_state(swings: &[Swing]) -> Trend {
    if swings.len() < 4 {
        return Trend::Neutral;
    }
    let tail = &swings[swings.len() - 4..];
    let highs: Vec<&Swing> = tail.iter().filter(|s| s.kind == SwingKind::High).collect();
    let lows: Vec<&Swing> = tail.iter().filter(|s| s.kind == SwingKind::Low).collect();
    if highs.len() != 2 || lows.len() != 2 {
        return Trend::Neutral;
    }
    // highs[0] is older, highs[1] newer (swings are index-ascending).
    let (h1, h2) = (highs[0].price, highs[1].price);
    let (l1, l2) = (lows[0].price, lows[1].price);
    if h2 > h1 && l2 > l1 {
        Trend::Bullish
    } else if h2 < h1 && l2 < l1 {
        Trend::Bearish
    } else {
        Trend::Neutral
    }
}

/// BOS / CHoCH detection over swings, each event emitted at the index of
/// the confirming close (SPEC §3).
///
/// For every consecutive four-swing window, check the pattern match, then
/// scan forward through `bars` for the first close beyond `L[-1]`. A
/// provisional event is discarded if a later swing forms before the
/// confirming close: structure from stale swings is not valid structure.
#[must_use]
pub fn detect_structure(bars: &[Candle], swings: &[Swing]) -> Vec<(usize, StructureEvent)> {
    let mut out = Vec::new();
    if swings.len() < 4 {
        return out;
    }

    for i in 0..=swings.len() - 4 {
        let w = &swings[i..i + 4];
        let Some(event) = classify_window(w) else {
            continue;
        };

        let newest = &w[3];
        // Confirming close strictly after the newest swing's bar.
        let start = newest.index + 1;
        // If another swing formed later, the pattern is provisional only
        // up to the swing preceding it.
        let end_exclusive = if i + 4 < swings.len() {
            swings[i + 4].index
        } else {
            bars.len()
        };
        if start >= end_exclusive {
            continue;
        }

        let bullish = matches!(event, StructureEvent::BosBull | StructureEvent::ChochBull);
        let level = newest.price;
        let hit = bars[start..end_exclusive]
            .iter()
            .enumerate()
            .find(|(_, b)| {
                if bullish {
                    b.close > level
                } else {
                    b.close < level
                }
            });

        if let Some((offset, _)) = hit {
            out.push((start + offset, event));
        }
    }

    out
}

fn classify_window(w: &[Swing]) -> Option<StructureEvent> {
    debug_assert_eq!(w.len(), 4);
    let k: [SwingKind; 4] = [w[0].kind, w[1].kind, w[2].kind, w[3].kind];
    let p: [Decimal; 4] = [w[0].price, w[1].price, w[2].price, w[3].price];

    use SwingKind::{High as H, Low as L};
    // SPEC §3 uses L[-1]..L[-4] newest-first; the indices below are
    // oldest-first (w[0] oldest, w[3] newest). Translation:
    //   L[-4] = p[0], L[-3] = p[1], L[-2] = p[2], L[-1] = p[3].

    // BosBull: L, H, L, H   with   p[0] < p[2] < p[1] < p[3]
    if k == [L, H, L, H] && p[0] < p[2] && p[2] < p[1] && p[1] < p[3] {
        return Some(StructureEvent::BosBull);
    }
    // BosBear: H, L, H, L   with   p[0] > p[2] > p[1] > p[3]
    if k == [H, L, H, L] && p[0] > p[2] && p[2] > p[1] && p[1] > p[3] {
        return Some(StructureEvent::BosBear);
    }
    // ChochBull: L, H, L, H   with   p[3] > p[1] > p[0] > p[2]
    if k == [L, H, L, H] && p[3] > p[1] && p[1] > p[0] && p[0] > p[2] {
        return Some(StructureEvent::ChochBull);
    }
    // ChochBear: H, L, H, L   with   p[3] < p[1] < p[0] < p[2]
    if k == [H, L, H, L] && p[3] < p[1] && p[1] < p[0] && p[0] < p[2] {
        return Some(StructureEvent::ChochBear);
    }
    None
}

/// Market Structure Shift (SPEC §4).
///
/// A CHoCH within `max_bars` of an opposite-direction sweep. The sweep
/// must precede the CHoCH (`sweep.index <= choch.index`). Emitted at the
/// CHoCH's index.
#[must_use]
pub fn detect_mss(
    structure: &[(usize, StructureEvent)],
    sweeps: &[Sweep],
    max_bars: usize,
) -> Vec<(usize, Side)> {
    let mut out = Vec::new();
    for &(choch_idx, ev) in structure {
        let (want_dir, side) = match ev {
            StructureEvent::ChochBull => (SweepDirection::Below, Side::Buy),
            StructureEvent::ChochBear => (SweepDirection::Above, Side::Sell),
            _ => continue,
        };
        let any = sweeps.iter().any(|s| {
            s.direction == want_dir && s.index <= choch_idx && choch_idx - s.index <= max_bars
        });
        if any {
            out.push((choch_idx, side));
        }
    }
    out
}

/// Displacement (SPEC §9): strong directional candle, body ≥ 1.5×ATR and
/// ≥ 60 % of the bar range.
#[must_use]
pub fn is_displacement(bar: &Candle, atr: Decimal) -> bool {
    let body = (bar.close - bar.open).abs();
    let range = bar.high - bar.low;
    if range == dec!(0) {
        return false;
    }
    body >= dec!(1.5) * atr && body / range >= dec!(0.6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn swing(index: usize, price: Decimal, kind: SwingKind) -> Swing {
        Swing { index, price, kind }
    }

    fn mk_bar(close: Decimal) -> Candle {
        Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
            open: close,
            high: close + dec!(0.5),
            low: close - dec!(0.5),
            close,
            volume: dec!(0),
            closed: true,
        }
    }

    // SPEC §2 — the four-swing windows the detector must recognise.
    #[test]
    fn trend_from_four_swings() {
        // bullish: H2 > H1 and L2 > L1, alternation L H L H
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(10), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
            swing(11, dec!(12), SwingKind::High),
        ];
        assert_eq!(trend_state(&swings), Trend::Bullish);

        // bearish mirror
        let swings = vec![
            swing(2, dec!(12), SwingKind::High),
            swing(5, dec!(8), SwingKind::Low),
            swing(8, dec!(11), SwingKind::High),
            swing(11, dec!(7), SwingKind::Low),
        ];
        assert_eq!(trend_state(&swings), Trend::Bearish);

        // neutral — lower high but higher low
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(11), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
            swing(11, dec!(10), SwingKind::High),
        ];
        assert_eq!(trend_state(&swings), Trend::Neutral);
    }

    #[test]
    fn trend_needs_four_swings() {
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(10), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
        ];
        assert_eq!(trend_state(&swings), Trend::Neutral);
    }

    // Helper: build a bars Vec whose length extends past `last_swing_idx`
    // and whose close at `confirm_idx` is `confirm_close`. Intermediate
    // and tail bars close at `neutral`, chosen so neither a bullish nor a
    // bearish check fires on them.
    fn bars_with_confirm(
        last_swing_idx: usize,
        confirm_idx: usize,
        confirm_close: Decimal,
        neutral: Decimal,
        tail_len: usize,
    ) -> Vec<Candle> {
        let mut bars = Vec::new();
        for i in 0..=last_swing_idx {
            bars.push(mk_bar(dec!(10) + Decimal::from(i)));
        }
        for _ in (last_swing_idx + 1)..confirm_idx {
            bars.push(mk_bar(neutral));
        }
        bars.push(mk_bar(confirm_close));
        for _ in 0..tail_len {
            bars.push(mk_bar(neutral));
        }
        bars
    }

    // SPEC §3 — BosBull: k = L,H,L,H with p[0] < p[2] < p[1] < p[3].
    // Prices chosen: p = 8, 12, 9, 15.
    #[test]
    fn bos_bull_fires_on_close_above_last_high() {
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(12), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
            swing(11, dec!(15), SwingKind::High),
        ];
        // Confirming close of 16 > 15 at bar 14. Neutral = 14 so
        // intermediate/tail bars never exceed 15.
        let bars = bars_with_confirm(11, 14, dec!(16), dec!(14), 3);
        let events = detect_structure(&bars, &swings);
        assert_eq!(events, vec![(14, StructureEvent::BosBull)]);
    }

    // Mirror of BosBull. k = H,L,H,L and p[0] > p[2] > p[1] > p[3].
    // Prices: p = 15, 9, 12, 8.
    #[test]
    fn bos_bear_fires_on_close_below_last_low() {
        let swings = vec![
            swing(2, dec!(15), SwingKind::High),
            swing(5, dec!(9), SwingKind::Low),
            swing(8, dec!(12), SwingKind::High),
            swing(11, dec!(8), SwingKind::Low),
        ];
        // Neutral = 9 so intermediate/tail bars stay above the 8 level.
        let bars = bars_with_confirm(11, 13, dec!(7), dec!(9), 2);
        let events = detect_structure(&bars, &swings);
        assert_eq!(events, vec![(13, StructureEvent::BosBear)]);
    }

    // SPEC §3 — ChochBull: L,H,L,H with p[3] > p[1] > p[0] > p[2].
    // Prices: p = 10, 12, 9, 15. p[2]=9 is lower than p[0]=10 (LL), and
    // p[3]=15 is higher than p[1]=12 (HH).
    #[test]
    fn choch_bull_fires_on_close_above_last_high() {
        let swings = vec![
            swing(2, dec!(10), SwingKind::Low),
            swing(5, dec!(12), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
            swing(11, dec!(15), SwingKind::High),
        ];
        let bars = bars_with_confirm(11, 13, dec!(16), dec!(14), 2);
        let events = detect_structure(&bars, &swings);
        assert_eq!(events, vec![(13, StructureEvent::ChochBull)]);
    }

    // Mirror of ChochBull. H,L,H,L with p[3] < p[1] < p[0] < p[2].
    // Prices: p = 10, 9, 11, 7.
    #[test]
    fn choch_bear_fires_on_close_below_last_low() {
        let swings = vec![
            swing(2, dec!(10), SwingKind::High),
            swing(5, dec!(9), SwingKind::Low),
            swing(8, dec!(11), SwingKind::High),
            swing(11, dec!(7), SwingKind::Low),
        ];
        let bars = bars_with_confirm(11, 12, dec!(6), dec!(8), 2);
        let events = detect_structure(&bars, &swings);
        assert_eq!(events, vec![(12, StructureEvent::ChochBear)]);
    }

    // Without a confirming close, no event may be emitted.
    #[test]
    fn unconfirmed_pattern_is_not_emitted() {
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(12), SwingKind::High),
            swing(8, dec!(9), SwingKind::Low),
            swing(11, dec!(15), SwingKind::High),
        ];
        // All post-swing bars close below 15 — no confirmation.
        let mut bars = Vec::new();
        for i in 0..=15 {
            bars.push(mk_bar(dec!(10) + Decimal::from(i) * dec!(0.01)));
        }
        let events = detect_structure(&bars, &swings);
        assert!(events.is_empty(), "got {events:?}");
    }

    // Exact ordering requirement: if the four swings do not satisfy the
    // numeric inequality, no event must fire even when the kinds match.
    #[test]
    fn mismatched_ordering_does_not_fire() {
        // Kinds match BosBull but p[2]=13 violates p[2] < p[1].
        let swings = vec![
            swing(2, dec!(8), SwingKind::Low),
            swing(5, dec!(12), SwingKind::High),
            swing(8, dec!(13), SwingKind::Low),
            swing(11, dec!(15), SwingKind::High),
        ];
        let bars = bars_with_confirm(11, 13, dec!(16), dec!(14), 2);
        assert!(detect_structure(&bars, &swings).is_empty());
    }

    // SPEC §4 — MSS. A ChochBull + preceding Below sweep → Side::Buy.
    #[test]
    fn mss_pairs_choch_with_opposite_sweep() {
        use crate::detectors::liquidity::{LevelKind, LiquidityLevel};
        let level = LiquidityLevel {
            price: dec!(9),
            kind: LevelKind::Pdl,
            formed_at: 4,
            swept_at: Some(10),
        };
        let sweep_below = Sweep {
            index: 10,
            level: level.clone(),
            direction: SweepDirection::Below,
        };
        let sweep_far = Sweep {
            index: 2,
            level,
            direction: SweepDirection::Below,
        };
        let structure = vec![(12, StructureEvent::ChochBull)];
        // max_bars = 3 — sweep_below at 10 is within (12-10=2 <= 3),
        // sweep_far at 2 is not (12-2=10 > 3).
        let mss = detect_mss(&structure, &[sweep_below, sweep_far.clone()], 3);
        assert_eq!(mss, vec![(12, Side::Buy)]);

        // Far-only: no MSS.
        let mss = detect_mss(&structure, &[sweep_far], 3);
        assert!(mss.is_empty());
    }

    #[test]
    fn mss_rejects_same_direction_sweep() {
        use crate::detectors::liquidity::{LevelKind, LiquidityLevel};
        let level = LiquidityLevel {
            price: dec!(15),
            kind: LevelKind::Pdh,
            formed_at: 4,
            swept_at: Some(10),
        };
        // ChochBull expects a Below sweep; an Above sweep must not trigger MSS.
        let sweep = Sweep {
            index: 10,
            level,
            direction: SweepDirection::Above,
        };
        let structure = vec![(12, StructureEvent::ChochBull)];
        assert!(detect_mss(&structure, &[sweep], 3).is_empty());
    }

    #[test]
    fn displacement_requires_body_and_ratio() {
        // body = 1.5, range = 2, atr = 1 → body/range = 0.75, 1.5 ≥ 1.5 ✓
        let bar = Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
            open: dec!(10),
            high: dec!(11.5),
            low: dec!(9.5),
            close: dec!(11.5),
            volume: dec!(0),
            closed: true,
        };
        assert!(is_displacement(&bar, dec!(1)));

        // Same body but wider range → ratio fails.
        let wide = Candle {
            high: dec!(14),
            low: dec!(6),
            ..bar.clone()
        };
        assert!(!is_displacement(&wide, dec!(1)));

        // Smaller body → size fails.
        let small = Candle {
            open: dec!(10),
            close: dec!(10.5),
            ..bar
        };
        assert!(!is_displacement(&small, dec!(1)));
    }
}
