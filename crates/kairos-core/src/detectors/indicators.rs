//! SPEC §10 — streaming indicators, no lookahead.
//!
//! Output index `i` uses only `bars[0..=i]` (or `values[0..=i]` for SMA).
//! These are inputs to filters, not signals in their own right.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::model::Candle;

/// Average True Range with Wilder smoothing (SPEC §10).
///
/// ```text
/// tr[i]  = max(high-low, |high - prev_close|, |low - prev_close|)
/// atr[0..period-1] = None
/// atr[period-1]    = mean(tr[0..period])
/// atr[i]           = (atr[i-1] * (period-1) + tr[i]) / period
/// ```
///
/// `tr[0]` degenerates to `high[0] - low[0]` because there is no
/// `prev_close`.
#[must_use]
pub fn atr(bars: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let mut out = vec![None; bars.len()];
    if period == 0 || bars.len() < period {
        return out;
    }

    let trs: Vec<Decimal> = bars
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let range = b.high - b.low;
            if i == 0 {
                range
            } else {
                let prev_close = bars[i - 1].close;
                let up = (b.high - prev_close).abs();
                let dn = (b.low - prev_close).abs();
                range.max(up).max(dn)
            }
        })
        .collect();

    // Initial ATR as the simple mean of the first `period` true ranges.
    let period_dec = Decimal::from(period);
    let sum: Decimal = trs[0..period].iter().sum();
    let mut running = sum / period_dec;
    out[period - 1] = Some(running);

    // Wilder recursion for the rest.
    let period_minus_1 = Decimal::from(period - 1);
    for (i, _) in trs.iter().enumerate().skip(period) {
        running = (running * period_minus_1 + trs[i]) / period_dec;
        out[i] = Some(running);
    }

    out
}

/// Exponential Moving Average on closes.
///
/// Seeded with the simple mean of the first `period` closes, then
/// `ema[i] = alpha * close[i] + (1-alpha) * ema[i-1]` with
/// `alpha = 2 / (period + 1)`.
#[must_use]
pub fn ema(bars: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let mut out = vec![None; bars.len()];
    if period == 0 || bars.len() < period {
        return out;
    }
    let period_dec = Decimal::from(period);
    let alpha = dec!(2) / (period_dec + dec!(1));
    let one_minus = dec!(1) - alpha;
    let sum: Decimal = bars[0..period].iter().map(|b| b.close).sum();
    let mut running = sum / period_dec;
    out[period - 1] = Some(running);
    for (i, b) in bars.iter().enumerate().skip(period) {
        running = alpha * b.close + one_minus * running;
        out[i] = Some(running);
    }
    out
}

/// Wilder RSI on closes.
///
/// ```text
/// gain[i]     = max(close[i] - close[i-1], 0)
/// loss[i]     = max(close[i-1] - close[i], 0)
/// avg_gain[period] = mean(gain[1..=period])          (same for loss)
/// avg_gain[i] = (avg_gain[i-1] * (period-1) + gain[i]) / period
/// rs          = avg_gain / avg_loss
/// rsi         = 100 - 100 / (1 + rs)
/// ```
///
/// When `avg_loss == 0` the result is 100.
#[must_use]
pub fn rsi(bars: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let mut out = vec![None; bars.len()];
    if period == 0 || bars.len() < period + 1 {
        return out;
    }

    let n = bars.len();
    let mut gains: Vec<Decimal> = vec![dec!(0); n];
    let mut losses: Vec<Decimal> = vec![dec!(0); n];
    for i in 1..n {
        let diff = bars[i].close - bars[i - 1].close;
        if diff > dec!(0) {
            gains[i] = diff;
        } else if diff < dec!(0) {
            losses[i] = -diff;
        }
    }

    let period_dec = Decimal::from(period);
    let period_minus_1 = Decimal::from(period - 1);

    let mut avg_gain: Decimal = gains[1..=period].iter().sum::<Decimal>() / period_dec;
    let mut avg_loss: Decimal = losses[1..=period].iter().sum::<Decimal>() / period_dec;
    out[period] = Some(rsi_from(avg_gain, avg_loss));

    for i in (period + 1)..n {
        avg_gain = (avg_gain * period_minus_1 + gains[i]) / period_dec;
        avg_loss = (avg_loss * period_minus_1 + losses[i]) / period_dec;
        out[i] = Some(rsi_from(avg_gain, avg_loss));
    }

    out
}

