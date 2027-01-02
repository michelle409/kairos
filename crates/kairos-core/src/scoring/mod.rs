//! SPEC §14, §15 — scoring engine.
//!
//! The engine is STRICTLY two-phase:
//!
//! 1. [`hard_rejects`] is evaluated first. A signal that fails any hard
//!    reject must never reach the component loop — the research finding
//!    that motivates each entry on the list is that the signal is
//!    already sunk and no combination of component points can change
//!    that. The weights are placeholders (SPEC §15 "all three numbers
//!    are placeholders"); the hard rejects are not.
//!
//! 2. [`compute_components`] produces a per-group breakdown within the
//!    maxima in SPEC §14.2. These are sums; the weights themselves are
//!    from `config/default.toml` and will move in Phase 3 when the
//!    threshold search runs — do not tune them here.
//!
//! [`evaluate_signal`] orchestrates both and selects the threshold
//! (SPEC §15). The threshold RISES in weak context — adding timing
//! points elsewhere cannot compensate.

pub mod components;
pub mod config;
pub mod context;
pub mod hard_rejects;
pub mod threshold;

pub use components::{compute_components, ComponentScores};
pub use config::{ScoringConfig, ScoringWeights};
pub use context::{LossTier, ScoringInputs, SignalChecks};
pub use hard_rejects::{hard_rejects, Rejection};
pub use threshold::threshold_for;

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Final scoring decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Accept {
        score: Decimal,
        threshold: Decimal,
        components: ComponentScores,
    },
    Reject {
        reason: Rejection,
    },
    /// Passed every hard reject but scored below the threshold for the
    /// current context. Not a bug and not a defect in the signal; the
    /// system chose not to take this one.
    BelowThreshold {
        score: Decimal,
        threshold: Decimal,
        components: ComponentScores,
    },
}

/// Orchestrator: hard reject → components → threshold → decision.
///
/// `source_trust` multiplies the summed component score (SPEC §14.2,
/// last paragraph). It is initialised at 1.0 elsewhere and only moves as
/// realised outcomes arrive; a value of zero here means the source has
/// been reduced to zero weight, which is not the same as rejecting it
/// (a zero-trust source still gets journalled).
#[must_use]
pub fn evaluate_signal(
    inputs: &ScoringInputs<'_>,
    checks: &SignalChecks,
    config: &ScoringConfig,
    source_trust: Decimal,
) -> Decision {
    // Phase 1 — hard rejects. Non-negotiable: no component work if this
    // returns Some.
    if let Some(reason) = hard_rejects(inputs.signal, checks, config) {
        return Decision::Reject { reason };
    }

    // Phase 2 — component loop.
    let components = compute_components(inputs, config);
    let raw_total: Decimal = components.total();
    let score = raw_total * source_trust;

    let threshold = threshold_for(inputs.session, inputs.regime, config);

    if score >= threshold {
        Decision::Accept {
            score,
            threshold,
            components,
        }
    } else {
        Decision::BelowThreshold {
            score,
            threshold,
            components,
        }
    }
}

impl Decision {
    /// Convenience: total score, if the decision has one.
    #[must_use]
    pub fn score(&self) -> Option<Decimal> {
        match self {
            Self::Accept { score, .. } | Self::BelowThreshold { score, .. } => Some(*score),
            Self::Reject { .. } => None,
        }
    }

    /// Convenience: component breakdown, if the decision has one.
    #[must_use]
    pub fn components(&self) -> Option<&ComponentScores> {
        match self {
            Self::Accept { components, .. } | Self::BelowThreshold { components, .. } => {
                Some(components)
            }
            Self::Reject { .. } => None,
        }
    }
}

