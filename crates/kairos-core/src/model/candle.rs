//! OHLC bar, timeframe, and the bar series type.
//!
//! `rust_decimal` is built without the `serde-float` feature (see
//! `Cargo.toml`). Default serialisation encodes Decimals as JSON strings,
//! which preserves both value AND scale — `0.10` survives the round trip
//! as `0.10` with scale 2, not collapsed to `0.1`.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Bar interval. Ordered from finest to coarsest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Timeframe {
    M1,
    M5,
    M15,
    H1,
    H4,
    D1,
}

impl Timeframe {
    /// Bar length in whole seconds.
    #[must_use]
    pub const fn seconds(self) -> i64 {
        match self {
            Self::M1 => 60,
            Self::M5 => 5 * 60,
            Self::M15 => 15 * 60,
            Self::H1 => 60 * 60,
            Self::H4 => 4 * 60 * 60,
            Self::D1 => 24 * 60 * 60,
        }
    }
}

/// A single OHLC bar.
///
/// `volume` is MT5 tick count, not traded volume, and must never feed
/// scoring (SPEC §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    pub ts: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    /// False while the bar is still forming. Detectors must never see one.
    pub closed: bool,
}

/// A time-ordered window of bars for a given timeframe.
///
/// Bars are oldest-first: `bars[i]` is strictly older than `bars[i+1]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    pub tf: Timeframe,
    pub bars: Vec<Candle>,
}

impl Series {
    #[must_use]
    pub fn new(tf: Timeframe, bars: Vec<Candle>) -> Self {
        Self { tf, bars }
    }

    /// The only accessor detectors may use. Excludes a trailing forming bar.
    ///
    /// A forming bar can only legitimately be the last one: bars are
    /// oldest-first and the feed closes each bar before emitting the next.
    #[must_use]
    pub fn closed(&self) -> &[Candle] {
        match self.bars.last() {
            Some(c) if !c.closed => &self.bars[..self.bars.len() - 1],
            _ => &self.bars,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn make_candle(close: Decimal, closed: bool) -> Candle {
        Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap(),
            open: dec!(3677.12),
            high: dec!(3678.34),
            low: dec!(3676.01),
            close,
            volume: dec!(123),
            closed,
        }
    }

    #[test]
    fn candle_serde_roundtrip_is_exact() {
        // 3677.12345678 has no exact f64 representation — serialising
        // through f64 would drift. Default (string) encoding keeps the
        // digits.
        let c = Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 12, 34, 56).unwrap(),
            open: dec!(3677.12345678),
            high: dec!(3680.87654321),
            low: dec!(3676.00000001),
            close: dec!(3679.99999999),
            volume: dec!(4321),
            closed: true,
        };
        let json = serde_json::to_string(&c).unwrap();
        let back: Candle = serde_json::from_str(&json).unwrap();
        assert_eq!(c, back);
        assert_eq!(c.open, back.open);
        assert_eq!(c.high, back.high);
        assert_eq!(c.low, back.low);
        assert_eq!(c.close, back.close);
    }

    // SCALE pinning — the reason the default (string) encoding matters.
    // `0.10` and `0.1` are PartialEq but their scales differ (2 vs 1).
    // A lot size rounded to a broker step must survive the journal
    // round-trip as the exact same printed string, or the risk engine and
    // broker will disagree over whether 0.01 ≠ 0.010 silently.
    #[test]
    fn candle_serde_preserves_decimal_scale() {
        let c = Candle {
            ts: Utc.with_ymd_and_hms(2027, 1, 2, 12, 34, 56).unwrap(),
            open: dec!(0.10),       // scale 2
            high: dec!(0.100),      // scale 3
            low: dec!(0.1),         // scale 1
            close: dec!(3677.0000), // scale 4
            volume: dec!(1.00),     // scale 2
            closed: true,
        };
        let json = serde_json::to_string(&c).unwrap();
        let back: Candle = serde_json::from_str(&json).unwrap();
        assert_eq!(c.open.scale(), back.open.scale(), "0.10 -> scale 2");
        assert_eq!(c.high.scale(), back.high.scale(), "0.100 -> scale 3");
        assert_eq!(c.low.scale(), back.low.scale(), "0.1 -> scale 1");
        assert_eq!(c.close.scale(), back.close.scale(), "3677.0000 -> scale 4");
        assert_eq!(c.volume.scale(), back.volume.scale(), "1.00 -> scale 2");
        // And the printed forms match exactly.
        assert_eq!(c.open.to_string(), back.open.to_string());
        assert_eq!(c.high.to_string(), back.high.to_string());
        assert_eq!(c.low.to_string(), back.low.to_string());
        assert_eq!(c.close.to_string(), back.close.to_string());
    }

    #[test]
    fn series_closed_excludes_forming_trailing_bar() {
        let bars = vec![
            make_candle(dec!(3677.00), true),
            make_candle(dec!(3678.00), true),
            make_candle(dec!(3679.00), false),
        ];
        let s = Series::new(Timeframe::M5, bars);
        assert_eq!(s.closed().len(), 2);
        assert!(s.closed().iter().all(|c| c.closed));
    }

    #[test]
    fn series_closed_is_identity_when_no_forming_bar() {
        let bars = vec![
            make_candle(dec!(3677.00), true),
            make_candle(dec!(3678.00), true),
        ];
        let s = Series::new(Timeframe::M5, bars);
        assert_eq!(s.closed().len(), 2);
    }

    #[test]
    fn series_closed_on_empty_series() {
        let s = Series::new(Timeframe::M5, vec![]);
        assert!(s.closed().is_empty());
    }

    #[test]
    fn series_roundtrip() {
        let bars = vec![make_candle(dec!(3677.12345678), true)];
        let s = Series::new(Timeframe::H1, bars);
        let json = serde_json::to_string(&s).unwrap();
        let back: Series = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn timeframe_seconds_are_correct() {
        assert_eq!(Timeframe::M1.seconds(), 60);
        assert_eq!(Timeframe::M5.seconds(), 300);
        assert_eq!(Timeframe::M15.seconds(), 900);
        assert_eq!(Timeframe::H1.seconds(), 3600);
        assert_eq!(Timeframe::H4.seconds(), 14_400);
        assert_eq!(Timeframe::D1.seconds(), 86_400);
    }
}
