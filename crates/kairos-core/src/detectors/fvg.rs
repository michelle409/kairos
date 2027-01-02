//! SPEC §7 — Fair Value Gaps.
//!
//! Three-candle imbalance at middle index `i`. The directional-middle
//! requirement (SPEC §7) is not optional: an ordinary gap between two
//! adjacent candles (`low[i] > high[i-1]`) is not an FVG — the real
//! condition spans three candles (PHASE2 pitfall 2).

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::model::Candle;
use crate::Side;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fvg {
    pub index: usize,
    pub top: Decimal,
    pub bottom: Decimal,
    pub side: Side,
    pub mitigated_at: Option<usize>,
}

/// Detect fair value gaps (SPEC §7).
///
/// Walks every middle candle `i` in `1..bars.len() - 1`, applies the
/// three-candle imbalance and directional-middle filters, drops gaps
/// smaller than `max(1.50, 0.5 × ATR)`, merges consecutive overlapping
/// same-side gaps, then marks mitigation — the first bar `j ≥ i + 2`
/// that enters the zone.
#[must_use]
pub fn detect_fvg(bars: &[Candle], atr: Decimal) -> Vec<Fvg> {
    if bars.len() < 3 {
        return Vec::new();
    }

    let size_floor = (dec!(0.5) * atr).max(dec!(1.50));
    let mut raw: Vec<Fvg> = Vec::new();

    for i in 1..bars.len() - 1 {
        let prev = &bars[i - 1];
        let mid = &bars[i];
        let next = &bars[i + 1];

        // Bullish: previous high below next low, middle candle green.
        if prev.high < next.low && mid.close > mid.open {
            let top = next.low;
            let bottom = prev.high;
            if top - bottom >= size_floor {
                raw.push(Fvg {
                    index: i,
                    top,
                    bottom,
                    side: Side::Buy,
                    mitigated_at: None,
                });
            }
            continue;
        }

        // Bearish: previous low above next high, middle candle red.
        if prev.low > next.high && mid.close < mid.open {
            let top = prev.low;
            let bottom = next.high;
            if top - bottom >= size_floor {
                raw.push(Fvg {
                    index: i,
                    top,
                    bottom,
                    side: Side::Sell,
                    mitigated_at: None,
                });
            }
        }
    }

    let merged = merge_overlapping(raw);
    mark_mitigation(bars, merged)
}

/// Variant of [`detect_fvg`] using per-index ATR (SPEC §7, PHASE2
/// pitfall 24). Each middle candle `i` is sized against `atr[i]` — the
/// "ATR at the index in question" the SPEC line 13 requires. The
/// scalar-ATR variant only matches that semantic when the caller slices
/// a 3-candle window; a caller that computes one ATR over a long slice
/// and passes it in gets the size floor wrong on every gap but one,
/// and nothing fails.
///
/// When `atr[i]` is `None` (an index below the ATR warmup) the size
/// floor degrades to the raw 1.50 USD minimum — equivalent to passing
/// zero to the scalar variant.
#[must_use]
pub fn detect_fvg_per_atr(bars: &[Candle], atr: &[Option<Decimal>]) -> Vec<Fvg> {
    if bars.len() < 3 {
        return Vec::new();
    }
    let mut raw: Vec<Fvg> = Vec::new();

    for i in 1..bars.len() - 1 {
        let prev = &bars[i - 1];
        let mid = &bars[i];
        let next = &bars[i + 1];

        let a_i = atr.get(i).copied().flatten().unwrap_or(dec!(0));
        let size_floor = (dec!(0.5) * a_i).max(dec!(1.50));

        if prev.high < next.low && mid.close > mid.open {
            let top = next.low;
            let bottom = prev.high;
            if top - bottom >= size_floor {
                raw.push(Fvg {
                    index: i,
                    top,
                    bottom,
                    side: Side::Buy,
                    mitigated_at: None,
                });
            }
            continue;
        }

        if prev.low > next.high && mid.close < mid.open {
            let top = prev.low;
            let bottom = next.high;
            if top - bottom >= size_floor {
                raw.push(Fvg {
                    index: i,
                    top,
                    bottom,
                    side: Side::Sell,
                    mitigated_at: None,
                });
            }
        }
    }

    let merged = merge_overlapping(raw);
    mark_mitigation(bars, merged)
}

fn merge_overlapping(raw: Vec<Fvg>) -> Vec<Fvg> {
    if raw.len() < 2 {
        return raw;
    }
    let mut out: Vec<Fvg> = Vec::with_capacity(raw.len());
    for f in raw {
        match out.last_mut() {
            Some(prev)
                if prev.side == f.side
                    && prev.index + 1 >= f.index.saturating_sub(0)
                    && overlaps(prev, &f) =>
            {
                prev.top = prev.top.max(f.top);
                prev.bottom = prev.bottom.min(f.bottom);
                // The merged entry keeps the earlier index (first formation)
                // so mitigation is measured from the oldest constituent.
            }
            _ => out.push(f),
        }
    }
    out
}