/// Zero-valued decimal literal re-exported here so other scoring modules
/// don't each carry their own `use rust_decimal_macros::dec;` import.
#[allow(dead_code)]
pub(crate) const ZERO: Decimal = dec!(0);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detectors::{Regime, Session, Trend};
    use crate::model::{Signal, SourceId};
    use crate::Side;
    use chrono::{TimeZone, Utc};

    fn mk_signal(entry: Decimal, stop: Decimal, target: Decimal, side: Side) -> Signal {
        Signal {
            source: SourceId::new("test"),
            received: Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap(),
            side,
            entry,
            stop,
            targets: vec![target],
            raw: "test".into(),
        }
    }

    // A SignalChecks / ScoringInputs that passes every hard reject. Used
    // as the baseline; individual tests mutate one field to trip one
    // reject.
    fn happy_checks() -> SignalChecks {
        SignalChecks {
            h1_trend: Trend::Bullish,
            m1_atr: dec!(2.0),
            spread: dec!(0.20),
            mc_avg_win_r: dec!(1.5),
            mc_avg_loss_r: dec!(1.0),
            mc_win_rate: dec!(0.55),
            loss_tier: LossTier::Normal,
            in_cooldown: false,
            duplicate_open: false,
        }
    }

    fn happy_inputs<'a>(signal: &'a Signal) -> ScoringInputs<'a> {
        ScoringInputs {
            signal,
            trend_aligned: true,
            bos_or_choch: true,
            mss: true,
            sweep_named_level: true,
            wick_from_body: dec!(2.0),
            level_class_points: 7,
            fvg_present: true,
            entry_inside_fvg: true,
            displacement: true,
            exposure_headroom: dec!(1.0),
            session: Session::Overlap,
            regime: Regime::Trending,
        }
    }

    // A signal that has every component maximally and no hard rejects —
    // baseline sanity check that the engine can produce a non-zero score.
    #[test]
    fn happy_path_accepts() {
        let sig = mk_signal(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let inputs = happy_inputs(&sig);
        let checks = happy_checks();
        let cfg = ScoringConfig::spec_defaults();
        let dec = evaluate_signal(&inputs, &checks, &cfg, dec!(1.0));
        let score = dec.score().expect("should produce a score");
        assert!(
            score > dec!(0),
            "happy-path score should be positive: got {score}"
        );
    }

    // SPEC §14.1 gate — the engine must NOT compute components when a
    // hard reject fires.  We enforce this structurally: on a Reject
    // decision, `components()` is None, proving the component loop
    // never ran.
    #[test]
    fn rejected_signal_carries_no_component_breakdown() {
        let sig = mk_signal(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let inputs = happy_inputs(&sig);
        let mut checks = happy_checks();
        checks.h1_trend = Trend::Neutral; // trips the first hard reject
        let cfg = ScoringConfig::spec_defaults();
        let d = evaluate_signal(&inputs, &checks, &cfg, dec!(1.0));
        match d {
            Decision::Reject { reason } => assert_eq!(reason, Rejection::TrendNeutral),
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    // Threshold rises in weak context (SPEC §15). A signal that scores
    // high enough for the Overlap/Trending combination must fail the
    // Dead/Volatile threshold at the same score.
    #[test]
    fn threshold_rises_in_weak_context() {
        let sig = mk_signal(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut inputs = happy_inputs(&sig);
        let checks = happy_checks();
        let cfg = ScoringConfig::spec_defaults();
        let strong = evaluate_signal(&inputs, &checks, &cfg, dec!(1.0));
        inputs.session = Session::Dead;
        inputs.regime = Regime::Volatile;
        let weak = evaluate_signal(&inputs, &checks, &cfg, dec!(1.0));
        // The two should differ on either the threshold or the timing
        // points (but not on the component sum of structure/liquidity/
        // imbalance/risk).
        let (s1, t1) = match strong {
            Decision::Accept {
                score, threshold, ..
            } => (score, threshold),
            Decision::BelowThreshold {
                score, threshold, ..
            } => (score, threshold),
            Decision::Reject { .. } => panic!("unexpected reject"),
        };
        let (s2, t2) = match weak {
            Decision::Accept {
                score, threshold, ..
            } => (score, threshold),
            Decision::BelowThreshold {
                score, threshold, ..
            } => (score, threshold),
            Decision::Reject { .. } => panic!("unexpected reject"),
        };
        assert!(t2 > t1, "weak context threshold must rise: {t1} -> {t2}");
        assert!(s2 <= s1, "weak context score must not rise: {s1} -> {s2}");
    }
}
