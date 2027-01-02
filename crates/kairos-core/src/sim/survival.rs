//! SPEC §13.2 — account survival simulation.
//!
//! Given a per-trade expectancy, win-rate and risk percentage, simulate
//! many independent 30-day sequences of trades and report ruin
//! probability, drawdown distribution, and final-equity quantiles.
//!
//! Path simulation of one trade answers the wrong question. This answers
//! whether the configured risk survives a realistic losing streak
//! against a drawdown floor that ratchets with the equity high-water
//! mark (SPEC §16.3: Halt at -5%).
//!
//! Determinism: same RNG policy as the Monte Carlo trade sim — ChaCha8,
//! explicit seed, Decimal arithmetic throughout.

use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

const RUIN_DD: Decimal = dec!(0.05); // -5 % from high-water mark (SPEC §16.3)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurvivalResult {
    /// Fraction of replays that hit the ruin threshold at any point.
    pub p_ruin: Decimal,
    /// 5 / 50 / 95 percentile of the maximum drawdown over the horizon
    /// (expressed as a fraction, so 0.05 is a 5 % drawdown).
    pub max_dd_p5: Decimal,
    pub max_dd_p50: Decimal,
    pub max_dd_p95: Decimal,
    /// 5 / 50 / 95 percentile of final equity as a fraction of starting
    /// equity (1.00 = breakeven).
    pub final_equity_p5: Decimal,
    pub final_equity_p50: Decimal,
    pub final_equity_p95: Decimal,
}

/// Simulate account-level outcomes (SPEC §13.2).
///
/// `expectancy_r` and `win_rate` are the trade-level statistics the
/// system expects to produce. `risk_pct` is the fraction of equity risked
/// per trade. `trades_per_day` is a constant in v1; days is the horizon.
///
/// A trade is a win with probability `win_rate`, in which case R = some
/// positive value; otherwise R = -1 (the risk was the R-unit). Expectancy
/// fixes the win R: `win_r = (expectancy_r + (1 - win_rate)) / win_rate`.
/// Equity updates as `equity *= (1 + risk_pct * R)`. Drawdown is tracked
/// against the running maximum; ruin fires the first time the drawdown
/// crosses `RUIN_DD`.
#[must_use]
pub fn survival(
    expectancy_r: Decimal,
    win_rate: Decimal,
    risk_pct: Decimal,
    trades_per_day: usize,
    days: usize,
    replays: usize,
    seed: u64,
) -> SurvivalResult {
    if replays == 0 || trades_per_day == 0 || days == 0 {
        return SurvivalResult {
            p_ruin: dec!(0),
            max_dd_p5: dec!(0),
            max_dd_p50: dec!(0),
            max_dd_p95: dec!(0),
            final_equity_p5: dec!(1),
            final_equity_p50: dec!(1),
            final_equity_p95: dec!(1),
        };
    }
    // Input guard: win_rate must be in (0, 1]. Otherwise the win-R
    // formula divides by zero or gives a nonsense negative win.
    if win_rate <= dec!(0) || win_rate > dec!(1) {
        return SurvivalResult {
            p_ruin: dec!(1),
            max_dd_p5: dec!(1),
            max_dd_p50: dec!(1),
            max_dd_p95: dec!(1),
            final_equity_p5: dec!(0),
            final_equity_p50: dec!(0),
            final_equity_p95: dec!(0),
        };
    }

    // Win R chosen so expectancy holds: wr*win_r + (1-wr)*(-1) = expectancy.
    let win_r = (expectancy_r + (dec!(1) - win_rate)) / win_rate;
    let loss_r = dec!(-1);
    let n_trades = trades_per_day * days;

    let mut rng = ChaCha8Rng::seed_from_u64(seed);

    let mut ruin_count: u64 = 0;
    let mut max_dds: Vec<Decimal> = Vec::with_capacity(replays);
    let mut final_equities: Vec<Decimal> = Vec::with_capacity(replays);

    for _ in 0..replays {
        let mut equity = dec!(1);
        let mut peak = dec!(1);
        let mut max_dd = dec!(0);
        let mut ruined = false;

        for _ in 0..n_trades {
            let u = uniform_01(&mut rng);
            let r = if u < win_rate { win_r } else { loss_r };
            equity *= dec!(1) + risk_pct * r;
            if equity > peak {
                peak = equity;
            }
            if peak > dec!(0) {
                let dd = (peak - equity) / peak;
                if dd > max_dd {
                    max_dd = dd;
                }
                if dd >= RUIN_DD && !ruined {
                    ruined = true;
                    // Ruin is sticky: once the floor is crossed the rest
                    // of the path is still simulated for the DD / final
                    // equity distributions, but `p_ruin` counts this
                    // replay regardless of recovery.
                }
            }
            // Equity floor: cap below at zero so a catastrophic sequence
            // doesn't go negative in some numerical corner case.
            if equity < dec!(0) {
                equity = dec!(0);
            }
        }

        if ruined {
            ruin_count += 1;
        }
        max_dds.push(max_dd);
        final_equities.push(equity);
    }

    let total = Decimal::from(replays);
    let p_ruin = Decimal::from(ruin_count) / total;
    let (dd5, dd50, dd95) = percentiles(&mut max_dds);
    let (fe5, fe50, fe95) = percentiles(&mut final_equities);

    SurvivalResult {
        p_ruin,
        max_dd_p5: dd5,
        max_dd_p50: dd50,
        max_dd_p95: dd95,
        final_equity_p5: fe5,
        final_equity_p50: fe50,
        final_equity_p95: fe95,
    }
}

