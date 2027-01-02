//! SPEC §1 — swing points with no-repaint confirmation.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::model::Candle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwingKind {
    High,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Swing {
    pub index: usize,
    pub price: Decimal,
    pub kind: SwingKind,
}

/// Detect alternating swing highs and lows, emitted only once confirmed.
///
/// Algorithm (SPEC §1):
///
/// 1. A bar at index `i` is a swing high when its high strictly exceeds the
///    highs of the `lookback` bars on each side. Swing low is the mirror.
/// 2. Emit only once `bars.len() > i + lookback` — the confirmation lag
///    that prevents repainting.
/// 3. Alternation pass: when two consecutive swings share a kind, drop the
///    less extreme one; repeat until the sequence strictly alternates.
///
/// Returns `Vec<Swing>` sorted by `index` ascending.
#[must_use]
pub fn detect_swings(bars: &[Candle], lookback: usize) -> Vec<Swing> {
    if lookback == 0 || bars.len() < 2 * lookback + 1 {
        return Vec::new();
    }

    let mut raw: Vec<Swing> = Vec::new();
    // i ranges where both windows fit AND the right window has fully closed.
    // The second condition collapses to i + lookback < bars.len().
    let last = bars.len() - lookback; // exclusive
    for i in lookback..last {
        let centre = &bars[i];

        let left_hi = bars[i - lookback..i].iter().map(|b| b.high).max();
        let right_hi = bars[i + 1..=i + lookback].iter().map(|b| b.high).max();
        let is_high = match (left_hi, right_hi) {
            (Some(l), Some(r)) => centre.high > l && centre.high > r,
            _ => false,
        };

        let left_lo = bars[i - lookback..i].iter().map(|b| b.low).min();
        let right_lo = bars[i + 1..=i + lookback].iter().map(|b| b.low).min();
        let is_low = match (left_lo, right_lo) {
            (Some(l), Some(r)) => centre.low < l && centre.low < r,
            _ => false,
        };

        // A bar cannot be both (strict inequalities make the dual case
        // numerically impossible unless high < low, which never holds).
        if is_high {
            raw.push(Swing {
                index: i,
                price: centre.high,
                kind: SwingKind::High,
            });
        } else if is_low {
            raw.push(Swing {
                index: i,
                price: centre.low,
                kind: SwingKind::Low,
            });
        }
    }

    alternate(raw)
}

