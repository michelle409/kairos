//! Detectors — pure functions of bars, sorted-by-index output, no
//! lookahead. Each module carries its SPEC section reference.
//!
//! Build order: swing → indicators → structure → fvg → liquidity.
//! Add `pub mod <name>;` here as each module lands.

pub mod fvg;
pub mod indicators;
pub mod liquidity;
pub mod orderblock;
pub mod regime;
pub mod session;
pub mod structure;
pub mod swing;

pub use fvg::{detect_fvg, detect_fvg_per_atr, Fvg};
pub use indicators::{adx, atr, ema, rsi, sma};
pub use liquidity::{
    asian_range, detect_equal_levels, detect_sweeps, previous_day_levels, EqualLevel, LevelKind,
    LiquidityLevel, Sweep, SweepDirection,
};
pub use orderblock::{detect_order_blocks, OrderBlock};
pub use regime::{classify_regime, Regime};
pub use session::{broker_day_start, classify_session, Session};
pub use structure::{
    detect_mss, detect_structure, is_displacement, trend_state, StructureEvent, Trend,
};
pub use swing::{detect_swings, Swing, SwingKind};
