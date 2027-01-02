//! SPEC §12 — market regime classifier.
//!
//! ```text
//! adx      = ADX(14)
//! atr_pct  = atr / close          (available but unused in v1 classification)
//! atr_norm = atr / sma(atr, 200)
//!
//! Trending  adx > 25
//! Volatile  atr_norm > 1.5
//! Ranging   otherwise
//! ```
//!
//! Precedence is as listed: a market with ADX > 25 is trending even if
//! ATR is inflated. Regime raises the score threshold in SPEC §15, it
//! does not subtract points.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::detectors::indicators::{adx, atr, sma};
use crate::model::Candle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Regime {
    Trending,
    Ranging,
    Volatile,
}

const ADX_PERIOD: usize = 14;
const ATR_PERIOD: usize = 14;
const ATR_SMA_PERIOD: usize = 200;
const ADX_THRESHOLD: Decimal = dec!(25);
const VOL_THRESHOLD: Decimal = dec!(1.5);

/// Classify the regime of the trailing window ending at the last bar.
///
/// `lookback` trims history: only the last `lookback` bars participate.
/// The minimum to produce a non-`Ranging` result is enough to compute the
/// ATR-200 SMA — `ATR_PERIOD + ATR_SMA_PERIOD = 214` bars. With fewer
/// bars available, or when ADX/ATR/SMA are still in warmup, the function
/// returns `Ranging` as the safe default: no trend claim, no volatility
/// claim, let the threshold take its default position.
#[must_use]
pub fn classify_regime(bars: &[Candle], lookback: usize) -> Regime {
    if bars.is_empty() || lookback == 0 {
        return Regime::Ranging;
    }
    let start = bars.len().saturating_sub(lookback);
    let window = &bars[start..];
    if window.len() < ATR_PERIOD + ATR_SMA_PERIOD {
        return Regime::Ranging;
    }

    let adx_series = adx(window, ADX_PERIOD);
    let atr_series = atr(window, ATR_PERIOD);

    // SMA over the ATR values that have warmed up.
    let atr_values: Vec<Decimal> = atr_series.iter().filter_map(|v| *v).collect();
    if atr_values.len() < ATR_SMA_PERIOD {
        return Regime::Ranging;
    }
    let atr_sma_series = sma(&atr_values, ATR_SMA_PERIOD);
    let Some(latest_atr_sma) = atr_sma_series.last().and_then(|v| *v) else {
        return Regime::Ranging;
    };
    let Some(latest_atr) = atr_series.iter().rev().find_map(|v| *v) else {
        return Regime::Ranging;
    };
    if latest_atr_sma == dec!(0) {
        return Regime::Ranging;
    }

    let adx_now = adx_series.iter().rev().find_map(|v| *v);
    if let Some(a) = adx_now {
        if a > ADX_THRESHOLD {
            return Regime::Trending;
        }
    }

    let atr_norm = latest_atr / latest_atr_sma;
    if atr_norm > VOL_THRESHOLD {
        return Regime::Volatile;
    }

    Regime::Ranging
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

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

    // Build a strictly-rising series: each bar ticks up by one. The ADX
    // saturates at 100 in this construction, well above 25, so the regime
    // must classify as Trending.
    #[test]
    fn strictly_rising_series_is_trending() {
        let bars: Vec<Candle> = (1..=300)
            .map(|v| {
                let c = Decimal::from(v);
                bar(c, c + dec!(0.5), c - dec!(0.5), c)
            })
            .collect();
        assert_eq!(classify_regime(&bars, 300), Regime::Trending);
    }

    // A long flat period (low ATR, low ADX) followed by wide bars at the
    // end that pull ATR well above its long-run mean. The bars all share
    // the same high and low so +DM = -DM = 0 and ADX does not rise.
    #[test]
    fn late_volatility_spike_is_volatile() {
        // Need at least 214 bars (atr period + sma period).
        let mut bars: Vec<Candle> = Vec::new();
        // 280 quiet bars with identical OHLC — no directional movement.
        for _ in 0..280 {
            bars.push(bar(dec!(100), dec!(100.05), dec!(99.95), dec!(100)));
        }
        // 20 wide bars at the end — identical high/low, big range. ATR
        // lifts, ADX stays at zero because +DM = -DM = 0 throughout.
        for _ in 0..20 {
            bars.push(bar(dec!(100), dec!(125), dec!(75), dec!(100)));
        }
        let got = classify_regime(&bars, 300);
        assert_eq!(got, Regime::Volatile, "got {got:?}");
    }

    // The default: a long flat market classifies as Ranging.
    #[test]
    fn flat_market_is_ranging() {
        let bars: Vec<Candle> = (0..300)
            .map(|i| {
                let c = dec!(100) + Decimal::from(i % 2);
                bar(c, c + dec!(0.1), c - dec!(0.1), c)
            })
            .collect();
        assert_eq!(classify_regime(&bars, 300), Regime::Ranging);
    }

    // Insufficient history returns Ranging (safe default).
    #[test]
    fn too_few_bars_returns_ranging() {
        let bars: Vec<Candle> = (0..50)
            .map(|_| bar(dec!(100), dec!(101), dec!(99), dec!(100)))
            .collect();
        assert_eq!(classify_regime(&bars, 100), Regime::Ranging);
    }

    // Zero lookback, empty input: safe default.
    #[test]
    fn empty_and_zero_return_ranging() {
        assert_eq!(classify_regime(&[], 300), Regime::Ranging);
        let bars: Vec<Candle> = (0..300)
            .map(|_| bar(dec!(100), dec!(101), dec!(99), dec!(100)))
            .collect();
        assert_eq!(classify_regime(&bars, 0), Regime::Ranging);
    }

    // Trending precedence: if ADX is high, the regime is Trending even
    // when ATR is also elevated. A 300-bar series that rises AND is
    // volatile satisfies both conditions; Trending must win.
    #[test]
    fn trending_takes_precedence_over_volatile() {
        let bars: Vec<Candle> = (1..=300)
            .map(|v| {
                let c = Decimal::from(v);
                // Wide ranges every bar — ATR will be large. But the
                // series is strictly rising so ADX saturates.
                bar(c, c + Decimal::from(v), c - dec!(0.5), c)
            })
            .collect();
        assert_eq!(classify_regime(&bars, 300), Regime::Trending);
    }
}
