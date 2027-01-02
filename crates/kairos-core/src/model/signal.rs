//! Incoming signal as parsed from a Telegram channel.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::Side;

/// Opaque channel identifier. Thin wrapper so the journal and risk engine
/// cannot accidentally collide source ids with other string keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceId(pub String);

impl SourceId {
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A parsed trade signal.
///
/// `stop` is `Decimal`, not `Option<Decimal>`. An order without a stop must
/// be unrepresentable — see SPEC §23.1 and PHASE2 pitfall 18.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    pub source: SourceId,
    pub received: DateTime<Utc>,
    pub side: Side,
    pub entry: Decimal,
    pub stop: Decimal,
    pub targets: Vec<Decimal>,
    pub raw: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    #[test]
    fn signal_roundtrips_through_serde_exactly() {
        let sig = Signal {
            source: SourceId::new("demo-channel"),
            received: Utc.with_ymd_and_hms(2027, 1, 2, 12, 34, 56).unwrap(),
            side: Side::Buy,
            entry: dec!(3677.12345678),
            stop: dec!(3670.00000001),
            targets: vec![dec!(3685.12345678), dec!(3690.87654321)],
            raw: "BUY XAUUSD @ 3677.12345678 SL 3670.00000001".into(),
        };
        let json = serde_json::to_string(&sig).unwrap();
        let back: Signal = serde_json::from_str(&json).unwrap();
        assert_eq!(sig, back);
        assert_eq!(sig.entry, back.entry);
        assert_eq!(sig.stop, back.stop);
        assert_eq!(sig.targets, back.targets);
    }

    // Scale of every Decimal field survives the round trip.
    #[test]
    fn signal_serde_preserves_decimal_scale() {
        let sig = Signal {
            source: SourceId::new("demo-channel"),
            received: Utc.with_ymd_and_hms(2027, 1, 2, 12, 34, 56).unwrap(),
            side: Side::Sell,
            entry: dec!(3677.10),                          // scale 2
            stop: dec!(3680.000),                          // scale 3
            targets: vec![dec!(3670.0), dec!(3665.00000)], // scale 1 and 5
            raw: "…".into(),
        };
        let json = serde_json::to_string(&sig).unwrap();
        let back: Signal = serde_json::from_str(&json).unwrap();
        assert_eq!(sig.entry.scale(), back.entry.scale());
        assert_eq!(sig.stop.scale(), back.stop.scale());
        for (a, b) in sig.targets.iter().zip(back.targets.iter()) {
            assert_eq!(a.scale(), b.scale());
            assert_eq!(a.to_string(), b.to_string());
        }
        assert_eq!(sig.entry.to_string(), back.entry.to_string());
        assert_eq!(sig.stop.to_string(), back.stop.to_string());
    }
}
