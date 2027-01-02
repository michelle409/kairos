//! SPEC §8 — order blocks.
//!
//! An order block is the last opposing candle immediately before an impulse.
//! Two independent definitions, both mandatory:
//!
//! - Definition A (swing-based): the last opposing candle between a swing
//!   and the candle that closed beyond it.
//! - Definition B (FVG-adjacent): the last opposing candle immediately
//!   before an FVG's impulse.
//!
//! A valid order block is one where the two definitions identify the same
//! candle, or candles within 1 bar of each other. The research found
//! OB-with-FVG returned +36.8R, OB-without-FVG −7.1R — the agreement
//! requirement is how that finding is enforced in code rather than by
//! convention.
//!
//! Do NOT score order blocks by volume. MT5 `volume` is tick count, not
//! traded volume (PHASE2 pitfall 8).

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::detectors::fvg::Fvg;
use crate::detectors::swing::{Swing, SwingKind};
use crate::model::Candle;
use crate::Side;

/// An order block: the last opposing candle before an impulse, confirmed
/// by BOTH the swing-based and FVG-adjacent definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderBlock {
    /// Index of the opposing candle itself.
    pub index: usize,
    /// Impulse direction. A bullish OB is the last RED candle before an
    /// up-impulse; a bearish OB is the last GREEN candle before a
    /// down-impulse. `side` names the impulse.
    pub side: Side,
    /// Top and bottom of the OB candle's body/wick — used as a zone for
    /// retest scoring. Top is the candle high, bottom is the candle low
    /// (the whole bar is the zone; using body alone misses wicks that get
    /// retested).
    pub top: Decimal,
    pub bottom: Decimal,
    /// The swing the OB precedes (Definition A).
    pub swing_index: usize,
    /// The FVG the OB precedes (Definition B).
    pub fvg_index: usize,
}

/// Detect order blocks (SPEC §8).
///
/// Both definitions must agree: the same candle, or within 1 bar of each
/// other. Returns OBs sorted by `index` ascending. Duplicates are merged
/// by collapsing adjacent same-side candidates to the one with an exact
/// swing/FVG match where possible.
#[must_use]
pub fn detect_order_blocks(bars: &[Candle], swings: &[Swing], fvgs: &[Fvg]) -> Vec<OrderBlock> {
    let a = definition_a(bars, swings);
    let b = definition_b(bars, fvgs);
    agreement(&a, &b, bars)
}

/// Definition A candidates — one per swing where a later bar closed beyond
/// the swing (the swing was "broken"). The OB is the most recent opposing
/// candle between the swing and the breakout close.
///
/// A swing high being broken upward is a BULL impulse, so the OB is a
/// red candle (the last opposing one). Mirror for swing lows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CandidateA {
    index: usize,
    side: Side,
    swing_index: usize,
}

fn definition_a(bars: &[Candle], swings: &[Swing]) -> Vec<CandidateA> {
    let mut out: Vec<CandidateA> = Vec::new();
    for s in swings {
        // Look for the first bar after the swing that closes beyond it.
        let break_side = match s.kind {
            SwingKind::High => Side::Buy, // broken upward → bull impulse
            SwingKind::Low => Side::Sell, // broken downward → bear impulse
        };
        let level = s.price;
        let mut break_idx: Option<usize> = None;
        for (j, b) in bars.iter().enumerate().skip(s.index + 1) {
            let broke = match break_side {
                Side::Buy => b.close > level,
                Side::Sell => b.close < level,
            };
            if broke {
                break_idx = Some(j);
                break;
            }
        }
        let Some(brk) = break_idx else { continue };

        // The OB is the most recent opposing candle in [s.index, brk-1].
        // The break candle itself is the impulse; exclude it. The swing
        // bar IS eligible — in classic ICT a reversal candle at the swing
        // top is the OB. "Opposing" a bull impulse = red (close < open).
        // A candle with close == open is indeterminate; exclude it.
        let start = s.index;
        let end = brk.saturating_sub(1);
        if start > end {
            continue;
        }
        let mut ob_idx: Option<usize> = None;
        for j in (start..=end).rev() {
            let c = &bars[j];
            let opposing = match break_side {
                Side::Buy => c.close < c.open,
                Side::Sell => c.close > c.open,
            };
            if opposing {
                ob_idx = Some(j);
                break;
            }
        }
        if let Some(i) = ob_idx {
            out.push(CandidateA {
                index: i,
                side: break_side,
                swing_index: s.index,
            });
        }
    }
    out
}

