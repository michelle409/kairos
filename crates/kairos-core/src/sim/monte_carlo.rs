//! SPEC §13 — Monte Carlo trade simulation.
//!
//! Walk the trade forward across `bars_remaining` bars, drawing each bar
//! from a pool of past sessions at the matching slot (with ±window
//! jitter). For every replay, check stop before target within each bar
//! (SPEC §13 step 3: conservative).
//!
//! Slippage modelling (SPEC §13.1):
//!
//! - A latency value in ms is sampled from an Irwin-Hall approximation of
//!   `Normal(mean_ms, std_ms)` — deterministic, integer-only arithmetic
//!   so the output is byte-identical across platforms. (A library Normal
//!   that routes through `ln`/`sqrt`/`sin` is not cross-platform
//!   deterministic under differing libm implementations.)
//! - The latency is converted to USD at 1 ms = $0.001: a 1500 ms mean
//!   yields $1.50, matching SPEC's "$1–3 of slippage for 1.5 s".
//! - Slippage is always adverse — entry moves against the signal.
//!
//! R is measured against the INTENDED `|entry - stop|` (SPEC §16). The
//! slippage-adjusted entry is only used to walk the forward path. Trades
//! that hit stop after slippage therefore register worse than -1R, which
//! is the correct behaviour — the slippage is consumed before the
//! position exists.

use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::Side;

const SLOT_JITTER_WINDOW: i32 = 2;

/// Monte Carlo outcome aggregated across replays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McResult {
    pub p_target: Decimal,
    pub p_stop: Decimal,
    pub p_neither: Decimal,
    pub avg_r: Decimal,
    /// Median final exit price across replays. For stop exits the exit
    /// price is `stop`; for target exits, `target`; for neither, the last
    /// bar's close. The median is computed with the lower-of-two rule for
    /// even-count samples to stay deterministic without float rounding.
    pub median_close: Decimal,
}

/// Latency distribution (SPEC §13.1). Units are milliseconds; the default
/// conversion to USD slippage is 1 ms = $0.001 per the module docstring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyModel {
    pub mean_ms: u32,
    pub std_ms: u32,
}

impl LatencyModel {
    /// SPEC §13.1 defaults — replace with measurements once live fills exist.
    #[must_use]
    pub const fn spec_defaults() -> Self {
        Self {
            mean_ms: 1500,
            std_ms: 400,
        }
    }
}

/// Monte Carlo trade simulation (SPEC §13).
///
/// `pool[slot]` carries `(open, high, low, close)` RATIOS to the previous
/// bar's close — built elsewhere from the instrument's prior 60 sessions.
/// At replay bar `i` the draw uses `pool[clamp(i ± window, 0, last)]`
/// with `window = 2`.
///
/// Returns [`McResult`] with hit probabilities and R statistics. With
/// `replays == 0` or an empty pool, every metric is zero.
//
// The signature follows SPEC §13 verbatim; wrapping these into a context
// struct would hide the contract the spec commits to.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn monte_carlo(
    pool: &[Vec<(Decimal, Decimal, Decimal, Decimal)>],
    entry: Decimal,
    stop: Decimal,
    target: Decimal,
    side: Side,
    bars_remaining: usize,
    replays: usize,
    seed: u64,
    latency: LatencyModel,
) -> McResult {
    if replays == 0 || pool.is_empty() || bars_remaining == 0 {
        return McResult {
            p_target: dec!(0),
            p_stop: dec!(0),
            p_neither: dec!(0),
            avg_r: dec!(0),
            median_close: dec!(0),
        };
    }
    // Invalid geometry — entry == stop or stop on the wrong side. Real
    // money can't enter this state (§14 hard reject), but the simulator
    // must still be defined: return neutral zeros.
    let r_denom = match side {
        Side::Buy => entry - stop,
        Side::Sell => stop - entry,
    };
    if r_denom <= dec!(0) {
        return McResult {
            p_target: dec!(0),
            p_stop: dec!(0),
            p_neither: dec!(0),
            avg_r: dec!(0),
            median_close: dec!(0),
        };
    }

    // Per-replay seeding (SPEC §13). Each replay derives its own RNG so
    // results are order-independent — sequential and parallel runs
    // produce identical bytes, which is how exit criterion 4 survives
    // rayon without re-litigating determinism. A single RNG drawn
    // sequentially would make the output depend on completion order.
    let outcomes: Vec<ReplayOutcome> = (0..replays)
        .map(|i| {
            let replay_seed = derive_replay_seed(seed, i);
            run_replay(
                pool,
                entry,
                stop,
                target,
                side,
                bars_remaining,
                r_denom,
                replay_seed,
                latency,
            )
        })
        .collect();

    aggregate(&outcomes, replays)
}

