//! Core market model — [`Candle`], [`Series`], [`Signal`] and friends.
//!
//! Detectors read bars through [`Series::closed`]; the forming bar, if any,
//! is excluded at that boundary. That is the one and only place the
//! no-lookahead rule is enforced.

mod candle;
mod signal;

pub use candle::{Candle, Series, Timeframe};
pub use signal::{Signal, SourceId};
