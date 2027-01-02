//! SPEC §14.2 — component scoring.
//!
//! Five groups with SPEC-fixed maxima. The internal splits (`trend
//! alignment 12, BOS/CHoCH 10, MSS 8`, etc.) are placeholders; the
//! total-per-group is the spec commitment.
//!
//! Each group is a saturating sum — a condition contributing 12 can't
//! push the group above its maximum when other conditions also fire.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use super::config::ScoringConfig;
use super::context::ScoringInputs;
use crate::detectors::Session;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentScores {
    pub structure: u32,
    pub liquidity: u32,
    pub imbalance: u32,
    pub risk_context: u32,
    pub timing: u32,
}

impl ComponentScores {
    #[must_use]
    pub fn total(&self) -> Decimal {
        Decimal::from(
            self.structure + self.liquidity + self.imbalance + self.risk_context + self.timing,
        )
    }
}

/// Compute per-group scores from the distilled inputs.
///
/// Internal splits per SPEC §14.2:
/// - Structure (30): trend alignment 12, BOS/CHoCH 10, MSS 8.
/// - Liquidity (25): sweep named level 12, wick quality 0-6, level class 0-7.
/// - Imbalance (20): FVG present 8, entry inside FVG 7, displacement 5.
/// - Risk context (15): R:R 0-6, ATR sanity 0-4, spread 0-3, exposure 0-2.
/// - Timing (10): SPEC §11 session table.
#[must_use]
pub fn compute_components(inputs: &ScoringInputs<'_>, config: &ScoringConfig) -> ComponentScores {
    let w = &config.weights;

    let mut structure = 0u32;
    if inputs.trend_aligned {
        structure += 12;
    }
    if inputs.bos_or_choch {
        structure += 10;
    }
    if inputs.mss {
        structure += 8;
    }
    structure = structure.min(w.structure);

    let mut liquidity = 0u32;
    if inputs.sweep_named_level {
        liquidity += 12;
    }
    liquidity += wick_quality_points(inputs.wick_from_body);
    liquidity += inputs.level_class_points.min(7);
    liquidity = liquidity.min(w.liquidity);

    let mut imbalance = 0u32;
    if inputs.fvg_present {
        imbalance += 8;
    }
    if inputs.entry_inside_fvg {
        imbalance += 7;
    }
    if inputs.displacement {
        imbalance += 5;
    }
    imbalance = imbalance.min(w.imbalance);

    // Risk-context sub-scores. The raw values that feed these live in
    // SignalChecks, but scoring only sees the hard-reject-passed facts
    // (the gate already enforced acceptable R:R, ATR, spread). Here we
    // award the category's points based on how COMFORTABLE the margins
    // are, not whether they pass.
    let risk_context = compute_risk_context(inputs, config).min(w.risk_context);

    let timing = session_points(inputs.session).min(w.timing);

    ComponentScores {
        structure,
        liquidity,
        imbalance,
        risk_context,
        timing,
    }
}

fn wick_quality_points(wick_from_body: Decimal) -> u32 {
    // 0..=6 points. 0 at 0 USD, saturates to 6 at >= 3 USD. The wick
    // floor in SPEC §6.3 is max(1.00, 0.30*ATR) — 1.00 is the minimum to
    // register a sweep at all, so 1.00 already earns 2 points and the
    // scale is linear up to 3.00.
    if wick_from_body <= dec!(0) {
        0
    } else if wick_from_body >= dec!(3) {
        6
    } else {
        // Linear interp in [0, 3] → [0, 6]. 0.5 USD = 1 pt, 1.0 USD = 2,
        // 1.5 = 3, 2.0 = 4, 2.5 = 5, 3.0 = 6.
        let scaled = (wick_from_body * dec!(2)).trunc();
        u32::try_from(scaled.mantissa()).unwrap_or(0).min(6)
    }
}

fn compute_risk_context(inputs: &ScoringInputs<'_>, _config: &ScoringConfig) -> u32 {
    // R:R 0-6: award 6 at ratio >= 2.0, linear down to 0 at 1.2.
    let stop_distance = (inputs.signal.entry - inputs.signal.stop).abs();
    let rr_points = match inputs.signal.targets.first() {
        Some(tp) if stop_distance > dec!(0) => {
            let rr = (*tp - inputs.signal.entry).abs() / stop_distance;
            if rr >= dec!(2.0) {
                6
            } else if rr <= dec!(1.2) {
                0
            } else {
                // Linear in [1.2, 2.0] → [0, 6]. scale = (rr - 1.2) / 0.8 * 6.
                let s = (rr - dec!(1.2)) * dec!(6) / dec!(0.8);
                u32::try_from(s.trunc().mantissa()).unwrap_or(0).min(6)
            }
        }
        _ => 0,
    };

    // ATR sanity 0-4: flat 4 points if present (the hard reject ensures
    // it's above the floor). A richer model lives in Phase 3's tuning.
    let atr_points = 4u32;

    // Spread 0-3: 3 at 0 USD, 0 at the hard-reject ceiling.
    let spread_points = 3u32; // placeholder; real tuning in Phase 3

    // Exposure 0-2: 2 when headroom >= 1 lot-equivalent, 0 when zero.
    let exposure_points = if inputs.exposure_headroom > dec!(0) {
        2
    } else {
        0
    };

    rr_points + atr_points + spread_points + exposure_points
}