fn rsi_from(avg_gain: Decimal, avg_loss: Decimal) -> Decimal {
    if avg_loss == dec!(0) {
        return dec!(100);
    }
    let rs = avg_gain / avg_loss;
    dec!(100) - (dec!(100) / (dec!(1) + rs))
}

/// Average Directional Index (Wilder).
///
/// Used by the market-regime classifier (SPEC §12): `adx > 25` ⇒ Trending.
///
/// ```text
/// up_move   = high[i] - high[i-1]
/// down_move = low[i-1] - low[i]
/// +dm[i] = up_move   if up_move > down_move and up_move > 0, else 0
/// -dm[i] = down_move if down_move > up_move and down_move > 0, else 0
/// tr[i]  = max(high-low, |high-prev_close|, |low-prev_close|)
///
/// Wilder-smooth +dm, -dm, tr over `period` bars. Then:
/// +di = 100 * smoothed_+dm / smoothed_tr
/// -di = 100 * smoothed_-dm / smoothed_tr
/// dx  = 100 * |+di - -di| / (+di + -di)
/// adx = Wilder-smooth(dx, period)
/// ```
///
/// The first valid `adx[i]` lands at `i = 2*period` (one `period` for the
/// DM/TR seed, one more for ADX's own seed). Streaming, no lookahead.
#[must_use]
pub fn adx(bars: &[Candle], period: usize) -> Vec<Option<Decimal>> {
    let n = bars.len();
    let mut out = vec![None; n];
    if period == 0 || n < 2 * period {
        return out;
    }

    // Per-bar +DM, -DM, TR. Index 0 has no predecessor so all three are 0.
    let mut plus_dm = vec![dec!(0); n];
    let mut minus_dm = vec![dec!(0); n];
    let mut tr = vec![dec!(0); n];
    for i in 1..n {
        let up = bars[i].high - bars[i - 1].high;
        let dn = bars[i - 1].low - bars[i].low;
        if up > dn && up > dec!(0) {
            plus_dm[i] = up;
        }
        if dn > up && dn > dec!(0) {
            minus_dm[i] = dn;
        }
        let range = bars[i].high - bars[i].low;
        let up_tr = (bars[i].high - bars[i - 1].close).abs();
        let dn_tr = (bars[i].low - bars[i - 1].close).abs();
        tr[i] = range.max(up_tr).max(dn_tr);
    }

    // Wilder smoothing: sum of first `period` values (starting at i=1), then
    // recursion `s[i] = s[i-1] - s[i-1]/period + x[i]`.
    let period_dec = Decimal::from(period);
    let mut s_plus: Decimal = plus_dm[1..=period].iter().sum();
    let mut s_minus: Decimal = minus_dm[1..=period].iter().sum();
    let mut s_tr: Decimal = tr[1..=period].iter().sum();

    // DX series — computed per bar from smoothed components, starting at
    // index `period`.
    let mut dx = vec![None; n];
    let compute_dx = |s_plus: Decimal, s_minus: Decimal, s_tr: Decimal| -> Option<Decimal> {
        if s_tr == dec!(0) {
            return None;
        }
        let plus_di = dec!(100) * s_plus / s_tr;
        let minus_di = dec!(100) * s_minus / s_tr;
        let denom = plus_di + minus_di;
        if denom == dec!(0) {
            return Some(dec!(0));
        }
        Some(dec!(100) * (plus_di - minus_di).abs() / denom)
    };
    dx[period] = compute_dx(s_plus, s_minus, s_tr);

    for i in (period + 1)..n {
        s_plus = s_plus - s_plus / period_dec + plus_dm[i];
        s_minus = s_minus - s_minus / period_dec + minus_dm[i];
        s_tr = s_tr - s_tr / period_dec + tr[i];
        dx[i] = compute_dx(s_plus, s_minus, s_tr);
    }

    // ADX = Wilder smoothing of DX. Seed at index `2*period - 1` with the
    // mean of DX over [period, 2*period - 1] (exactly `period` values).
    // Skip entries where dx is None (s_tr was zero — extremely flat
    // regime): treat as 0 so the seed is stable.
    let seed_start = period;
    let seed_end = 2 * period - 1; // inclusive
    let seed_sum: Decimal = (seed_start..=seed_end)
        .map(|i| dx[i].unwrap_or(dec!(0)))
        .sum();
    let mut running = seed_sum / period_dec;
    out[seed_end] = Some(running);

    let period_minus_1 = Decimal::from(period - 1);
    for i in (seed_end + 1)..n {
        let d = dx[i].unwrap_or(dec!(0));
        running = (running * period_minus_1 + d) / period_dec;
        out[i] = Some(running);
    }
    out
}