/// Golden-ratio constant used for per-replay seed derivation (SPEC §13).
///
/// Mixes `replay_index` into `seed` so adjacent indices produce RNG
/// streams that decorrelate aggressively — avoiding the "same seed bit
/// flipped" pathology where two replays only differ in their last few
/// random draws.
pub(crate) const REPLAY_SEED_MIX: u64 = 0x9E3779B97F4A7C15;

#[must_use]
pub(crate) fn derive_replay_seed(base: u64, replay_index: usize) -> u64 {
    base ^ (replay_index as u64).wrapping_mul(REPLAY_SEED_MIX)
}

/// One replay's result — the private data the aggregator needs. Kept
/// crate-visible so the determinism test can pin down sequential vs
/// parallel byte identity at this level, not just at the final
/// [`McResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayOutcome {
    outcome: Outcome,
    /// R anchored to the INTENDED `|entry - stop|` (SPEC §13.3's
    /// planned R). Slippage shows up as a drag here, not a unit change.
    r: Decimal,
    /// Exit price — `stop`, `target`, or the last seen close.
    exit: Decimal,
}

/// Walk a single replay. Pure: takes `replay_seed` and a &[pool],
/// returns an outcome. Safe to `par_iter` over — no shared mutable
/// state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_replay(
    pool: &[Vec<(Decimal, Decimal, Decimal, Decimal)>],
    entry: Decimal,
    stop: Decimal,
    target: Decimal,
    side: Side,
    bars_remaining: usize,
    r_denom: Decimal,
    replay_seed: u64,
    latency: LatencyModel,
) -> ReplayOutcome {
    let mut rng = ChaCha8Rng::seed_from_u64(replay_seed);
    let pool_last = pool.len() - 1;

    // Sample entry slippage (adverse, always).
    let latency_ms = sample_latency_ms(&mut rng, latency);
    let slip = decimal_ms_to_usd(latency_ms);
    let entry_adj = match side {
        Side::Buy => entry + slip,
        Side::Sell => entry - slip,
    };

    let mut prev_close = entry_adj;
    let mut outcome: Outcome = Outcome::Neither(prev_close);

    for i in 0..bars_remaining {
        let slot = pick_slot(&mut rng, i, pool_last);
        let slot_bars = &pool[slot];
        if slot_bars.is_empty() {
            // Empty slot — skip the bar. A real pool never has this,
            // but an accidental empty slot shouldn't crash the sim.
            continue;
        }
        let pick = (rng.next_u32() as usize) % slot_bars.len();
        let (o_r, h_r, l_r, c_r) = slot_bars[pick];

        let o = prev_close * o_r;
        let h = prev_close * h_r;
        let l = prev_close * l_r;
        let c = prev_close * c_r;

        // Defensive: ensure high >= low even if a ratio tuple is weird.
        let (h_eff, l_eff) = if h >= l { (h, l) } else { (l, h) };

        let stop_hit = match side {
            Side::Buy => l_eff <= stop,
            Side::Sell => h_eff >= stop,
        };
        let target_hit = match side {
            Side::Buy => h_eff >= target,
            Side::Sell => l_eff <= target,
        };

        // Stop before target (SPEC §13 step 3).
        if stop_hit {
            outcome = Outcome::Stop;
            break;
        }
        if target_hit {
            outcome = Outcome::Target;
            break;
        }

        prev_close = c;
        outcome = Outcome::Neither(c);
        let _ = o; // `o` fed `prev_close` via the ratio chain.
    }

    let (r, exit) = match outcome {
        Outcome::Target => ((target - entry) / r_denom * sign_for(side), target),
        // R from the INTENDED entry. With slippage the realised R may be
        // worse than -1; register that honestly rather than flattening.
        Outcome::Stop => ((stop - entry) / r_denom * sign_for(side), stop),
        Outcome::Neither(last_close) => {
            ((last_close - entry) / r_denom * sign_for(side), last_close)
        }
    };

    ReplayOutcome { outcome, r, exit }
}

