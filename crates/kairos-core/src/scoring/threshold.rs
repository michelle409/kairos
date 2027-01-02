//! SPEC §15 — threshold selection.
//!
//! > killzone + clean regime     65
//! > outside killzone            75
//! > poor regime or thin book    80
//!
//! The threshold RISES in weak context — adding timing points elsewhere
//! cannot compensate. The numbers are placeholders until Phase 3's
//! threshold search runs.

use rust_decimal::Decimal;

use super::config::ScoringConfig;
use crate::detectors::{Regime, Session};

/// The score threshold for the current context.
#[must_use]
pub fn threshold_for(session: Session, regime: Regime, config: &ScoringConfig) -> Decimal {
    let killzone = matches!(session, Session::London | Session::NyAm | Session::Overlap);
    let clean_regime = matches!(regime, Regime::Trending | Regime::Ranging);

    if killzone && clean_regime {
        config.threshold_killzone
    } else if !killzone && clean_regime {
        config.threshold_offpeak
    } else {
        // Volatile regime (or any weak combination) raises the bar.
        config.threshold_poor_regime
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn killzone_with_clean_regime_uses_killzone_threshold() {
        let cfg = ScoringConfig::spec_defaults();
        for s in [Session::London, Session::NyAm, Session::Overlap] {
            for r in [Regime::Trending, Regime::Ranging] {
                assert_eq!(threshold_for(s, r, &cfg), dec!(65), "s={s:?} r={r:?}");
            }
        }
    }

    #[test]
    fn offpeak_clean_uses_offpeak_threshold() {
        let cfg = ScoringConfig::spec_defaults();
        for s in [Session::Asian, Session::NyPm, Session::Dead] {
            for r in [Regime::Trending, Regime::Ranging] {
                assert_eq!(threshold_for(s, r, &cfg), dec!(75), "s={s:?} r={r:?}");
            }
        }
    }

    #[test]
    fn volatile_regime_uses_poor_threshold() {
        let cfg = ScoringConfig::spec_defaults();
        for s in [Session::Overlap, Session::Asian, Session::Dead] {
            assert_eq!(threshold_for(s, Regime::Volatile, &cfg), dec!(80));
        }
    }

    // SPEC §15 commitment: the threshold RISES in weak context.
    #[test]
    fn threshold_is_monotone_in_context_strength() {
        let cfg = ScoringConfig::spec_defaults();
        let best = threshold_for(Session::Overlap, Regime::Trending, &cfg);
        let mid = threshold_for(Session::Dead, Regime::Ranging, &cfg);
        let worst = threshold_for(Session::Dead, Regime::Volatile, &cfg);
        assert!(best < mid);
        assert!(mid < worst);
    }
}