/// Definition B candidates — one per FVG. The impulse is the three-candle
/// move that forms the gap; the OB is the last opposing candle immediately
/// before it.
///
/// For a bullish FVG at middle `i`, the impulse consists of bars `i-1..=i+1`,
/// and the OB is the nearest earlier RED candle (search back from `i-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CandidateB {
    index: usize,
    side: Side,
    fvg_index: usize,
}

fn definition_b(bars: &[Candle], fvgs: &[Fvg]) -> Vec<CandidateB> {
    let mut out: Vec<CandidateB> = Vec::new();
    for f in fvgs {
        if f.index == 0 {
            continue;
        }
        // Scan backwards from just before the impulse for the last opposing
        // candle. Bound the search to avoid quadratic blowup on pathological
        // inputs; 20 bars is far beyond the FVG lookback window of value.
        let start = f.index.saturating_sub(1);
        let oldest = start.saturating_sub(20);
        let mut ob_idx: Option<usize> = None;
        for j in (oldest..=start).rev() {
            let c = &bars[j];
            let opposing = match f.side {
                Side::Buy => c.close < c.open,
                Side::Sell => c.close > c.open,
            };
            if opposing {
                ob_idx = Some(j);
                break;
            }
        }
        if let Some(i) = ob_idx {
            out.push(CandidateB {
                index: i,
                side: f.side,
                fvg_index: f.index,
            });
        }
    }
    out
}