/// A u32 rendered as a Decimal in `[0, 1)` with 9 digits of scale.
/// Deterministic and platform-independent.
fn uniform_01(rng: &mut ChaCha8Rng) -> Decimal {
    let u = rng.next_u32();
    // u / 2^32 ∈ [0, 1). With scale 9 this gives 9 digits after the
    // decimal point, plenty of resolution for Bernoulli draws.
    Decimal::from(u) / Decimal::from(1u64 << 32)
}

fn percentiles(vals: &mut [Decimal]) -> (Decimal, Decimal, Decimal) {
    if vals.is_empty() {
        return (dec!(0), dec!(0), dec!(0));
    }
    vals.sort();
    let idx = |p: usize| -> usize {
        let n = vals.len();
        ((n - 1) * p / 100).min(n - 1)
    };
    (vals[idx(5)], vals[idx(50)], vals[idx(95)])
}

#[cfg(test)]
mod tests {
    use super::*;

    // Same seed, same input, same output.
    #[test]
    fn same_seed_is_byte_identical() {
        let a = survival(dec!(0.2), dec!(0.5), dec!(0.005), 5, 30, 500, 19);
        let b = survival(dec!(0.2), dec!(0.5), dec!(0.005), 5, 30, 500, 19);
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap()
        );
    }

    // A negative-expectancy bet with a huge risk percentage must ruin
    // most of the time.
    #[test]
    fn large_risk_negative_expectancy_ruins_often() {
        let res = survival(dec!(-0.2), dec!(0.4), dec!(0.05), 5, 30, 500, 19);
        assert!(res.p_ruin > dec!(0.9), "p_ruin = {}", res.p_ruin);
    }

    // A positive-expectancy bet with modest risk should ruin rarely.
    #[test]
    fn positive_expectancy_small_risk_rarely_ruins() {
        let res = survival(dec!(0.3), dec!(0.55), dec!(0.005), 3, 30, 500, 19);
        assert!(res.p_ruin < dec!(0.25), "p_ruin = {}", res.p_ruin);
    }

    // DD percentiles are ordered.
    #[test]
    fn dd_percentiles_are_ordered() {
        let res = survival(dec!(0.1), dec!(0.5), dec!(0.01), 5, 30, 1_000, 19);
        assert!(res.max_dd_p5 <= res.max_dd_p50);
        assert!(res.max_dd_p50 <= res.max_dd_p95);
        assert!(res.final_equity_p5 <= res.final_equity_p50);
        assert!(res.final_equity_p50 <= res.final_equity_p95);
    }

    #[test]
    fn zero_days_or_replays_returns_identity() {
        let r = survival(dec!(0.2), dec!(0.5), dec!(0.005), 5, 0, 100, 19);
        assert_eq!(r.p_ruin, dec!(0));
        assert_eq!(r.final_equity_p50, dec!(1));
        let r = survival(dec!(0.2), dec!(0.5), dec!(0.005), 5, 30, 0, 19);
        assert_eq!(r.p_ruin, dec!(0));
    }

    #[test]
    fn invalid_win_rate_maxes_ruin() {
        let r = survival(dec!(0.2), dec!(0), dec!(0.005), 5, 30, 100, 19);
        assert_eq!(r.p_ruin, dec!(1));
        let r = survival(dec!(0.2), dec!(1.1), dec!(0.005), 5, 30, 100, 19);
        assert_eq!(r.p_ruin, dec!(1));
    }
}