/// Aggregate replay outcomes into the public [`McResult`]. Order-
/// independent in the probabilities and the R sum (Decimal addition is
/// associative for fixed-point magnitudes that fit the 96-bit
/// mantissa); median sorts its input.
pub(crate) fn aggregate(outcomes: &[ReplayOutcome], replays: usize) -> McResult {
    let mut n_target: u64 = 0;
    let mut n_stop: u64 = 0;
    let mut n_neither: u64 = 0;
    let mut r_sum: Decimal = dec!(0);
    let mut exits: Vec<Decimal> = Vec::with_capacity(outcomes.len());
    for o in outcomes {
        match o.outcome {
            Outcome::Target => n_target += 1,
            Outcome::Stop => n_stop += 1,
            Outcome::Neither(_) => n_neither += 1,
        }
        r_sum += o.r;
        exits.push(o.exit);
    }
    let total = Decimal::from(replays);
    let p_target = Decimal::from(n_target) / total;
    let p_stop = Decimal::from(n_stop) / total;
    let p_neither = Decimal::from(n_neither) / total;
    let avg_r = r_sum / total;
    let median_close = median(&mut exits);

    McResult {
        p_target,
        p_stop,
        p_neither,
        avg_r,
        median_close,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Target,
    Stop,
    /// Last-seen close.
    Neither(Decimal),
}

fn sign_for(side: Side) -> Decimal {
    match side {
        Side::Buy => dec!(1),
        Side::Sell => dec!(-1),
    }
}

/// Deterministic Normal-ish sampler.
///
/// Irwin-Hall n=12: sum twelve uniform-[0, 1) samples and subtract 6. The
/// result has mean 0 and variance 1, and approximates `Normal(0, 1)` to
/// within about 0.005 in probability — more than good enough for a
/// latency draw, and everything stays in integer/Decimal arithmetic so
/// cross-platform output is byte-identical. Negative samples are clamped
/// to zero: a latency can't be negative.
fn sample_latency_ms(rng: &mut ChaCha8Rng, model: LatencyModel) -> u32 {
    // Each u32 is treated as a uniform over [0, 2^32). Sum twelve as i64
    // so the sum fits. The sum has mean 6 * 2^32 and std 2^32. Subtracting
    // the mean gives a zero-mean Normal-ish variate with std 2^32.
    let mut sum: i64 = 0;
    for _ in 0..12 {
        sum += i64::from(rng.next_u32());
    }
    let mean_sum: i64 = 6 * (1i64 << 32);
    let z = sum - mean_sum; // in roughly [-6*2^32, +6*2^32], std = 2^32

    // Scale z by std_ms / 2^32, add mean_ms. Do it in i128 to avoid
    // overflow on std_ms = 400 * z.
    let scaled: i128 = (z as i128) * i128::from(model.std_ms) / (1i128 << 32);
    let ms: i128 = i128::from(model.mean_ms) + scaled;
    if ms <= 0 {
        0
    } else if ms > i128::from(u32::MAX) {
        u32::MAX
    } else {
        ms as u32
    }
}

/// Convert latency-ms to USD slippage at the default 1 ms = $0.001 rate.
fn decimal_ms_to_usd(ms: u32) -> Decimal {
    Decimal::new(i64::from(ms), 3)
}

fn pick_slot(rng: &mut ChaCha8Rng, bar_index: usize, pool_last: usize) -> usize {
    let span = (2 * SLOT_JITTER_WINDOW + 1) as u32; // 5
    let jitter = (rng.next_u32() % span) as i32 - SLOT_JITTER_WINDOW;
    let raw = bar_index as i64 + jitter as i64;
    if raw < 0 {
        0
    } else if raw as usize > pool_last {
        pool_last
    } else {
        raw as usize
    }
}

fn median(vals: &mut [Decimal]) -> Decimal {
    if vals.is_empty() {
        return dec!(0);
    }
    vals.sort();
    let n = vals.len();
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        // Exact mean-of-two. Using Decimal keeps this exact — no f64.
        (vals[n / 2 - 1] + vals[n / 2]) / dec!(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A deterministic synthetic pool: every slot has a single "bar" of
    // ratios. Given the pool has just one entry per slot, the only
    // randomness in the walk comes from slot jitter (SLOT_JITTER_WINDOW).
    fn flat_pool(slots: usize) -> Vec<Vec<(Decimal, Decimal, Decimal, Decimal)>> {
        (0..slots)
            .map(|_| vec![(dec!(1.000), dec!(1.005), dec!(0.995), dec!(1.000))])
            .collect()
    }

    // SPEC §13 exit criterion: same seed + same input = byte-identical
    // output, twice in a row. (The cross-machine half is enforced by
    // integer/Decimal-only arithmetic throughout this module.)
    #[test]
    fn same_seed_is_byte_identical() {
        let pool = flat_pool(30);
        let a = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            500,
            19,
            LatencyModel::spec_defaults(),
        );
        let b = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            500,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(a, b);
        // Prove byte-identity — serialise and compare the exact bytes.
        let ja = serde_json::to_vec(&a).unwrap();
        let jb = serde_json::to_vec(&b).unwrap();
        assert_eq!(ja, jb);
    }

    // Different seeds must produce different output on a non-degenerate
    // pool — otherwise `seed` isn't actually doing anything. The ratios
    // here are tight enough that the stop/target at ~5-13 $ away is not
    // hit on every bar, so the RNG's session-pick affects the outcome.
    #[test]
    fn different_seed_produces_different_output() {
        let pool = vec![
            vec![
                (dec!(1.0000), dec!(1.0010), dec!(0.9995), dec!(1.0005)),
                (dec!(1.0000), dec!(1.0003), dec!(0.9990), dec!(0.9998)),
                (dec!(1.0000), dec!(1.0005), dec!(0.9997), dec!(1.0001)),
            ];
            30
        ];
        let a = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            500,
            19,
            LatencyModel::spec_defaults(),
        );
        let b = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            500,
            12345,
            LatencyModel::spec_defaults(),
        );
        assert_ne!(a, b, "different seeds should diverge");
    }

    // Probabilities always sum to exactly 1.
    #[test]
    fn probabilities_sum_to_one() {
        let pool = flat_pool(30);
        let res = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            1_000,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(res.p_target + res.p_stop + res.p_neither, dec!(1));
    }

    // A pool that mostly drifts up — Buy trade should hit target often.
    #[test]
    fn upward_drift_favors_buy_target() {
        // Slot bars with a bullish bias: mean close ratio ≈ 1.003.
        let slot = vec![
            (dec!(1.000), dec!(1.005), dec!(0.998), dec!(1.002)),
            (dec!(1.000), dec!(1.008), dec!(0.999), dec!(1.005)),
            (dec!(1.000), dec!(1.010), dec!(1.000), dec!(1.008)),
        ];
        let pool = vec![slot; 30];
        let res = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            1_000,
            19,
            LatencyModel::spec_defaults(),
        );
        // p_target should dominate p_stop on a drifting-up pool.
        assert!(
            res.p_target > res.p_stop,
            "buy on up-drift: p_target={} p_stop={}",
            res.p_target,
            res.p_stop
        );
    }

    // SPEC §13 step 3: "A bar touching both counts as a stop." Construct
    // a pool where every bar's range spans both stop AND target. The
    // outcome must overwhelmingly be stops.
    #[test]
    fn bar_touching_both_counts_as_stop() {
        // Huge-range bar: from 0.9 to 1.1 of the previous close. Entry
        // 100, stop 95, target 105. At prev_close = 100 the bar's range
        // is [90, 110] — touches both. Must classify as stop.
        let slot = vec![(dec!(1.000), dec!(1.100), dec!(0.900), dec!(1.000))];
        let pool = vec![slot; 30];
        let res = monte_carlo(
            &pool,
            dec!(100),
            dec!(95),
            dec!(105),
            Side::Buy,
            1,
            500,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(
            res.p_target,
            dec!(0),
            "must not credit target on both-touch"
        );
        assert_eq!(res.p_stop, dec!(1), "every replay must register as stop");
    }

    // Invalid geometry returns a zeroed result rather than panicking.
    #[test]
    fn invalid_geometry_returns_zeroes() {
        let pool = flat_pool(10);
        let res = monte_carlo(
            &pool,
            dec!(100),
            dec!(100), // entry == stop → denom = 0
            dec!(110),
            Side::Buy,
            10,
            100,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(res.avg_r, dec!(0));
        assert_eq!(res.p_target + res.p_stop + res.p_neither, dec!(0));
    }

    // Irwin-Hall latency sampler stays within [0, u32::MAX] and, over
    // many draws, clusters near the mean.
    #[test]
    fn latency_sampler_is_centred() {
        let mut rng = ChaCha8Rng::seed_from_u64(19);
        let model = LatencyModel::spec_defaults(); // mean 1500, std 400
        let mut sum: u64 = 0;
        let n = 2_000;
        for _ in 0..n {
            sum += u64::from(sample_latency_ms(&mut rng, model));
        }
        let mean = sum / n;
        // Within 100 ms of target mean on 2k draws — loose so the test
        // doesn't go flaky under a different seed.
        assert!((1400..=1600).contains(&mean), "mean = {mean}");
    }

    #[test]
    fn empty_pool_or_zero_replays_returns_zeroes() {
        let empty: Vec<Vec<(Decimal, Decimal, Decimal, Decimal)>> = Vec::new();
        let res = monte_carlo(
            &empty,
            dec!(100),
            dec!(95),
            dec!(110),
            Side::Buy,
            10,
            100,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(res.avg_r, dec!(0));

        let pool = flat_pool(5);
        let res = monte_carlo(
            &pool,
            dec!(100),
            dec!(95),
            dec!(110),
            Side::Buy,
            10,
            0,
            19,
            LatencyModel::spec_defaults(),
        );
        assert_eq!(res.avg_r, dec!(0));
    }

    // Reproducibility of the sort that PHASE2 exit criterion 4 calls for:
    // two entire McResults serialised are byte-for-byte identical.
    #[test]
    fn byte_equality_of_two_runs_is_provable() {
        let pool = vec![
            vec![
                (dec!(1.000), dec!(1.010), dec!(0.990), dec!(1.002)),
                (dec!(1.000), dec!(1.003), dec!(0.997), dec!(0.999)),
            ];
            30
        ];
        let latency = LatencyModel::spec_defaults();
        let r1 = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            15,
            300,
            19,
            latency,
        );
        let r2 = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            15,
            300,
            19,
            latency,
        );
        let b1 = serde_json::to_vec(&r1).unwrap();
        let b2 = serde_json::to_vec(&r2).unwrap();
        assert_eq!(b1, b2, "two runs, same seed: bytes must match exactly");
    }

    // SPEC §13 SEEDING — "per-replay seeding is order-independent:
    // single-threaded and parallel produce the same bytes". This test
    // is the one that makes that claim enforceable. `monte_carlo` itself
    // stays single-threaded for now; the test runs the per-replay
    // closure both sequentially and with rayon, aggregates each result
    // in replay-index order, and compares the serialised McResults byte
    // for byte. Phase 3 can flip the public API to par_iter without
    // re-litigating determinism.
    #[test]
    fn sequential_and_parallel_produce_identical_bytes() {
        use rayon::prelude::*;

        let pool = vec![
            vec![
                (dec!(1.0000), dec!(1.0015), dec!(0.9990), dec!(1.0005)),
                (dec!(1.0000), dec!(1.0005), dec!(0.9980), dec!(0.9995)),
                (dec!(1.0000), dec!(1.0020), dec!(0.9995), dec!(1.0010)),
            ];
            30
        ];
        let entry = dec!(3677);
        let stop = dec!(3670);
        let target = dec!(3695);
        let side = Side::Buy;
        let bars = 25;
        let replays = 500;
        let seed = 19;
        let latency = LatencyModel::spec_defaults();
        let r_denom = entry - stop;

        let seeds: Vec<u64> = (0..replays).map(|i| derive_replay_seed(seed, i)).collect();

        let seq: Vec<ReplayOutcome> = seeds
            .iter()
            .map(|&s| run_replay(&pool, entry, stop, target, side, bars, r_denom, s, latency))
            .collect();
        let par: Vec<ReplayOutcome> = seeds
            .par_iter()
            .map(|&s| run_replay(&pool, entry, stop, target, side, bars, r_denom, s, latency))
            .collect();

        // Replay-by-replay identity first — sharper failure than comparing
        // only the aggregated result.
        assert_eq!(seq, par, "per-replay outcomes must match across threads");

        // And the aggregated McResult bytes match.
        let agg_seq = aggregate(&seq, replays);
        let agg_par = aggregate(&par, replays);
        let b_seq = serde_json::to_vec(&agg_seq).unwrap();
        let b_par = serde_json::to_vec(&agg_par).unwrap();
        assert_eq!(b_seq, b_par, "aggregated bytes must match across threads");
    }

    // Different `replay_index` values mixed with the same base seed must
    // produce different streams — the golden-ratio mix is not a no-op.
    #[test]
    fn derive_replay_seed_decorrelates_adjacent_indices() {
        let s0 = derive_replay_seed(19, 0);
        let s1 = derive_replay_seed(19, 1);
        let s2 = derive_replay_seed(19, 2);
        assert_ne!(s0, s1);
        assert_ne!(s1, s2);
        assert_ne!(s0, s2);
        // Index 0 maps to the base seed verbatim (XOR with 0).
        assert_eq!(s0, 19);
    }
}
