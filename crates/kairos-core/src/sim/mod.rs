//! Trade and account simulation (SPEC §13).
//!
//! - [`monte_carlo`]: walks a trade forward against a pool of past bars and
//!   reports hit probabilities + average R.
//! - [`survival`]: account-level path simulation — does the configured
//!   risk survive a realistic losing streak.
//!
//! Determinism is non-negotiable (PHASE2 pitfall 9). The RNG is
//! `rand_chacha::ChaCha8Rng` seeded explicitly; ALL downstream arithmetic
//! runs in `Decimal` so the output is byte-identical on every platform.
//! No f64 anywhere on the trade path — floating-point transcendentals
//! vary across libc implementations even when seeded identically.

pub mod monte_carlo;
pub mod survival;

pub use monte_carlo::{monte_carlo, LatencyModel, McResult};
pub use survival::{survival, SurvivalResult};
