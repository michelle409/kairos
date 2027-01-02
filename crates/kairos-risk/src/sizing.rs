//! SPEC §16.1 — risk-engine sizing.
//!
//! ```text
//! risk  = base_pct                                   // 0.007
//! risk *= 1 + 0.8 * (atr / sma(atr, 200) - 1)        // volatility regime
//! risk  = clamp(risk, min_pct, max_pct)              // 0.003 .. 0.020
//! risk *= context_quality                            // weekday × hour
//! risk *= drawdown_guard()                           // shrinks from peak
//! risk *= safety_factor                              // 0.5
//!
//! risk_money = equity * risk                         // equity, not balance
//! lots_raw   = risk_money / (stop_distance * contract_value)
//! lots       = floor(lots_raw / lot_step) * lot_step
//!
//! if lots < broker_min { Reject::BelowMinimum }       // NEVER round up
//! ```
//!
//! Two properties are non-negotiable:
//!
//! - **The final size check is a rejection, never a round-up** (PHASE2
//!   pitfall 6). Rounding 0.008 up to 0.01 breaches the risk budget
//!   silently — the entire reason this function returns `Result`.
//! - **Stop distance is measured from the WORST price in any range**
//!   (SPEC §26.2). Sizing from the best price and filling at the worst
//!   silently over-risks the account. Sizing from the worst price and
//!   filling at the best merely comes in under budget — the only
//!   acceptable direction for real money.

use kairos_core::Side;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Parameters for a single sizing call.
#[derive(Debug, Clone)]
pub struct SizingInputs {
    pub side: Side,
    /// Entry price range `[low, high]`. A single-price signal uses
    /// `entry_low == entry_high`. See SPEC §26 for ladder context.
    pub entry_low: Decimal,
    pub entry_high: Decimal,
    /// Stop price (absolute). Signed as-of `side`: for a Buy the stop is
    /// below the entry, for a Sell above.
    pub stop: Decimal,
    /// Account equity — NOT balance (SPEC §16.1).
    pub equity: Decimal,
    /// ATR at the signalling bar; used with `atr_sma_200` for the
    /// volatility scaler. If either is absent or zero, the scaler
    /// degrades to 1.0.
    pub atr: Decimal,
    pub atr_sma_200: Decimal,
    /// Context quality multiplier (SPEC §16.1). Weekday-by-hour table.
    pub context_quality: Decimal,
    /// Drawdown guard multiplier — shrinks with distance from the
    /// equity peak.
    pub drawdown_guard: Decimal,
    /// Safety factor (SPEC §16.1 default 0.5).
    pub safety_factor: Decimal,
    /// Base risk as a fraction of equity (SPEC default 0.007).
    pub base_pct: Decimal,
    pub min_pct: Decimal,
    pub max_pct: Decimal,
    /// Volatility scaler coefficient (SPEC default 0.8).
    pub vol_scaler_k: Decimal,
    /// Contract value (USD per lot per $1 move). For XAUUSD on most
    /// brokers this is 100.
    pub contract_value: Decimal,
    /// Broker minimum tradable size and the step between sizes.
    pub broker_min: Decimal,
    pub lot_step: Decimal,
}

/// The size decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizingOutput {
    pub lots: Decimal,
    /// The risk percentage actually used — useful for the journal row.
    pub risk_pct: Decimal,
    /// The stop distance in USD (from the worst price).
    pub stop_distance: Decimal,
    /// Raw lots before flooring to the broker step. Journalled so the
    /// size gap is visible when post-hoc auditing a rejection.
    pub lots_raw: Decimal,
}

/// Reasons the risk engine refuses to size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizingError {
    #[error("stop is not on the correct side of entry for the trade direction")]
    InvalidGeometry,
    #[error("computed lot size is below the broker minimum — reject, never round up")]
    BelowMinimum,
    #[error("equity, ATR or contract_value is non-positive")]
    NonPositiveInput,
}

/// Compute the effective risk percentage BEFORE converting to lots.
///
/// Broken out so the risk engine can journal the exact multipliers that
/// produced the size (SPEC §21.2 journal).
#[must_use]
pub fn compute_risk_pct(inputs: &SizingInputs) -> Decimal {
    let mut risk = inputs.base_pct;
    // Volatility scaler: only applies when atr_sma_200 is positive.
    if inputs.atr_sma_200 > dec!(0) {
        let ratio = inputs.atr / inputs.atr_sma_200 - dec!(1);
        risk *= dec!(1) + inputs.vol_scaler_k * ratio;
    }
    // Clamp to the policy band before the discretionary multipliers.
    if risk < inputs.min_pct {
        risk = inputs.min_pct;
    }
    if risk > inputs.max_pct {
        risk = inputs.max_pct;
    }
    // Context, drawdown guard, safety factor.
    risk *= inputs.context_quality;
    risk *= inputs.drawdown_guard;
    risk *= inputs.safety_factor;
    risk
}

