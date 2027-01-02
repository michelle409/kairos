//! SPEC §14.1 — hard rejects, evaluated first.
//!
//! Every reason on the list is a signal that cannot be salvaged by
//! scoring. If any fires, the component loop must not run (the
//! two-phase engine in `mod.rs` enforces this).

use serde::{Deserialize, Serialize};

use crate::detectors::Trend;
use crate::model::Signal;
use crate::Side;

use super::config::ScoringConfig;
use super::context::{LossTier, SignalChecks};

/// A single-reason hard reject. The variant order does NOT imply
/// precedence; the evaluator's internal order does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    /// H1 trend is Neutral — no context.
    TrendNeutral,
    /// H1 trend disagrees with the signal direction.
    TrendDisagrees,
    /// |entry - stop| is outside [stop_min_usd, stop_max_usd].
    StopDistanceOutOfRange,
    /// Reward/risk below the minimum.
    RewardRiskTooLow,
    /// Spread exceeds the ATR ratio.
    SpreadTooWide,
    /// M1 ATR below the dead-market floor.
    DeadMarket,
    /// The Monte Carlo payoff gate (SPEC §14.3) failed.
    PayoffGate,
    /// Risk engine is in Halt (SPEC §16.3 tier at -5%).
    Halt,
    /// Inside a cooldown window (SPEC §16.4).
    Cooldown,
    /// Duplicate of a signal already open.
    Duplicate,
}

