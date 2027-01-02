//! SPEC §16.3 and §16.4 — circuit breaker.
//!
//! Three things can stop a new entry from going out, each independent of
//! the others: a drawdown tier (§16.3), a daily loss cap in R (§16.3),
//! and a cooldown (§16.4). Any single one firing is enough. The breaker
//! is pure: it takes a snapshot of the risk state and returns a decision.
//! Recovery (§16.5 `rebuild_daily_state`) is the separate concern that
//! fills the snapshot from broker deal history on startup — without it, a
//! restart resets `consecutive_losses` and `daily_loss_r` and the daily
//! limit silently stops existing.
//!
//! The cascade applies the STRICTEST matching tier, not the earliest.
//! A drawdown of −4 % is both "alert" and "reduce to 25 %"; the breaker
//! returns the 25 % multiplier. The tiers are monotone in drawdown, so
//! there is exactly one deepest match.

use chrono::{DateTime, Duration, Timelike, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Breaker configuration. Defaults come from SPEC §16.3 and §16.4 and
/// match the values in `config/defaults.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakerConfig {
    /// Drawdown (positive fraction) at which the breaker starts warning.
    pub tier_alert: Decimal,
    /// Drawdown at which new entries are cut to half size.
    pub tier_half: Decimal,
    /// Drawdown at which new entries are cut to quarter size.
    pub tier_quarter: Decimal,
    /// Drawdown at which new entries are halted entirely.
    pub tier_halt: Decimal,
    /// Drawdown at which open positions are force-closed.
    pub tier_force_close: Decimal,
    /// Consecutive losing trades that triggers a halt.
    pub max_consecutive_losses: usize,
    /// Daily realised loss cap in R (SPEC §16.3 — R, not dollars).
    /// Stored as a positive magnitude; compared against `daily_loss_r`
    /// which is expected to be negative for a losing day.
    pub daily_loss_r_cap: Decimal,
    /// Cooldown after a stopped-out trade.
    pub cooldown_after_stop: Duration,
    /// Cooldown after an order failure.
    pub cooldown_after_order_fail: Duration,
    /// Block the first N minutes of each hour (rollover spread spikes).
    /// `0` disables the rollover window entirely.
    pub rollover_block_mins: u32,
}

impl Default for BreakerConfig {
    fn default() -> Self {
        Self {
            tier_alert: dec!(0.02),
            tier_half: dec!(0.03),
            tier_quarter: dec!(0.04),
            tier_halt: dec!(0.05),
            tier_force_close: dec!(0.06),
            max_consecutive_losses: 3,
            daily_loss_r_cap: dec!(3.0),
            cooldown_after_stop: Duration::minutes(15),
            cooldown_after_order_fail: Duration::seconds(60),
            rollover_block_mins: 2,
        }
    }
}

/// Snapshot of the risk state the breaker evaluates against.
#[derive(Debug, Clone)]
pub struct BreakerInputs {
    pub equity: Decimal,
    /// The running peak of equity — the anchor for drawdown.
    pub equity_peak: Decimal,
    pub consecutive_losses: usize,
    /// Daily realised P/L in R. Expected negative for a losing day;
    /// compared against `daily_loss_r_cap` (positive magnitude).
    pub daily_loss_r: Decimal,
    pub now: DateTime<Utc>,
    pub last_stop_out: Option<DateTime<Utc>>,
    pub last_order_failure: Option<DateTime<Utc>>,
}

/// Current tier state. `Reduced` carries the size multiplier to apply to
/// new entries; `Halt` and `ForceClose` mean no new entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakerState {
    Normal,
    Alert,
    Reduced { multiplier: Decimal },
    Halt,
    ForceClose,
}

/// Why the breaker refused a new entry. `None` on the decision means
/// accept — possibly at a reduced multiplier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    #[error("drawdown tier halts new entries")]
    DrawdownHalt,
    #[error("drawdown tier requires force-close of open positions")]
    ForceClose,
    #[error("consecutive loss limit reached")]
    ConsecutiveLosses,
    #[error("daily realised loss cap reached")]
    DailyLossCap,
    #[error("within cooldown after a stop-out")]
    CooldownAfterStop,
    #[error("within cooldown after an order failure")]
    CooldownAfterOrderFail,
    #[error("within the hourly rollover window")]
    Rollover,
}