/// Agreement filter: keep only candidates where an A and a B nominate the
/// same candle, or candles within 1 bar of each other, with matching sides.
fn agreement(a: &[CandidateA], b: &[CandidateB], bars: &[Candle]) -> Vec<OrderBlock> {
    let mut out: Vec<OrderBlock> = Vec::new();
    for ca in a {
        for cb in b {
            if ca.side != cb.side {
                continue;
            }
            let diff = ca.index.max(cb.index) - ca.index.min(cb.index);
            if diff > 1 {
                continue;
            }
            // When the two disagree by one bar, take A's candle — the swing
            // definition is the structural anchor; the FVG locates the
            // impulse's start which may land on a wick-only bar.
            let idx = ca.index;
            let c = &bars[idx];
            let ob = OrderBlock {
                index: idx,
                side: ca.side,
                top: c.high,
                bottom: c.low,
                swing_index: ca.swing_index,
                fvg_index: cb.fvg_index,
            };
            // Deduplicate: an OB appears once regardless of how many
            // swing/FVG pairs nominate it.
            if !out.iter().any(|o| o.index == ob.index && o.side == ob.side) {
                out.push(ob);
            }
        }
    }
    out.sort_by_key(|o| o.index);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;
    use std::fs;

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

    // A fixture where a bullish FVG is preceded by a clear red candle.
    // Indices by construction:
    //   0: neutral
    //   1: red OB           open 101, close 100
    //   2: impulse start   (prev of the FVG)
    //   3: gap middle      (green)
    //   4: gap next        (impulse)
    //   5..: later price stays above
    //
    // And there must also be a swing whose break occurs AFTER the OB.
    // We use a swing LOW before the OB that gets broken on the other side —
    // wait, no: for a bull impulse the swing is a HIGH that gets broken up.
    //
    // Simpler construction: put a swing HIGH at index 1 (the OB itself or
    // near it), broken up at index 4. The OB is the red candle at index 1.
    #[test]
    fn both_definitions_agree_fires() {
        // Indices:
        // 0 neutral low  (swing low candidate at some low below 100)
        // 1 RED candle high=103, low=100 -- the OB (red: open 102, close 100)
        // 2 base for gap: high=100.5, low=99 (green so it's not OB)
        //   wait: FVG middle must be index 3 with bars[2].high < bars[4].low.
        // Let's lay out 6 bars carefully:
        //   0: o=100, h=100.5, l=99, c=100.5 (green)       swing low at 1? no
        //   1: o=102, h=103,   l=101, c=100   RED — OB
        //   2: o=100, h=100.5, l=99,  c=100   red again  (prev of impulse)
        //   3: o=100, h=104,   l=100, c=104   GREEN — FVG middle
        //   4: o=104, h=106,   l=103, c=105              prev.high(2)=100.5, next.low(4)=103: gap 100.5→103
        //   5: o=105, h=106,   l=104, c=105              past-FVG stays high
        //
        // Hmm, we also need a swing at or near the OB whose break happens
        // later. A swing high would need to be the highest within lookback=3.
        // Index 1 has high=103. For lookback=3, the left window is 0..=-2
        // (empty), doesn't satisfy. Let's skip swing-based and just
        // hand-build the swings vec that the OB detector consumes.
        let bars = vec![
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100.5)),
            // RED OB — the last opposing candle before the up-impulse.
            bar(dec!(102), dec!(103), dec!(101), dec!(100)),
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100)),
            // FVG middle (strong green).
            bar(dec!(100), dec!(104), dec!(100), dec!(104)),
            bar(dec!(104), dec!(106), dec!(103), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
        ];

        // Hand-built swing: a high at index 1 broken up by close at index 4.
        let swings = vec![Swing {
            index: 1,
            price: dec!(103),
            kind: SwingKind::High,
        }];

        // The FVG: computed on this series with atr=2 (floor max(1.5, 1)=1.5;
        // gap = 103-100.5 = 2.5 ≥ 1.5).
        let fvgs = crate::detectors::fvg::detect_fvg(&bars, dec!(2));
        assert_eq!(fvgs.len(), 1, "expected one FVG: {fvgs:?}");
        assert_eq!(fvgs[0].side, Side::Buy);
        assert_eq!(fvgs[0].index, 3);

        let obs = detect_order_blocks(&bars, &swings, &fvgs);
        assert_eq!(obs.len(), 1, "got {obs:?}");
        assert_eq!(obs[0].index, 1);
        assert_eq!(obs[0].side, Side::Buy);
        assert_eq!(obs[0].top, dec!(103));
        assert_eq!(obs[0].bottom, dec!(101));
        assert_eq!(obs[0].swing_index, 1);
        assert_eq!(obs[0].fvg_index, 3);
    }

    // SPEC §8 — an OB with only the swing definition (no FVG) must NOT
    // fire. This is the coded enforcement of the research finding
    // (−7.1R without FVG).
    #[test]
    fn swing_only_does_not_fire() {
        // Same structure as above but rework bars so no FVG forms.
        // Remove the gap by lowering bar 4's low so bar[2].high (100.5) >=
        // bar[4].low. Impulse still goes up; just no imbalance.
        let bars = vec![
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100.5)),
            bar(dec!(102), dec!(103), dec!(101), dec!(100)),
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100)),
            // Middle still green but no gap forms: bar[4].low = 100 < bar[2].high 100.5.
            bar(dec!(100), dec!(103), dec!(100), dec!(103)),
            bar(dec!(103), dec!(106), dec!(100), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
        ];
        let swings = vec![Swing {
            index: 1,
            price: dec!(103),
            kind: SwingKind::High,
        }];
        let fvgs = crate::detectors::fvg::detect_fvg(&bars, dec!(2));
        assert!(
            fvgs.is_empty(),
            "construction should yield no FVG: {fvgs:?}"
        );
        let obs = detect_order_blocks(&bars, &swings, &fvgs);
        assert!(obs.is_empty(), "swing-only must not produce an OB: {obs:?}");
    }

    // An FVG without a matching swing-based candidate also must not fire.
    #[test]
    fn fvg_only_does_not_fire() {
        let bars = vec![
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100.5)),
            bar(dec!(102), dec!(103), dec!(101), dec!(100)),
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100)),
            bar(dec!(100), dec!(104), dec!(100), dec!(104)),
            bar(dec!(104), dec!(106), dec!(103), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
            bar(dec!(105), dec!(106), dec!(104), dec!(105)),
        ];
        // No swings at all — definition A produces nothing.
        let fvgs = crate::detectors::fvg::detect_fvg(&bars, dec!(2));
        assert_eq!(fvgs.len(), 1);
        let obs = detect_order_blocks(&bars, &[], &fvgs);
        assert!(obs.is_empty(), "FVG-only must not produce an OB: {obs:?}");
    }

    // A side mismatch — the swing would produce a bull OB, the FVG is
    // bearish — must not fire even if indices coincide.
    #[test]
    fn side_mismatch_does_not_fire() {
        let bars = vec![
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100.5)),
            bar(dec!(102), dec!(103), dec!(101), dec!(100)),
            bar(dec!(100), dec!(100.5), dec!(99), dec!(100)),
            bar(dec!(100), dec!(104), dec!(100), dec!(104)),
            bar(dec!(104), dec!(106), dec!(103), dec!(105)),
        ];
        let swings = vec![Swing {
            index: 1,
            price: dec!(103),
            kind: SwingKind::High,
        }];
        // Fake a bearish FVG at index 3.
        let fvgs = vec![Fvg {
            index: 3,
            top: dec!(104),
            bottom: dec!(100),
            side: Side::Sell,
            mitigated_at: None,
        }];
        let obs = detect_order_blocks(&bars, &swings, &fvgs);
        assert!(obs.is_empty(), "side mismatch must not fire: {obs:?}");
    }

    // Within-1-bar tolerance: A picks candle 2, B picks candle 3 — they're
    // adjacent, so the OB still fires.
    #[test]
    fn candidates_within_one_bar_agree() {
        // Construct so A resolves to index 2, B resolves to index 3.
        // A's OB is the LAST red candle before the break — make 2 red and
        // 3 red too? no, only the last red counts. Trick is B's search
        // starts at FVG.index - 1.
        //
        // Easier to test by calling agreement() on hand-built candidates.
        let bars = vec![
            bar(dec!(100), dec!(100), dec!(99), dec!(99.5)),
            bar(dec!(99.5), dec!(100), dec!(99), dec!(99.5)),
            bar(dec!(101), dec!(101.5), dec!(100), dec!(100)), // A picks this
            bar(dec!(100), dec!(101), dec!(99.5), dec!(99.5)), // B picks this
            bar(dec!(99.5), dec!(104), dec!(99), dec!(104)),
        ];
        let a = vec![CandidateA {
            index: 2,
            side: Side::Buy,
            swing_index: 2,
        }];
        let b = vec![CandidateB {
            index: 3,
            side: Side::Buy,
            fvg_index: 4,
        }];
        let obs = agreement(&a, &b, &bars);
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].index, 2, "takes A's index on disagreement-within-1");
    }

    // More-than-1-bar disagreement rejects.
    #[test]
    fn candidates_two_bars_apart_disagree() {
        let bars = vec![bar(dec!(0), dec!(0), dec!(0), dec!(0)); 10];
        let a = vec![CandidateA {
            index: 2,
            side: Side::Buy,
            swing_index: 2,
        }];
        let b = vec![CandidateB {
            index: 4,
            side: Side::Buy,
            fvg_index: 5,
        }];
        assert!(agreement(&a, &b, &bars).is_empty());
    }

    // Fixtures the PHASE2 plan calls out: ob_with_fvg.json fires,
    // ob_without_fvg.json does not.
    #[test]
    fn fixtures_round_trip() {
        let load = |name: &str| -> serde_json::Value {
            let path = format!(
                "{}/../../tests/fixtures/{}",
                env!("CARGO_MANIFEST_DIR"),
                name
            );
            let s = fs::read_to_string(&path).expect("fixture missing");
            serde_json::from_str(&s).unwrap()
        };

        let doc = load("ob_with_fvg.json");
        let bars: Vec<Candle> = serde_json::from_value(doc["bars"].clone()).unwrap();
        let swings: Vec<Swing> = serde_json::from_value(doc["swings"].clone()).unwrap();
        let atr = Decimal::from_str_exact(doc["atr"].as_str().unwrap()).unwrap();
        let fvgs = crate::detectors::fvg::detect_fvg(&bars, atr);
        let obs = detect_order_blocks(&bars, &swings, &fvgs);
        assert!(!obs.is_empty(), "ob_with_fvg must produce an OB: {obs:?}");
        assert_eq!(obs[0].side, Side::Buy);

        let doc = load("ob_without_fvg.json");
        let bars: Vec<Candle> = serde_json::from_value(doc["bars"].clone()).unwrap();
        let swings: Vec<Swing> = serde_json::from_value(doc["swings"].clone()).unwrap();
        let atr = Decimal::from_str_exact(doc["atr"].as_str().unwrap()).unwrap();
        let fvgs = crate::detectors::fvg::detect_fvg(&bars, atr);
        let obs = detect_order_blocks(&bars, &swings, &fvgs);
        assert!(
            obs.is_empty(),
            "ob_without_fvg must NOT produce an OB: {obs:?}"
        );
    }
}