/// Simple Moving Average over a flat slice of Decimals.
#[must_use]
pub fn sma(values: &[Decimal], period: usize) -> Vec<Option<Decimal>> {
    let mut out = vec![None; values.len()];
    if period == 0 || values.len() < period {
        return out;
    }
    let period_dec = Decimal::from(period);
    // Rolling sum keeps the operation O(n) without any floating divisions.
    let mut window: Decimal = values[0..period].iter().sum();
    out[period - 1] = Some(window / period_dec);
    for i in period..values.len() {
        window = window + values[i] - values[i - period];
        out[i] = Some(window / period_dec);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn mk(h: Decimal, l: Decimal, c: Decimal) -> Candle {
        Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
            open: c,
            high: h,
            low: l,
            close: c,
            volume: dec!(0),
            closed: true,
        }
    }

    // Hand-computed reference — recorded in the test body so anyone can
    // verify with pen and paper against SPEC §10.
    //
    //   bar | H   L   C   | tr
    //    0  | 100  90  90 | 10
    //    1  | 100  90  90 | max(10, |100-90|, |90-90|) = 10
    //    2  |  95  85  95 | max(10, | 95-90|, |85-90|) = 10
    //    3  | 100  80  85 | max(20, |100-95|, |80-95|) = 20
    //    4  |  90  80  85 | max(10, | 90-85|, |80-85|) = 10
    //
    // period = 2:
    //   atr[0] = None
    //   atr[1] = mean(tr[0..2]) = (10+10)/2 = 10
    //   atr[2] = (atr[1]*1 + tr[2]) / 2 = (10+10)/2 = 10
    //   atr[3] = (10 + 20)/2 = 15
    //   atr[4] = (15 + 10)/2 = 12.5
    #[test]
    fn atr_matches_handcomputed_reference() {
        let bars = vec![
            mk(dec!(100), dec!(90), dec!(90)),
            mk(dec!(100), dec!(90), dec!(90)),
            mk(dec!(95), dec!(85), dec!(95)),
            mk(dec!(100), dec!(80), dec!(85)),
            mk(dec!(90), dec!(80), dec!(85)),
        ];
        let got = atr(&bars, 2);
        assert_eq!(got[0], None);
        assert_eq!(got[1], Some(dec!(10)));
        assert_eq!(got[2], Some(dec!(10)));
        assert_eq!(got[3], Some(dec!(15)));
        assert_eq!(got[4], Some(dec!(12.5)));
    }

    #[test]
    fn atr_short_input_is_all_none() {
        let bars = vec![mk(dec!(100), dec!(90), dec!(95))];
        let got = atr(&bars, 14);
        assert!(got.iter().all(|v| v.is_none()));
    }

    #[test]
    fn atr_uses_only_past_bars_streaming() {
        // If evaluating at index i peeked ahead, lengthening the series
        // would change atr at earlier indices. Prove it doesn't.
        let bars = vec![
            mk(dec!(100), dec!(90), dec!(90)),
            mk(dec!(100), dec!(90), dec!(90)),
            mk(dec!(95), dec!(85), dec!(95)),
            mk(dec!(100), dec!(80), dec!(85)),
            mk(dec!(90), dec!(80), dec!(85)),
        ];
        let full = atr(&bars, 2);
        for n in 2..=bars.len() {
            let partial = atr(&bars[0..n], 2);
            for i in 0..n {
                assert_eq!(partial[i], full[i], "atr drift at n={n} i={i}");
            }
        }
    }

    #[test]
    fn sma_flat_rolling_window_matches_by_hand() {
        let values = vec![dec!(1), dec!(2), dec!(3), dec!(4), dec!(5)];
        let got = sma(&values, 3);
        //   sma[0..2] = None
        //   sma[2] = (1+2+3)/3 = 2
        //   sma[3] = (2+3+4)/3 = 3
        //   sma[4] = (3+4+5)/3 = 4
        assert_eq!(
            got,
            vec![None, None, Some(dec!(2)), Some(dec!(3)), Some(dec!(4))]
        );
    }

    #[test]
    fn ema_seed_is_simple_mean_then_recursive() {
        // period = 3, closes = 1,2,3,4,5
        // alpha = 2 / 4 = 0.5
        // seed  = (1+2+3)/3 = 2
        // ema[3] = 0.5*4 + 0.5*2 = 3
        // ema[4] = 0.5*5 + 0.5*3 = 4
        let bars: Vec<Candle> = [1, 2, 3, 4, 5]
            .iter()
            .map(|&v| mk(Decimal::from(v), Decimal::from(v), Decimal::from(v)))
            .collect();
        let got = ema(&bars, 3);
        assert_eq!(got[0], None);
        assert_eq!(got[1], None);
        assert_eq!(got[2], Some(dec!(2)));
        assert_eq!(got[3], Some(dec!(3)));
        assert_eq!(got[4], Some(dec!(4)));
    }

    #[test]
    fn rsi_monotonic_rally_is_saturated() {
        // All gains, no losses — avg_loss == 0 everywhere after warmup,
        // so RSI = 100. Per Wilder convention.
        let bars: Vec<Candle> = (1..=20)
            .map(|v| mk(Decimal::from(v), Decimal::from(v), Decimal::from(v)))
            .collect();
        let got = rsi(&bars, 14);
        assert_eq!(got[14], Some(dec!(100)));
        assert_eq!(got[19], Some(dec!(100)));
    }

    #[test]
    fn rsi_mixed_series_stays_in_bounds() {
        let closes: Vec<i32> = vec![
            10, 11, 10, 12, 11, 13, 12, 14, 13, 15, 14, 16, 15, 17, 16, 18, 17,
        ];
        let bars: Vec<Candle> = closes
            .iter()
            .map(|&v| mk(Decimal::from(v), Decimal::from(v), Decimal::from(v)))
            .collect();
        let got = rsi(&bars, 14);
        let last = got.last().unwrap().unwrap();
        assert!(
            last > dec!(0) && last < dec!(100),
            "rsi out of range: {last}"
        );
    }

    #[test]
    fn sma_short_input_is_all_none() {
        assert!(sma(&[dec!(1), dec!(2)], 3).iter().all(|v| v.is_none()));
    }

    // ADX on a monotonic uptrend should saturate high. A strictly-rising
    // series has +DM>0 and -DM=0 at every bar after the first, so +DI is
    // large, -DI is zero, and DX = 100 on every step. ADX's Wilder seed
    // over fourteen DX values of 100 is 100, so ADX should be 100 once it
    // becomes valid.
    #[test]
    fn adx_on_monotonic_trend_is_saturated() {
        let bars: Vec<Candle> = (1..=40)
            .map(|v| mk(Decimal::from(v), Decimal::from(v), Decimal::from(v)))
            .collect();
        let got = adx(&bars, 14);
        // First valid index is 2*period - 1 = 27.
        assert!(got[26].is_none(), "too early: {:?}", got[26]);
        let v = got[27].expect("adx at 2*period - 1 should be some");
        assert_eq!(v, dec!(100));
        // And it stays saturated.
        let last = got[39].unwrap();
        assert_eq!(last, dec!(100));
    }

    // Flat series: no high/low movement, so +DM = -DM = 0, TR = 0. The
    // division-by-zero guard returns None for DX entries and the ADX seed
    // averages zeros → ADX = 0.
    #[test]
    fn adx_on_flat_series_is_zero() {
        let bars: Vec<Candle> = (0..40)
            .map(|_| mk(dec!(100), dec!(100), dec!(100)))
            .collect();
        let got = adx(&bars, 14);
        assert_eq!(got[27], Some(dec!(0)));
    }

    #[test]
    fn adx_short_input_is_all_none() {
        let bars: Vec<Candle> = (0..20)
            .map(|_| mk(dec!(100), dec!(99), dec!(99.5)))
            .collect();
        let got = adx(&bars, 14);
        assert!(got.iter().all(|v| v.is_none()));
    }

    // The no-lookahead check — lengthening the series must not change any
    // earlier value.
    #[test]
    fn adx_uses_only_past_bars_streaming() {
        let bars: Vec<Candle> = (1..=40)
            .map(|v| {
                let d = Decimal::from(v);
                mk(d + dec!(0.5), d - dec!(0.5), d)
            })
            .collect();
        let full = adx(&bars, 14);
        for n in 29..=bars.len() {
            let partial = adx(&bars[0..n], 14);
            for i in 0..n {
                assert_eq!(partial[i], full[i], "adx drift at n={n} i={i}");
            }
        }
    }
}