/// The breaker's answer at one point in time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakerDecision {
    pub state: BreakerState,
    /// Multiplier to apply to new-entry size, in \[0, 1\]. `dec!(0)` when
    /// `reject` is set; otherwise `dec!(1)` for Normal/Alert, `dec!(0.5)`
    /// or `dec!(0.25)` for reduced tiers.
    pub size_multiplier: Decimal,
    /// When set, no new entry may be placed. Multiple gates can fire at
    /// once; this is the first one encountered in the fixed evaluation
    /// order below (the order is part of the contract so logs stay
    /// stable).
    pub reject: Option<RejectReason>,
}

/// Evaluate the breaker against the snapshot.
///
/// Fixed evaluation order:
///
/// 1. Drawdown tier (state set here).
/// 2. `ForceClose` — reject immediately.
/// 3. `Halt` — reject immediately.
/// 4. Consecutive losses.
/// 5. Daily loss cap.
/// 6. Cooldown after stop.
/// 7. Cooldown after order failure.
/// 8. Rollover window.
///
/// `size_multiplier` reflects the drawdown tier regardless of whether a
/// later gate rejects — callers that log the decision can show "would
/// have traded at 0.5× but rejected for cooldown".
#[must_use]
pub fn evaluate(cfg: &BreakerConfig, inputs: &BreakerInputs) -> BreakerDecision {
    let drawdown = drawdown_fraction(inputs.equity, inputs.equity_peak);
    let (state, size_multiplier) = tier_for(cfg, drawdown);

    // 2, 3: drawdown gates.
    if matches!(state, BreakerState::ForceClose) {
        return BreakerDecision {
            state,
            size_multiplier: dec!(0),
            reject: Some(RejectReason::ForceClose),
        };
    }
    if matches!(state, BreakerState::Halt) {
        return BreakerDecision {
            state,
            size_multiplier: dec!(0),
            reject: Some(RejectReason::DrawdownHalt),
        };
    }

    // 4: consecutive losses.
    if inputs.consecutive_losses >= cfg.max_consecutive_losses {
        return BreakerDecision {
            state,
            size_multiplier: dec!(0),
            reject: Some(RejectReason::ConsecutiveLosses),
        };
    }

    // 5: daily loss cap. SPEC §16.3 — R, not dollars. `daily_loss_r` is
    // expected negative; the cap is its positive magnitude.
    if inputs.daily_loss_r <= -cfg.daily_loss_r_cap {
        return BreakerDecision {
            state,
            size_multiplier: dec!(0),
            reject: Some(RejectReason::DailyLossCap),
        };
    }

    // 6, 7: cooldowns.
    if let Some(after) = inputs.last_stop_out {
        if inputs.now - after < cfg.cooldown_after_stop {
            return BreakerDecision {
                state,
                size_multiplier: dec!(0),
                reject: Some(RejectReason::CooldownAfterStop),
            };
        }
    }
    if let Some(after) = inputs.last_order_failure {
        if inputs.now - after < cfg.cooldown_after_order_fail {
            return BreakerDecision {
                state,
                size_multiplier: dec!(0),
                reject: Some(RejectReason::CooldownAfterOrderFail),
            };
        }
    }

    // 8: rollover window — the first N minutes of each hour.
    if cfg.rollover_block_mins > 0 && inputs.now.minute() < cfg.rollover_block_mins {
        return BreakerDecision {
            state,
            size_multiplier: dec!(0),
            reject: Some(RejectReason::Rollover),
        };
    }

    BreakerDecision {
        state,
        size_multiplier,
        reject: None,
    }
}

/// Drawdown from peak as a positive fraction. Returns `0` when peak is
/// non-positive (the breaker cannot be in drawdown against a zero peak).
#[must_use]
pub fn drawdown_fraction(equity: Decimal, peak: Decimal) -> Decimal {
    if peak <= dec!(0) {
        return dec!(0);
    }
    if equity >= peak {
        return dec!(0);
    }
    (peak - equity) / peak
}