fn session_points(session: Session) -> u32 {
    session.score()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detectors::{Regime, Session};
    use crate::model::{Signal, SourceId};
    use crate::Side;
    use chrono::{TimeZone, Utc};

    fn sig() -> Signal {
        Signal {
            source: SourceId::new("test"),
            received: Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap(),
            side: Side::Buy,
            entry: dec!(3677),
            stop: dec!(3670),
            targets: vec![dec!(3695)],
            raw: "test".into(),
        }
    }

    fn all_true<'a>(signal: &'a Signal) -> ScoringInputs<'a> {
        ScoringInputs {
            signal,
            trend_aligned: true,
            bos_or_choch: true,
            mss: true,
            sweep_named_level: true,
            wick_from_body: dec!(3),
            level_class_points: 7,
            fvg_present: true,
            entry_inside_fvg: true,
            displacement: true,
            exposure_headroom: dec!(5),
            session: Session::Overlap,
            regime: Regime::Trending,
        }
    }

    // Every condition maximal → every group at its ceiling.
    #[test]
    fn full_stack_caps_at_group_maxima() {
        let s = sig();
        let i = all_true(&s);
        let c = compute_components(&i, &ScoringConfig::spec_defaults());
        assert_eq!(c.structure, 30);
        assert_eq!(c.liquidity, 25);
        assert_eq!(c.imbalance, 20);
        assert_eq!(c.risk_context, 15);
        assert_eq!(c.timing, 10);
        assert_eq!(c.total(), dec!(100));
    }

    // Every condition false → structure/liquidity/imbalance/timing all
    // zero. Risk-context retains the static ATR+spread placeholders for
    // a signal that cleared the hard rejects (4 + 3 = 7) plus whatever
    // R:R bucket the signal falls in.
    #[test]
    fn empty_signal_scores_zero_where_applicable() {
        let mut s = sig();
        s.targets.clear(); // zero R:R points
        let i = ScoringInputs {
            signal: &s,
            trend_aligned: false,
            bos_or_choch: false,
            mss: false,
            sweep_named_level: false,
            wick_from_body: dec!(0),
            level_class_points: 0,
            fvg_present: false,
            entry_inside_fvg: false,
            displacement: false,
            exposure_headroom: dec!(0),
            session: Session::Dead,
            regime: Regime::Ranging,
        };
        let c = compute_components(&i, &ScoringConfig::spec_defaults());
        assert_eq!(c.structure, 0);
        assert_eq!(c.liquidity, 0);
        assert_eq!(c.imbalance, 0);
        assert_eq!(c.risk_context, 7);
        assert_eq!(c.timing, 0);
    }

    // The group caps — structure sub-scores add to 30 exactly when all
    // fire; reducing one below max must not change the cap.
    #[test]
    fn structure_group_sums_to_maximum() {
        let s = sig();
        let i = ScoringInputs {
            trend_aligned: true,
            bos_or_choch: true,
            mss: true,
            ..all_true(&s)
        };
        let c = compute_components(&i, &ScoringConfig::spec_defaults());
        assert_eq!(c.structure, 30);
    }

    #[test]
    fn wick_quality_linear_buckets() {
        assert_eq!(wick_quality_points(dec!(0)), 0);
        assert_eq!(wick_quality_points(dec!(0.5)), 1);
        assert_eq!(wick_quality_points(dec!(1.0)), 2);
        assert_eq!(wick_quality_points(dec!(1.5)), 3);
        assert_eq!(wick_quality_points(dec!(2.0)), 4);
        assert_eq!(wick_quality_points(dec!(3.0)), 6);
        assert_eq!(wick_quality_points(dec!(5.0)), 6); // saturates
    }

    // SPEC §11 session scores flow through.
    #[test]
    fn timing_points_match_session_table() {
        let s = sig();
        for (session, expected) in [
            (Session::Overlap, 10),
            (Session::London, 9),
            (Session::NyAm, 8),
            (Session::Asian, 2),
            (Session::NyPm, 2),
            (Session::Dead, 0),
        ] {
            let mut i = all_true(&s);
            i.session = session;
            let c = compute_components(&i, &ScoringConfig::spec_defaults());
            assert_eq!(c.timing, expected, "session {session:?}");
        }
    }
}