/// Worst price in the range for the trade direction (SPEC §26.2).
///
/// - Buy: the HIGHEST price — farthest from the stop below.
/// - Sell: the LOWEST price — farthest from the stop above.
///
/// Sizing off the worst price means a fill at the best end comes in
/// UNDER budget. The opposite ordering silently breaches the risk cap.
#[must_use]
pub fn worst_entry_for(side: Side, entry_low: Decimal, entry_high: Decimal) -> Decimal {
    let (lo, hi) = if entry_low <= entry_high {
        (entry_low, entry_high)
    } else {
        (entry_high, entry_low)
    };
    match side {
        Side::Buy => hi,
        Side::Sell => lo,
    }
}

/// Size a position.
///
/// Returns [`SizingError::BelowMinimum`] when the floor-to-step result
/// is smaller than `broker_min`. That is the SPEC-mandated reject path —
/// the caller must NOT recover by rounding up.
pub fn size(inputs: &SizingInputs) -> Result<SizingOutput, SizingError> {
    // Sanity gates.
    if inputs.equity <= dec!(0)
        || inputs.contract_value <= dec!(0)
        || inputs.lot_step <= dec!(0)
        || inputs.broker_min <= dec!(0)
    {
        return Err(SizingError::NonPositiveInput);
    }

    let worst = worst_entry_for(inputs.side, inputs.entry_low, inputs.entry_high);
    let stop_distance = match inputs.side {
        Side::Buy => worst - inputs.stop,
        Side::Sell => inputs.stop - worst,
    };
    if stop_distance <= dec!(0) {
        return Err(SizingError::InvalidGeometry);
    }

    let risk_pct = compute_risk_pct(inputs);
    let risk_money = inputs.equity * risk_pct;
    let lots_raw = risk_money / (stop_distance * inputs.contract_value);
    let lots = (lots_raw / inputs.lot_step).floor() * inputs.lot_step;

    if lots < inputs.broker_min {
        return Err(SizingError::BelowMinimum);
    }

    Ok(SizingOutput {
        lots,
        risk_pct,
        stop_distance,
        lots_raw,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xau_defaults(side: Side, entry: Decimal, stop: Decimal) -> SizingInputs {
        SizingInputs {
            side,
            entry_low: entry,
            entry_high: entry,
            stop,
            equity: dec!(10_000),
            atr: dec!(2.0),
            atr_sma_200: dec!(2.0), // ratio = 1 → vol scaler = 1.0
            context_quality: dec!(1.0),
            drawdown_guard: dec!(1.0),
            safety_factor: dec!(0.5),
            base_pct: dec!(0.007),
            min_pct: dec!(0.003),
            max_pct: dec!(0.020),
            vol_scaler_k: dec!(0.8),
            contract_value: dec!(100),
            broker_min: dec!(0.01),
            lot_step: dec!(0.01),
        }
    }

    // Baseline sanity — the worked example with defaults returns a
    // reasonable size. Equity 10k, risk 0.007 * 0.5 = 0.0035, risk $35.
    // Stop 7 USD, contract value 100, raw = 35 / 700 = 0.05. Floored to
    // 0.01 step → 0.05.
    #[test]
    fn happy_path_sizes_reasonably() {
        let i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        let out = size(&i).unwrap();
        assert_eq!(out.lots, dec!(0.05));
        assert_eq!(out.stop_distance, dec!(7));
        assert_eq!(out.risk_pct, dec!(0.0035));
    }

    // PHASE2 pitfall 6 / SPEC §16: below broker_min is REJECTED, never
    // rounded up. Construct an equity so the raw size lands at 0.005 —
    // below the 0.01 minimum. It MUST come back as BelowMinimum, not
    // silently become 0.01.
    #[test]
    fn below_minimum_rejects_never_rounds_up() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.equity = dec!(1_000); // risk $3.5; raw = 3.5/700 = 0.005
        let err = size(&i).unwrap_err();
        assert_eq!(err, SizingError::BelowMinimum);
    }

    // SPEC §26.2 — stop distance measured from the WORST price.
    // buy 3000-3004, stop 2990:
    //   worst = 3004 -> stop distance 14 -> fewer lots
    //   (sizing off 3000 would be 10 and over-risk the account)
    #[test]
    fn sizing_from_range_uses_worst_price_buy() {
        let mut i = xau_defaults(Side::Buy, dec!(3000), dec!(2990));
        i.entry_low = dec!(3000);
        i.entry_high = dec!(3004);
        i.equity = dec!(20_000); // scale so both branches clear the min
        let out = size(&i).unwrap();
        assert_eq!(
            out.stop_distance,
            dec!(14),
            "must use the worst (highest) buy entry"
        );
        // Contrast: if we erroneously sized off 3000 the stop_distance
        // would be 10 — this path must NOT be reachable.
        assert_ne!(out.stop_distance, dec!(10));
    }

    #[test]
    fn sizing_from_range_uses_worst_price_sell() {
        // sell 3000-3004, stop 3020:
        //   worst = 3000 -> stop distance 20
        //   best = 3004 -> stop distance 16 (never used)
        let mut i = xau_defaults(Side::Sell, dec!(3004), dec!(3020));
        i.entry_low = dec!(3000);
        i.entry_high = dec!(3004);
        i.equity = dec!(20_000);
        let out = size(&i).unwrap();
        assert_eq!(
            out.stop_distance,
            dec!(20),
            "must use the worst (lowest) sell entry"
        );
    }

    #[test]
    fn floor_never_rounds_up_on_step_boundary() {
        // Construct an equity such that lots_raw = 0.0237 → floors to
        // 0.02, never 0.03 (SPEC §0.7 / PHASE2 pitfall 6).
        // risk * equity / (stop * cv) = 0.0237
        // 0.0035 * equity / (7 * 100) = 0.0237 -> equity = 4740
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.equity = dec!(4740);
        let out = size(&i).unwrap();
        assert_eq!(out.lots, dec!(0.02), "0.0237 must floor to 0.02");
    }

    // Invalid geometry: buy with stop ABOVE entry.
    #[test]
    fn invalid_geometry_rejects() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3680));
        i.equity = dec!(10_000);
        assert_eq!(size(&i).unwrap_err(), SizingError::InvalidGeometry);
    }

    // Non-positive equity / contract value / broker_min.
    #[test]
    fn non_positive_inputs_rejected() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.equity = dec!(0);
        assert_eq!(size(&i).unwrap_err(), SizingError::NonPositiveInput);

        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.contract_value = dec!(0);
        assert_eq!(size(&i).unwrap_err(), SizingError::NonPositiveInput);

        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.broker_min = dec!(0);
        assert_eq!(size(&i).unwrap_err(), SizingError::NonPositiveInput);
    }

    // Volatility scaler: ATR twice the long-run mean doubles the first-
    // stage risk (modulo the clamp).
    // risk = base * (1 + 0.8*(2 - 1)) = 0.007 * 1.8 = 0.0126. Under max.
    // After safety factor 0.5: 0.0063.
    #[test]
    fn vol_scaler_raises_risk_within_clamp() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.atr = dec!(4);
        i.atr_sma_200 = dec!(2);
        let out = size(&i).unwrap();
        assert_eq!(out.risk_pct, dec!(0.0063));
    }

    // Clamp enforces the upper band. ATR 10x the mean would otherwise
    // push risk to 0.007 * (1 + 0.8*9) = 0.0574, way over max=0.02.
    #[test]
    fn vol_scaler_is_clamped_to_max() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.atr = dec!(20);
        i.atr_sma_200 = dec!(2);
        let out = size(&i).unwrap();
        // 0.02 * 0.5 safety = 0.01.
        assert_eq!(out.risk_pct, dec!(0.01));
    }

    // Context and drawdown multipliers are composable.
    #[test]
    fn context_and_drawdown_scale_final_risk() {
        let mut i = xau_defaults(Side::Buy, dec!(3677), dec!(3670));
        i.context_quality = dec!(0.75);
        i.drawdown_guard = dec!(0.5); // SPEC tier at half-size
        let out = size(&i).unwrap();
        // 0.007 * 1.0 (vol) * 0.75 * 0.5 * 0.5 = 0.00131
        assert_eq!(out.risk_pct, dec!(0.001312500000));
    }

    // Worst-price helper — symmetric for Buy and Sell.
    #[test]
    fn worst_entry_is_side_correct() {
        assert_eq!(
            worst_entry_for(Side::Buy, dec!(3000), dec!(3004)),
            dec!(3004)
        );
        assert_eq!(
            worst_entry_for(Side::Buy, dec!(3004), dec!(3000)),
            dec!(3004),
            "worst still resolves under swapped inputs"
        );
        assert_eq!(
            worst_entry_for(Side::Sell, dec!(3000), dec!(3004)),
            dec!(3000)
        );
    }

    // SPEC §26 worked example: 3000-3004 entry, 2990 stop, enough equity
    // for a ladder. Stop distance is 14 (worst price = 3004), and the
    // per-leg size downstream uses broker_min as the grain. Here we just
    // check the wholesale sizing returns the correct total lots and
    // distance — the laddering itself is Step 14.
    #[test]
    fn spec_26_worked_example() {
        let mut i = xau_defaults(Side::Buy, dec!(3000), dec!(2990));
        i.entry_low = dec!(3000);
        i.entry_high = dec!(3004);
        // equity chosen so total_lots lands near 0.05.
        // risk $ = equity * 0.0035; lots = risk_$ / (14 * 100);
        // want 0.05 → risk_$ = 70 → equity = 70 / 0.0035 = 20_000.
        i.equity = dec!(20_000);
        let out = size(&i).unwrap();
        assert_eq!(out.stop_distance, dec!(14));
        assert_eq!(out.lots, dec!(0.05));
    }
}
