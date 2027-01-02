//! Benchmark of [`MarketState::advance`] at full retention, per
//! timeframe. SPEC §22.2 now requires a measured number, not an
//! estimate — the entry condition on Phase 3 — and the number decides
//! whether the current rebuild-on-every-advance implementation is
//! acceptable for the Phase 3 threshold search.
//!
//! This is an example, not a test: it runs under `--release` to give a
//! faithful number, and it prints a table a human can paste. A
//! criterion benchmark would measure the same thing with fancier stats
//! but adds a dev-dependency for information this binary already
//! surfaces.
//!
//! Usage: `cargo run --release -p kairos-core --example bench_advance`

use std::time::Instant;

use chrono::{DateTime, Duration, TimeZone, Utc};
use kairos_core::model::{Candle, Timeframe};
use kairos_core::state::{Calendar, MarketState};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

/// Retention from SPEC §22.8.
fn retention(tf: Timeframe) -> usize {
    match tf {
        Timeframe::M1 => 720,
        Timeframe::M5 => 2_880,
        Timeframe::M15 => 960,
        Timeframe::H1 => 720,
        Timeframe::H4 => 360,
        Timeframe::D1 => 120,
    }
}

/// An always-open calendar, so contiguous advance across many bars
/// never needs to be tuned around weekends or holidays. The benchmark
/// is of `advance`, not of the calendar.
#[derive(Debug)]
struct AlwaysOpen;

impl Calendar for AlwaysOpen {
    fn is_open(&self, _t: DateTime<Utc>) -> bool {
        true
    }
}

fn make_bar(ts: DateTime<Utc>, i: i64) -> Candle {
    // Non-trivial price walk so detectors do real work — a constant
    // price collapses ATR/swings/structure to nothing.
    let shift = Decimal::from((i * 7) % 41 - 20);
    let close = dec!(3_000) + shift;
    Candle {
        ts,
        open: close - dec!(0.5),
        high: close + dec!(2),
        low: close - dec!(2),
        close,
        volume: dec!(60),
        closed: true,
    }
}

fn bench_tf(tf: Timeframe, iters: usize) -> f64 {
    let cal = AlwaysOpen;
    let mut state = MarketState::new();
    let cap = retention(tf);
    let step = Duration::seconds(tf.seconds());
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 20, 0, 0).unwrap();

    // Preload to full retention so every timed advance is against a
    // full ring.
    let mut ts = start;
    for i in 1..=cap {
        ts += step;
        state
            .advance(tf, &make_bar(ts, i as i64), &cal)
            .expect("preload contiguous");
    }

    // Warm up the cache — the first few advances after preload can be
    // noticeably slower from page faults / cold allocations.
    for j in 1..=5 {
        ts += step;
        state
            .advance(tf, &make_bar(ts, (cap + j) as i64), &cal)
            .expect("warm-up contiguous");
    }

    let t0 = Instant::now();
    for j in 1..=iters {
        ts += step;
        state
            .advance(tf, &make_bar(ts, (cap + 5 + j) as i64), &cal)
            .expect("timed contiguous");
    }
    let elapsed = t0.elapsed();
    elapsed.as_secs_f64() * 1_000_000.0 / iters as f64
}

fn main() {
    let tfs = [
        Timeframe::M1,
        Timeframe::M5,
        Timeframe::M15,
        Timeframe::H1,
        Timeframe::H4,
        Timeframe::D1,
    ];
    println!("MarketState::advance at full retention");
    println!(
        "Build: release ({}), per-TF iterations: 200",
        if cfg!(debug_assertions) {
            "WITH debug_assertions — numbers are slow"
        } else {
            "no debug_assertions"
        }
    );
    println!();
    println!("| TF  | retention | µs / advance |");
    println!("|-----|-----------|--------------|");
    let mut m5_us = 0.0_f64;
    for tf in tfs {
        let us = bench_tf(tf, 200);
        if tf == Timeframe::M5 {
            m5_us = us;
        }
        println!(
            "| {:<3} | {:>9} | {:>12.1} |",
            format!("{tf:?}"),
            retention(tf),
            us
        );
    }
    println!();
    let two_year_m5_advances: f64 = 200_000.0;
    let backtest_s = two_year_m5_advances * m5_us / 1_000_000.0;
    println!(
        "Implication: 200_000 M5 advances (≈ 2-year backtest) at {m5_us:.1} µs/advance\n\
         ⇒ {backtest_s:.1} s single-pass wall time per backtest run.\n\
         Threshold search (§15) runs ~100×, so ≈ {:.1} min total if incremental\n\
         stays at this rate.",
        backtest_s * 100.0 / 60.0,
    );
}
