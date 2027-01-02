//! KAIROS core — market model, detectors, simulation.
//!
//! Everything in this crate is pure Rust with no Python types, so detectors
//! stay testable under plain `cargo test`. Bindings live in `kairos-py`.
//!
//! Two rules hold throughout:
//!
//! - Prices and sizes are [`rust_decimal::Decimal`], never `f64`.
//! - No detector reads a bar that has not closed. Lookahead is the single
//!   most common defect in published strategy code, and it is invisible in
//!   a backtest.

#![forbid(unsafe_code)]

pub mod detectors;
pub mod model;
pub mod scoring;
pub mod sim;
pub mod state;

/// Crate version, surfaced through the Python module for diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Direction of a trade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    /// The opposite direction.
    #[must_use]
    pub const fn flip(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }

    /// Whether `price` is in profit relative to `entry` for this side.
    #[must_use]
    pub fn is_favourable(self, entry: rust_decimal::Decimal, price: rust_decimal::Decimal) -> bool {
        match self {
            Self::Buy => price > entry,
            Self::Sell => price < entry,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn side_flips() {
        assert_eq!(Side::Buy.flip(), Side::Sell);
        assert_eq!(Side::Sell.flip(), Side::Buy);
        assert_eq!(Side::Buy.flip().flip(), Side::Buy);
    }

    #[test]
    fn favourable_direction_is_side_dependent() {
        let entry = dec!(3677.00);
        assert!(Side::Buy.is_favourable(entry, dec!(3680.00)));
        assert!(!Side::Buy.is_favourable(entry, dec!(3670.00)));
        assert!(Side::Sell.is_favourable(entry, dec!(3670.00)));
        assert!(!Side::Sell.is_favourable(entry, dec!(3680.00)));
    }

    #[test]
    fn entry_price_is_not_favourable_to_either_side() {
        let entry = dec!(3677.00);
        assert!(!Side::Buy.is_favourable(entry, entry));
        assert!(!Side::Sell.is_favourable(entry, entry));
    }

    #[test]
    fn decimal_arithmetic_is_exact() {
        // The reason this crate bans f64. In binary floating point,
        // 0.1 + 0.2 != 0.3. Accumulated over position sizing, that drifts.
        let a = dec!(0.1);
        let b = dec!(0.2);
        assert_eq!(a + b, dec!(0.3));
    }

    #[test]
    fn lot_rounding_floors_to_broker_step() {
        // 0.0237 lots must become 0.02, never 0.03 — rounding up breaches
        // the risk budget silently.
        let raw = dec!(0.0237);
        let step = dec!(0.01);
        let floored = (raw / step).floor() * step;
        assert_eq!(floored, dec!(0.02));
    }
}