/// Map a drawdown fraction to the matching tier and size multiplier.
fn tier_for(cfg: &BreakerConfig, drawdown: Decimal) -> (BreakerState, Decimal) {
    if drawdown >= cfg.tier_force_close {
        (BreakerState::ForceClose, dec!(0))
    } else if drawdown >= cfg.tier_halt {
        (BreakerState::Halt, dec!(0))
    } else if drawdown >= cfg.tier_quarter {
        (
            BreakerState::Reduced {
                multiplier: dec!(0.25),
            },
            dec!(0.25),
        )
    } else if drawdown >= cfg.tier_half {
        (
            BreakerState::Reduced {
                multiplier: dec!(0.5),
            },
            dec!(0.5),
        )
    } else if drawdown >= cfg.tier_alert {
        (BreakerState::Alert, dec!(1))
    } else {
        (BreakerState::Normal, dec!(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 2, h, m, 0).unwrap()
    }

    fn healthy(now: DateTime<Utc>) -> BreakerInputs {
        BreakerInputs {
            equity: dec!(10_000),
            equity_peak: dec!(10_000),
            consecutive_losses: 0,
            daily_loss_r: dec!(0),
            now,
            last_stop_out: None,
            last_order_failure: None,
        }
    }

    // Drawdown arithmetic and edge cases.
    #[test]
    fn drawdown_is_zero_at_or_above_peak() {
        assert_eq!(drawdown_fraction(dec!(10_000), dec!(10_000)), dec!(0));
        assert_eq!(drawdown_fraction(dec!(10_100), dec!(10_000)), dec!(0));
    }

    #[test]
    fn drawdown_fraction_is_positive_below_peak() {
        // 10k peak, equity 9500 -> 0.05
        assert_eq!(drawdown_fraction(dec!(9_500), dec!(10_000)), dec!(0.05));
    }

    #[test]
    fn drawdown_is_zero_when_peak_non_positive() {
        assert_eq!(drawdown_fraction(dec!(100), dec!(0)), dec!(0));
        assert_eq!(drawdown_fraction(dec!(100), dec!(-1)), dec!(0));
    }

    // Tier cascade — strictest match wins (SPEC §16.3).
    #[test]
    fn tier_alert_between_2_and_3_pct() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_750); // -2.5%
        let d = evaluate(&cfg, &s);
        assert_eq!(d.state, BreakerState::Alert);
        assert_eq!(d.size_multiplier, dec!(1));
        assert!(d.reject.is_none());
    }

    #[test]
    fn tier_half_between_3_and_4_pct() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_650); // -3.5%
        let d = evaluate(&cfg, &s);
        assert_eq!(
            d.state,
            BreakerState::Reduced {
                multiplier: dec!(0.5)
            }
        );
        assert_eq!(d.size_multiplier, dec!(0.5));
        assert!(d.reject.is_none());
    }

    #[test]
    fn tier_quarter_between_4_and_5_pct() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_550); // -4.5%
        let d = evaluate(&cfg, &s);
        assert_eq!(
            d.state,
            BreakerState::Reduced {
                multiplier: dec!(0.25)
            }
        );
        assert_eq!(d.size_multiplier, dec!(0.25));
        assert!(d.reject.is_none());
    }

    #[test]
    fn tier_halt_at_5_pct_rejects_new_entries() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_500); // -5.0%
        let d = evaluate(&cfg, &s);
        assert_eq!(d.state, BreakerState::Halt);
        assert_eq!(d.size_multiplier, dec!(0));
        assert_eq!(d.reject, Some(RejectReason::DrawdownHalt));
    }

    #[test]
    fn tier_force_close_at_6_pct() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_400); // -6.0%
        let d = evaluate(&cfg, &s);
        assert_eq!(d.state, BreakerState::ForceClose);
        assert_eq!(d.size_multiplier, dec!(0));
        assert_eq!(d.reject, Some(RejectReason::ForceClose));
    }

    // Exactly -3% is the boundary; the half tier must match at equality.
    #[test]
    fn boundary_equality_enters_next_tier() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_700); // -3.0% exactly
        let d = evaluate(&cfg, &s);
        assert_eq!(
            d.state,
            BreakerState::Reduced {
                multiplier: dec!(0.5)
            }
        );
    }

    // Normal below the alert threshold.
    #[test]
    fn normal_below_alert_threshold() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.equity = dec!(9_900); // -1.0%
        let d = evaluate(&cfg, &s);
        assert_eq!(d.state, BreakerState::Normal);
        assert_eq!(d.size_multiplier, dec!(1));
        assert!(d.reject.is_none());
    }

    // Consecutive losses halt after 3 (SPEC §16.3).
    #[test]
    fn three_consecutive_losses_halts() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.consecutive_losses = 3;
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::ConsecutiveLosses));
        assert_eq!(d.size_multiplier, dec!(0));
    }

    #[test]
    fn two_consecutive_losses_does_not_halt() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.consecutive_losses = 2;
        let d = evaluate(&cfg, &s);
        assert!(d.reject.is_none());
    }

    // Daily loss cap counted in R, not dollars (SPEC §16.3, pitfall-free).
    #[test]
    fn daily_loss_cap_rejects_at_negative_3r() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.daily_loss_r = dec!(-3.0);
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::DailyLossCap));
    }

    #[test]
    fn daily_loss_cap_rejects_below_minus_3r() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.daily_loss_r = dec!(-4.2);
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::DailyLossCap));
    }

    #[test]
    fn daily_loss_above_minus_cap_passes() {
        let cfg = BreakerConfig::default();
        let mut s = healthy(at(12, 30));
        s.daily_loss_r = dec!(-2.9);
        let d = evaluate(&cfg, &s);
        assert!(d.reject.is_none());
    }

    // Cooldowns (SPEC §16.4).
    #[test]
    fn cooldown_after_stop_holds_for_15_min() {
        let cfg = BreakerConfig::default();
        let now = at(12, 30);
        let mut s = healthy(now);
        s.last_stop_out = Some(now - Duration::minutes(10));
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::CooldownAfterStop));
    }

    #[test]
    fn cooldown_after_stop_clears_at_exactly_15_min() {
        let cfg = BreakerConfig::default();
        let now = at(12, 30);
        let mut s = healthy(now);
        s.last_stop_out = Some(now - Duration::minutes(15));
        let d = evaluate(&cfg, &s);
        assert!(d.reject.is_none());
    }

    #[test]
    fn cooldown_after_order_failure_holds_60_s() {
        let cfg = BreakerConfig::default();
        let now = at(12, 30);
        let mut s = healthy(now);
        s.last_order_failure = Some(now - Duration::seconds(30));
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::CooldownAfterOrderFail));
    }

    #[test]
    fn cooldown_after_order_failure_clears_at_60_s() {
        let cfg = BreakerConfig::default();
        let now = at(12, 30);
        let mut s = healthy(now);
        s.last_order_failure = Some(now - Duration::seconds(60));
        let d = evaluate(&cfg, &s);
        assert!(d.reject.is_none());
    }

    // Rollover window: first 2 minutes of the hour blocked.
    #[test]
    fn rollover_blocks_first_minutes_of_hour() {
        let cfg = BreakerConfig::default();
        let s = healthy(at(13, 0));
        assert_eq!(evaluate(&cfg, &s).reject, Some(RejectReason::Rollover));
        let s = healthy(at(13, 1));
        assert_eq!(evaluate(&cfg, &s).reject, Some(RejectReason::Rollover));
    }

    #[test]
    fn rollover_clears_at_minute_equal_to_config() {
        let cfg = BreakerConfig::default();
        let s = healthy(at(13, 2));
        assert!(evaluate(&cfg, &s).reject.is_none());
    }

    #[test]
    fn rollover_disabled_when_config_zero() {
        let cfg = BreakerConfig {
            rollover_block_mins: 0,
            ..BreakerConfig::default()
        };
        let s = healthy(at(13, 0));
        assert!(evaluate(&cfg, &s).reject.is_none());
    }

    // The evaluation order is a contract, not an implementation detail.
    // ForceClose outranks cooldowns: a force-close event still rejects
    // even if we happen to be inside the stop-out cooldown.
    #[test]
    fn force_close_outranks_cooldown() {
        let cfg = BreakerConfig::default();
        let now = at(13, 30);
        let mut s = healthy(now);
        s.equity = dec!(9_400); // -6%
        s.last_stop_out = Some(now - Duration::minutes(1));
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::ForceClose));
    }

    // Halt outranks daily loss cap.
    #[test]
    fn drawdown_halt_outranks_daily_loss_cap() {
        let cfg = BreakerConfig::default();
        let now = at(13, 30);
        let mut s = healthy(now);
        s.equity = dec!(9_500); // -5%
        s.daily_loss_r = dec!(-3.0);
        let d = evaluate(&cfg, &s);
        assert_eq!(d.reject, Some(RejectReason::DrawdownHalt));
    }

    // The cascade stacks: a reduced size multiplier is surfaced on the
    // decision even when a later gate rejects. Callers can log what the
    // size would have been.
    #[test]
    fn rejected_by_cooldown_still_reports_tier_multiplier() {
        let cfg = BreakerConfig::default();
        let now = at(13, 30);
        let mut s = healthy(now);
        s.equity = dec!(9_650); // -3.5% -> half
        s.last_stop_out = Some(now - Duration::minutes(5));
        let d = evaluate(&cfg, &s);
        assert_eq!(
            d.state,
            BreakerState::Reduced {
                multiplier: dec!(0.5)
            }
        );
        assert_eq!(d.reject, Some(RejectReason::CooldownAfterStop));
        // Multiplier on the decision goes to 0 when a reject fires —
        // otherwise a caller could accidentally size from it.
        assert_eq!(d.size_multiplier, dec!(0));
    }
}
