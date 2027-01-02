//! Scoring config — thresholds, reject ranges, component weights.
//!
//! Weights are PLACEHOLDERS (SPEC §15). Phase 3's threshold search
//! (`scripts/threshold_search.py`) produces tuned values; do not treat
//! the numbers here as evidence-backed.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Component group weights (SPEC §14.2). All five groups listed so the
/// call site cannot silently add a sixth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoringWeights {
    pub structure: u32,
    pub liquidity: u32,
    pub imbalance: u32,
    pub risk_context: u32,
    pub timing: u32,
}

impl ScoringWeights {
    /// SPEC §14.2 defaults — sum to 100. PLACEHOLDERS.
    #[must_use]
    pub const fn spec_defaults() -> Self {
        Self {
            structure: 30,
            liquidity: 25,
            imbalance: 20,
            risk_context: 15,
            timing: 10,
        }
    }
}

/// Full scoring configuration — hard-reject bounds, thresholds, weights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoringConfig {
    pub weights: ScoringWeights,
    /// Minimum stop distance in USD (SPEC §14.1 default 3.00).
    pub stop_min_usd: Decimal,
    /// Maximum stop distance in USD (SPEC §14.1 default 20.00).
    pub stop_max_usd: Decimal,
    /// Minimum reward-to-risk ratio (SPEC §14.1 default 1.2).
    pub min_rr: Decimal,
    /// Max spread as a fraction of M1 ATR (SPEC §14.1 default 0.30).
    pub spread_max_atr_ratio: Decimal,
    /// Minimum M1 ATR (SPEC §14.1 default 1.20 USD). Below this the market
    /// is classified as dead.
    pub min_atr: Decimal,
    /// Threshold for killzone + clean regime (SPEC §15 default 65).
    pub threshold_killzone: Decimal,
    /// Threshold outside killzone (SPEC §15 default 75).
    pub threshold_offpeak: Decimal,
    /// Threshold in poor regime / thin book (SPEC §15 default 80).
    pub threshold_poor_regime: Decimal,
}

impl ScoringConfig {
    /// SPEC §14.1 / §15 defaults.
    #[must_use]
    pub fn spec_defaults() -> Self {
        Self {
            weights: ScoringWeights::spec_defaults(),
            stop_min_usd: dec!(3.00),
            stop_max_usd: dec!(20.00),
            min_rr: dec!(1.2),
            spread_max_atr_ratio: dec!(0.30),
            min_atr: dec!(1.20),
            threshold_killzone: dec!(65),
            threshold_offpeak: dec!(75),
            threshold_poor_regime: dec!(80),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_sum_to_one_hundred() {
        let w = ScoringWeights::spec_defaults();
        assert_eq!(
            w.structure + w.liquidity + w.imbalance + w.risk_context + w.timing,
            100
        );
    }

    #[test]
    fn config_thresholds_order() {
        let c = ScoringConfig::spec_defaults();
        assert!(c.threshold_killzone < c.threshold_offpeak);
        assert!(c.threshold_offpeak < c.threshold_poor_regime);
    }
}