/// Evaluate every hard reject in SPEC §14.1. Returns the FIRST reason
/// that fires, or `None` if the signal clears the list.
///
/// Evaluation order is intentional: cheap/context checks first, then
/// the computed ones. A trending-check failure short-circuits any
/// downstream arithmetic — useful when hard rejects are evaluated in
/// the hot path.
#[must_use]
pub fn hard_rejects(
    signal: &Signal,
    checks: &SignalChecks,
    config: &ScoringConfig,
) -> Option<Rejection> {
    // 1. Trend state. Neutral first so TrendDisagrees never fires on a
    // Neutral trend (strict disjoint cases).
    if checks.h1_trend == Trend::Neutral {
        return Some(Rejection::TrendNeutral);
    }
    let agrees = matches!(
        (checks.h1_trend, signal.side),
        (Trend::Bullish, Side::Buy) | (Trend::Bearish, Side::Sell)
    );
    if !agrees {
        return Some(Rejection::TrendDisagrees);
    }

    // 2. Stop distance window. Stop is a Decimal, not Option, in our
    // model — that's pitfall 18's enforcement. So the "stop absent"
    // reason in SPEC is structurally unrepresentable here.
    let stop_distance = (signal.entry - signal.stop).abs();
    if stop_distance < config.stop_min_usd || stop_distance > config.stop_max_usd {
        return Some(Rejection::StopDistanceOutOfRange);
    }

    // 3. Reward-to-risk. Uses the FIRST target — subsequent targets are
    // trailed behind §17 runner logic and are not the signal's R:R.
    if let Some(&tp) = signal.targets.first() {
        let reward = (tp - signal.entry).abs();
        if reward / stop_distance < config.min_rr {
            return Some(Rejection::RewardRiskTooLow);
        }
    } else {
        // No target provided — SPEC §0 allows an empty targets vec, but
        // without any R:R to evaluate there is nothing to score. Treat
        // as R:R-too-low so the signal is journalled with a reason.
        return Some(Rejection::RewardRiskTooLow);
    }

    // 4. Spread / ATR tests.
    if checks.m1_atr < config.min_atr {
        return Some(Rejection::DeadMarket);
    }
    if checks.spread > config.spread_max_atr_ratio * checks.m1_atr {
        return Some(Rejection::SpreadTooWide);
    }

    // 5. Payoff gate (SPEC §14.3):
    //    avg_win_r * win_rate < avg_loss_r * (1 - win_rate) → reject.
    let expected_win = checks.mc_avg_win_r * checks.mc_win_rate;
    let expected_loss = checks.mc_avg_loss_r * (rust_decimal_macros::dec!(1) - checks.mc_win_rate);
    if expected_win < expected_loss {
        return Some(Rejection::PayoffGate);
    }

    // 6. Risk-engine state.
    if matches!(checks.loss_tier, LossTier::Halt | LossTier::ForceClose) {
        return Some(Rejection::Halt);
    }
    if checks.in_cooldown {
        return Some(Rejection::Cooldown);
    }
    if checks.duplicate_open {
        return Some(Rejection::Duplicate);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Signal, SourceId};
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn sig(entry: Decimal, stop: Decimal, target: Decimal, side: Side) -> Signal {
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

    fn happy() -> SignalChecks {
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

    #[test]
    fn happy_path_accepts() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let c = happy();
        let cfg = ScoringConfig::spec_defaults();
        assert_eq!(hard_rejects(&s, &c, &cfg), None);
    }

    // SPEC §14.1 row-by-row — each hard reject must fire when its
    // condition is tripped, and no other.

    #[test]
    fn trend_neutral_rejects() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.h1_trend = Trend::Neutral;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::TrendNeutral)
        );
    }

    #[test]
    fn trend_disagrees_rejects() {
        // Buy signal, bearish trend.
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.h1_trend = Trend::Bearish;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::TrendDisagrees)
        );
        // Sell signal, bullish trend.
        let s = sig(dec!(3677), dec!(3685), dec!(3665), Side::Sell);
        let mut c = happy();
        c.h1_trend = Trend::Bullish;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::TrendDisagrees)
        );
    }

    #[test]
    fn stop_too_close_rejects() {
        // 2 < 3 — below min.
        let s = sig(dec!(3677), dec!(3675), dec!(3695), Side::Buy);
        let c = happy();
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::StopDistanceOutOfRange)
        );
    }

    #[test]
    fn stop_too_wide_rejects() {
        // 25 > 20 — above max.
        let s = sig(dec!(3677), dec!(3652), dec!(3730), Side::Buy);
        let c = happy();
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::StopDistanceOutOfRange)
        );
    }

    #[test]
    fn low_rr_rejects() {
        // stop 7, reward 5 → rr 0.71 < 1.2.
        let s = sig(dec!(3677), dec!(3670), dec!(3682), Side::Buy);
        let c = happy();
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::RewardRiskTooLow)
        );
    }

    #[test]
    fn empty_targets_rejects_as_rr_too_low() {
        let mut s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        s.targets.clear();
        let c = happy();
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::RewardRiskTooLow)
        );
    }

    #[test]
    fn dead_market_rejects_before_spread() {
        // Dead ATR. Also spread too wide, but DeadMarket should fire first.
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.m1_atr = dec!(1.0); // below 1.20
        c.spread = dec!(100); // very wide
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::DeadMarket)
        );
    }

    #[test]
    fn wide_spread_rejects() {
        // ATR 2.0, ratio 0.30 → spread ceiling 0.60. Set spread to 0.70.
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.spread = dec!(0.70);
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::SpreadTooWide)
        );
    }

    #[test]
    fn payoff_gate_rejects_high_wr_with_terrible_expectancy() {
        // SPEC §14.3 motivation: a 74.5% WR system that lost money.
        // Here: win 0.338R, loss 1.32R, wr 0.745.
        // EV: 0.338 * 0.745 = 0.2518;  1.32 * 0.255 = 0.3366 → reject.
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.mc_avg_win_r = dec!(0.338);
        c.mc_avg_loss_r = dec!(1.32);
        c.mc_win_rate = dec!(0.745);
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::PayoffGate)
        );
    }

    #[test]
    fn halt_tier_rejects() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.loss_tier = LossTier::Halt;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::Halt)
        );
        c.loss_tier = LossTier::ForceClose;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::Halt)
        );
    }

    #[test]
    fn cooldown_rejects() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.in_cooldown = true;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::Cooldown)
        );
    }

    #[test]
    fn duplicate_rejects() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        let mut c = happy();
        c.duplicate_open = true;
        assert_eq!(
            hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
            Some(Rejection::Duplicate)
        );
    }

    // Degraded tier (HalfSize etc.) must NOT hard-reject — only Halt and
    // ForceClose do.
    #[test]
    fn degraded_tiers_do_not_reject() {
        let s = sig(dec!(3677), dec!(3670), dec!(3695), Side::Buy);
        for tier in [LossTier::Alert, LossTier::HalfSize, LossTier::QuarterSize] {
            let mut c = happy();
            c.loss_tier = tier;
            assert_eq!(
                hard_rejects(&s, &c, &ScoringConfig::spec_defaults()),
                None,
                "tier {tier:?} must not hard-reject"
            );
        }
    }
}
