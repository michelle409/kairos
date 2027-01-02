//! KAIROS risk — sizing, reservations, circuit breakers.

pub mod sizing;

pub use sizing::{
    compute_risk_pct, size, worst_entry_for, SizingError, SizingInputs, SizingOutput,
};