fn overlaps(a: &Fvg, b: &Fvg) -> bool {
    // Two gaps overlap if their price ranges share any point. They are
    // treated as consecutive if their middle candles are within one bar of
    // each other (PHASE2 test intent: "consecutive overlapping").
    let near = b.index <= a.index + 2;
    let price_overlap = !(b.bottom > a.top || a.bottom > b.top);
    near && price_overlap
}

fn mark_mitigation(bars: &[Candle], mut gaps: Vec<Fvg>) -> Vec<Fvg> {
    for g in gaps.iter_mut() {
        for (j, b) in bars.iter().enumerate().skip(g.index + 2) {
            let hit = match g.side {
                Side::Buy => b.low <= g.top,
                Side::Sell => b.high >= g.bottom,
            };
            if hit {
                g.mitigated_at = Some(j);
                break;
            }
        }
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn bar(o: Decimal, h: Decimal, l: Decimal, c: Decimal) -> Candle {
        Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
            open: o,
            high: h,
            low: l,
            close: c,
            volume: dec!(0),
            closed: true,
        }
    }

    // Classic bullish three-candle imbalance: prev.high = 100, middle is
    // a strong green bar, next.low = 103 → gap from 100 to 103. ATR=2 so
    // size floor = max(1.50, 1.00) = 1.50. Gap size = 3 ≥ 1.50 ✓.
    #[test]
    fn bullish_fvg_fires_when_middle_is_directional() {
        // Later bars stay strictly above top=103 so the gap is unmitigated.
        let bars = vec![
            bar(dec!(99), dec!(100), dec!(98), dec!(99)),
            bar(dec!(100), dec!(104), dec!(100), dec!(104)),
            bar(dec!(104), dec!(106), dec!(103), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
        ];
        let gaps = detect_fvg(&bars, dec!(2));
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].index, 1);
        assert_eq!(gaps[0].side, Side::Buy);
        assert_eq!(gaps[0].bottom, dec!(100));
        assert_eq!(gaps[0].top, dec!(103));
        assert!(gaps[0].mitigated_at.is_none());
    }

    // SPEC §7 — directional middle is mandatory. Same 3-candle imbalance
    // but the middle candle is RED (close < open). Must not fire.
    #[test]
    fn nondirectional_middle_does_not_fire() {
        let bars = vec![
            bar(dec!(99), dec!(100), dec!(98), dec!(99)),
            // imbalance gap present (prev.high=100 < next.low=103) but
            // mid is a red candle so the directional filter rejects it.
            bar(dec!(104), dec!(104), dec!(100), dec!(101)),
            bar(dec!(104), dec!(105), dec!(103), dec!(104)),
        ];
        let gaps = detect_fvg(&bars, dec!(2));
        assert!(gaps.is_empty(), "got {gaps:?}");
    }

    // PHASE2 pitfall 2: `low[i] > high[i-1]` is an ordinary 2-candle gap,
    // NOT an FVG. A 3-candle imbalance requires low[i+1] > high[i-1].
    // Here we construct exactly that kind of 2-candle gap and expect no
    // FVG to fire.
    #[test]
    fn two_candle_gap_is_not_an_fvg() {
        // Sequence: high[0] = 100, low[1] = 103 (adjacent-candle gap).
        // But high[0] = 100 ... next is bar[1]. For middle index 0 there is
        // no prev; for middle index 1 prev is bar[0] and next is bar[2].
        // If bar[2].low = 101 < bar[0].high = 100? No, 101 > 100 ... this
        // IS a 3-candle imbalance. The point of the pitfall is that the
        // detector must not key off only TWO candles. Our construction
        // below fires on two consecutive candles only (gap between 0 and
        // 1) but bar[2].low = 99 closes the gap from the far side, so no
        // 3-candle imbalance exists.
        let bars = vec![
            bar(dec!(99), dec!(100), dec!(98), dec!(99)),
            bar(dec!(103), dec!(105), dec!(103), dec!(104)),
            bar(dec!(99), dec!(104), dec!(98), dec!(99)),
        ];
        let gaps = detect_fvg(&bars, dec!(2));
        assert!(gaps.is_empty(), "got {gaps:?}");
    }

    // Bearish mirror of the bullish case.
    #[test]
    fn bearish_fvg_fires_when_middle_is_red() {
        let bars = vec![
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(104), dec!(104), dec!(100), dec!(100)),
            bar(dec!(99), dec!(99), dec!(97), dec!(98)),
        ];
        let gaps = detect_fvg(&bars, dec!(2));
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].side, Side::Sell);
        assert_eq!(gaps[0].top, dec!(104)); // prev.low
        assert_eq!(gaps[0].bottom, dec!(99)); // next.high
    }

    // Size floor: a gap just below max(1.50, 0.5*atr) must be discarded.
    #[test]
    fn small_fvg_is_discarded() {
        let bars = vec![
            bar(dec!(99.5), dec!(100), dec!(99), dec!(99.5)),
            bar(dec!(100), dec!(101.2), dec!(100), dec!(101.2)),
            bar(dec!(101.2), dec!(101.4), dec!(101.2), dec!(101.4)),
        ];
        // ATR = 1, floor = max(1.50, 0.5) = 1.50. Gap = 1.2 < 1.50. Drop.
        let gaps = detect_fvg(&bars, dec!(1));
        assert!(gaps.is_empty(), "got {gaps:?}");
    }

    // Mitigation: a later bar entering the zone must set mitigated_at.
    #[test]
    fn mitigation_is_marked_when_zone_is_entered() {
        // gap top = bars[2].low = 103.5. Bar 3 stays strictly above, bar
        // 4 dips to touch.
        let bars = vec![
            bar(dec!(99), dec!(100), dec!(98), dec!(99)),
            bar(dec!(100), dec!(104), dec!(100), dec!(104)),
            bar(dec!(104), dec!(106), dec!(103.5), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(103), dec!(104), dec!(101), dec!(103)),
        ];
        let gaps = detect_fvg(&bars, dec!(2));
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].mitigated_at, Some(4));
    }

    // Overlapping same-side gaps at consecutive middle indices collapse.
    #[test]
    fn overlapping_same_side_gaps_merge() {
        // Two bullish FVGs at middle indices 1 and 2, overlapping zones.
        //   i=1: bottom=100, top=103 (imbalance between bars[0] and [2])
        //   i=2: bottom=101, top=104 (imbalance between bars[1] and [3])
        // Need bars set so both middles are green with the correct gaps.
        let bars = vec![
            bar(dec!(99), dec!(100), dec!(98), dec!(99)),
            bar(dec!(100), dec!(101), dec!(100), dec!(101)),
            bar(dec!(103), dec!(104), dec!(103), dec!(104)),
            bar(dec!(104), dec!(105), dec!(104), dec!(105)),
            bar(dec!(105), dec!(106), dec!(105), dec!(105)),
            bar(dec!(105), dec!(106), dec!(105), dec!(105)),
        ];
        // Middle 1: bars[0].high=100, bars[2].low=103. Imbalance 100→103.
        //   bars[1] is green (99→101). ✓
        // Middle 2: bars[1].high=101, bars[3].low=104. Imbalance 101→104.
        //   bars[2] is green (103→104). ✓
        let gaps = detect_fvg(&bars, dec!(2));
        assert_eq!(gaps.len(), 1, "want 1 merged gap, got {gaps:?}");
        assert_eq!(gaps[0].bottom, dec!(100));
        assert_eq!(gaps[0].top, dec!(104));
        assert_eq!(gaps[0].side, Side::Buy);
    }

    // Fixture round-trip: the three fixture files named in PHASE2.md.
    //
    // The positive fixture fires, the non-directional fixture does NOT
    // fire (SPEC §7's directional-middle requirement), and the mitigation
    // fixture marks mitigated_at.
    #[test]
    fn fixtures_round_trip() {
        let load = |name: &str| -> Vec<Candle> {
            let path = format!(
                "{}/../../tests/fixtures/{}",
                env!("CARGO_MANIFEST_DIR"),
                name
            );
            let json = std::fs::read_to_string(&path).expect("fixture missing");
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            serde_json::from_value(v["bars"].clone()).unwrap()
        };
        let valid = detect_fvg(&load("fvg_valid.json"), dec!(2));
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].side, Side::Buy);
        assert_eq!(valid[0].mitigated_at, None);

        let nd = detect_fvg(&load("fvg_nondirectional.json"), dec!(2));
        assert!(nd.is_empty(), "non-directional must not fire: {nd:?}");

        let mit = detect_fvg(&load("fvg_mitigated.json"), dec!(2));
        assert_eq!(mit.len(), 1);
        assert_eq!(mit[0].mitigated_at, Some(4));
    }

    #[test]
    fn too_few_bars_returns_empty() {
        assert!(detect_fvg(&[], dec!(1)).is_empty());
        let only_two = vec![
            bar(dec!(1), dec!(2), dec!(0), dec!(1)),
            bar(dec!(1), dec!(2), dec!(0), dec!(1)),
        ];
        assert!(detect_fvg(&only_two, dec!(1)).is_empty());
    }
}