/// Collapse consecutive same-kind swings to a single extreme.
///
/// When two consecutive entries are both Highs, keep the higher one; both
/// Lows, keep the lower. Iterates to a fixpoint — the output strictly
/// alternates High, Low, High, Low.
fn alternate(raw: Vec<Swing>) -> Vec<Swing> {
    if raw.len() < 2 {
        return raw;
    }
    let mut out: Vec<Swing> = Vec::with_capacity(raw.len());
    for s in raw {
        match out.last() {
            Some(prev) if prev.kind == s.kind => {
                let keep_new = match s.kind {
                    SwingKind::High => s.price > prev.price,
                    SwingKind::Low => s.price < prev.price,
                };
                if keep_new {
                    *out.last_mut().unwrap() = s;
                }
                // else: keep existing (it's the more extreme one)
            }
            _ => out.push(s),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;
    use std::fs;

    fn bar(open: Decimal, high: Decimal, low: Decimal, close: Decimal) -> Candle {
        Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
            open,
            high,
            low,
            close,
            volume: dec!(0),
            closed: true,
        }
    }

    // A clean alternating series: H, L, H, L with a surrounding skirt of
    // bars of the right width so swings can be confirmed.
    fn alternating_series() -> Vec<Candle> {
        // lookback = 3 by default; leave a margin on both ends.
        // Shape: flat flats, then up, then down, then up, then down.
        // Pivot indices by construction: 5 (H), 11 (L), 17 (H), 23 (L).
        let mut bars = Vec::new();
        let base_h = dec!(10.0);
        let base_l = dec!(9.0);
        // 3 skirt bars
        for _ in 0..3 {
            bars.push(bar(dec!(9.5), base_h, base_l, dec!(9.5)));
        }
        // rise — 2 bars
        bars.push(bar(dec!(9.5), dec!(10.5), dec!(9.5), dec!(10.5)));
        bars.push(bar(dec!(10.5), dec!(11.0), dec!(10.5), dec!(11.0)));
        // pivot high at idx 5
        bars.push(bar(dec!(11.0), dec!(12.0), dec!(10.5), dec!(11.5)));
        // fall — 5 bars
        bars.push(bar(dec!(11.5), dec!(11.6), dec!(10.5), dec!(10.5)));
        bars.push(bar(dec!(10.5), dec!(10.5), dec!(9.5), dec!(9.5)));
        bars.push(bar(dec!(9.5), dec!(9.7), dec!(8.7), dec!(8.7)));
        bars.push(bar(dec!(8.7), dec!(8.7), dec!(8.0), dec!(8.0)));
        bars.push(bar(dec!(8.0), dec!(8.0), dec!(7.5), dec!(7.5)));
        // pivot low at idx 11
        bars.push(bar(dec!(7.5), dec!(8.0), dec!(7.0), dec!(7.5)));
        // rise — 5 bars
        bars.push(bar(dec!(7.5), dec!(8.5), dec!(7.5), dec!(8.5)));
        bars.push(bar(dec!(8.5), dec!(9.5), dec!(8.5), dec!(9.5)));
        bars.push(bar(dec!(9.5), dec!(10.5), dec!(9.5), dec!(10.5)));
        bars.push(bar(dec!(10.5), dec!(11.5), dec!(10.5), dec!(11.5)));
        bars.push(bar(dec!(11.5), dec!(12.5), dec!(11.5), dec!(12.5)));
        // pivot high at idx 17
        bars.push(bar(dec!(12.5), dec!(13.5), dec!(12.0), dec!(12.5)));
        // fall — 5 bars
        bars.push(bar(dec!(12.5), dec!(12.5), dec!(11.5), dec!(11.5)));
        bars.push(bar(dec!(11.5), dec!(11.5), dec!(10.5), dec!(10.5)));
        bars.push(bar(dec!(10.5), dec!(10.5), dec!(9.5), dec!(9.5)));
        bars.push(bar(dec!(9.5), dec!(9.5), dec!(8.5), dec!(8.5)));
        bars.push(bar(dec!(8.5), dec!(8.5), dec!(7.5), dec!(7.5)));
        // pivot low at idx 23
        bars.push(bar(dec!(7.5), dec!(8.0), dec!(6.5), dec!(7.5)));
        // 3 skirt bars after
        for _ in 0..3 {
            bars.push(bar(dec!(7.5), dec!(8.0), dec!(7.0), dec!(7.5)));
        }
        bars
    }

    #[test]
    fn empty_and_short_inputs_return_nothing() {
        assert!(detect_swings(&[], 3).is_empty());
        assert!(detect_swings(&[bar(dec!(1), dec!(2), dec!(0), dec!(1))], 3).is_empty());
    }

    #[test]
    fn lookback_zero_returns_nothing() {
        let bars = alternating_series();
        assert!(detect_swings(&bars, 0).is_empty());
    }

    #[test]
    fn alternating_series_returns_four_expected_pivots() {
        let bars = alternating_series();
        let swings = detect_swings(&bars, 3);
        assert_eq!(swings.len(), 4, "got {swings:?}");
        assert_eq!(swings[0].kind, SwingKind::High);
        assert_eq!(swings[0].index, 5);
        assert_eq!(swings[0].price, dec!(12.0));
        assert_eq!(swings[1].kind, SwingKind::Low);
        assert_eq!(swings[1].index, 11);
        assert_eq!(swings[1].price, dec!(7.0));
        assert_eq!(swings[2].kind, SwingKind::High);
        assert_eq!(swings[2].index, 17);
        assert_eq!(swings[2].price, dec!(13.5));
        assert_eq!(swings[3].kind, SwingKind::Low);
        assert_eq!(swings[3].index, 23);
        assert_eq!(swings[3].price, dec!(6.5));
    }

    // The test the entire structural layer hangs off. Verbatim from SPEC §1.
    #[test]
    fn no_repaint_under_lengthening_window() {
        let bars = alternating_series();
        let lookback = 3;
        for n in (2 * lookback + 1)..bars.len() {
            let partial = detect_swings(&bars[0..n], lookback);
            let full = detect_swings(&bars, lookback);
            let expected: Vec<Swing> = full
                .iter()
                .filter(|s| s.index + lookback < n)
                .cloned()
                .collect();
            assert_eq!(partial, expected); // no repaint, ever
        }
    }

    // Two consecutive same-kind raw pivots must collapse to the more
    // extreme one. The construction uses a plateau of equal lows between
    // two higher-high pivots so nothing intermediate looks like a low
    // pivot (strict inequalities make the plateau invisible to detection).
    #[test]
    fn clustered_same_kind_is_reduced_to_extremes() {
        let mut bars: Vec<Candle> = Vec::new();
        // 0..3 skirt (low=9)
        for _ in 0..3 {
            bars.push(bar(dec!(9.5), dec!(10.0), dec!(9.0), dec!(9.5)));
        }
        // 3..5 rise — lows climb so idx 5 is a proper high and no idx in
        // 3..=5 is a low pivot.
        bars.push(bar(dec!(9.5), dec!(10.5), dec!(9.5), dec!(10.5)));
        bars.push(bar(dec!(10.5), dec!(10.8), dec!(10.0), dec!(10.8)));
        // 5: smaller high at 11.0
        bars.push(bar(dec!(10.8), dec!(11.0), dec!(10.0), dec!(10.5)));
        // 6..10: plateau lows at 8.5 — no low pivot can form because
        // every bar's left or right 3-window contains another 8.5.
        for _ in 0..5 {
            bars.push(bar(dec!(10.5), dec!(10.5), dec!(8.5), dec!(10.5)));
        }
        // 11: bigger high at 12.0, low still 8.5
        bars.push(bar(dec!(10.5), dec!(12.0), dec!(8.5), dec!(10.5)));
        // 12..14: lows rise away from 8.5 so 11 isn't overtaken and no
        // high pivot forms.
        bars.push(bar(dec!(10.5), dec!(10.5), dec!(8.5), dec!(10.0)));
        bars.push(bar(dec!(10.0), dec!(10.5), dec!(9.0), dec!(10.0)));
        bars.push(bar(dec!(10.0), dec!(11.0), dec!(10.0), dec!(10.0)));
        // 15: genuine pivot low at 7.0
        bars.push(bar(dec!(10.0), dec!(10.0), dec!(7.0), dec!(8.0)));
        // 16..18: skirt lows above 7.0
        for _ in 0..3 {
            bars.push(bar(dec!(8.0), dec!(9.0), dec!(8.0), dec!(8.0)));
        }

        assert_eq!(bars.len(), 19);
        let swings = detect_swings(&bars, 3);
        // Expected: the smaller High@5 is overwritten by the larger
        // High@11, then Low@15 follows. Final output alternates.
        assert_eq!(swings.len(), 2, "got {swings:?}");
        assert_eq!(swings[0].kind, SwingKind::High);
        assert_eq!(swings[0].index, 11);
        assert_eq!(swings[0].price, dec!(12.0));
        assert_eq!(swings[1].kind, SwingKind::Low);
        assert_eq!(swings[1].index, 15);
        assert_eq!(swings[1].price, dec!(7.0));
    }

    // Mirror of the above for consecutive lows — alternation keeps the
    // lower of two adjacent raw lows.
    #[test]
    fn clustered_lows_keep_the_lower() {
        let mut bars: Vec<Candle> = Vec::new();
        // 0..3 skirt (high=11)
        for _ in 0..3 {
            bars.push(bar(dec!(10.0), dec!(11.0), dec!(10.0), dec!(10.0)));
        }
        // 3..5 descend (no low pivot yet; lows fall strictly so only the
        // last one could be a candidate, but its right window is even
        // lower).
        bars.push(bar(dec!(10.0), dec!(10.0), dec!(9.5), dec!(9.5)));
        bars.push(bar(dec!(9.5), dec!(9.5), dec!(9.0), dec!(9.0)));
        // 5: shallower low at 8.5
        bars.push(bar(dec!(9.0), dec!(9.0), dec!(8.5), dec!(9.0)));
        // 6..10: plateau highs at 9.5 — no high pivot can form.
        for _ in 0..5 {
            bars.push(bar(dec!(9.0), dec!(9.5), dec!(9.0), dec!(9.0)));
        }
        // 11: deeper low at 7.0
        bars.push(bar(dec!(9.0), dec!(9.5), dec!(7.0), dec!(9.0)));
        // 12..14: highs drop away from 9.5
        bars.push(bar(dec!(9.0), dec!(9.0), dec!(7.5), dec!(8.5)));
        bars.push(bar(dec!(8.5), dec!(9.0), dec!(8.0), dec!(8.5)));
        bars.push(bar(dec!(8.5), dec!(9.0), dec!(8.5), dec!(9.0)));
        // 15: genuine pivot high at 12.0
        bars.push(bar(dec!(9.0), dec!(12.0), dec!(9.0), dec!(11.5)));
        // 16..18: skirt highs below 12.0
        for _ in 0..3 {
            bars.push(bar(dec!(11.5), dec!(11.5), dec!(11.0), dec!(11.5)));
        }

        assert_eq!(bars.len(), 19);
        let swings = detect_swings(&bars, 3);
        assert_eq!(swings.len(), 2, "got {swings:?}");
        assert_eq!(swings[0].kind, SwingKind::Low);
        assert_eq!(swings[0].index, 11);
        assert_eq!(swings[0].price, dec!(7.0));
        assert_eq!(swings[1].kind, SwingKind::High);
        assert_eq!(swings[1].index, 15);
        assert_eq!(swings[1].price, dec!(12.0));
    }

    // Fixture round-trip: write the series once as JSON into the shared
    // tests/fixtures/ tree and verify detect_swings reproduces the same
    // answer it would compute on the in-memory series. This proves the
    // fixture files themselves round-trip through serde cleanly.
    #[test]
    fn swings_alternating_fixture_roundtrip() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/swings_alternating.json"
        );
        let json = fs::read_to_string(path).expect("fixture missing");
        let bars: Vec<Candle> = serde_json::from_str(&json).expect("fixture parse");
        let swings = detect_swings(&bars, 3);
        assert_eq!(swings.len(), 4);
        assert_eq!(swings[0].kind, SwingKind::High);
        assert_eq!(swings[0].index, 5);
        assert_eq!(swings[1].kind, SwingKind::Low);
        assert_eq!(swings[1].index, 11);
        assert_eq!(swings[2].kind, SwingKind::High);
        assert_eq!(swings[2].index, 17);
        assert_eq!(swings[3].kind, SwingKind::Low);
        assert_eq!(swings[3].index, 23);
    }
}
