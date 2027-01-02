//! Precomputed market state, bar-ingestion aggregator, and the ring
//! buffers they write into. SPEC §22 and §24–25.
//!
//! The aggregator is the only writer (§25.1); scorers take an
//! `Arc<MarketState>` and read lock-free. Contiguity is enforced at the
//! ring-buffer level (§24.2) with the calendar consulted before a gap is
//! raised (§25.4).

pub mod aggregator;
pub mod calendar;
pub mod market_state;
pub mod ring;

pub use aggregator::{BarAggregator, SessionReset, Tick};
pub use calendar::{Calendar, GoldCalendar};
pub use market_state::{LiquidityMap, MarketState, TfStatus, TimeframeState, WarmupStatus};

// Re-export commonly used detector types so callers of the state don't
// need two imports for one concept (Trend/Regime are derived fields on
// MarketState).
pub use crate::detectors::{Regime, Trend};
pub use ring::{GapError, RingBuffer};
