//! KAIROS risk — sizing, reservations, circuit breakers.

pub mod breaker;
pub mod reservation;
pub mod sizing;

pub use breaker::{
    drawdown_fraction, evaluate as evaluate_breaker, BreakerConfig, BreakerDecision, BreakerInputs,
    BreakerState, RejectReason,
};
pub use reservation::{Reservation, ReservationError, ReservationLedger, SignalId};
pub use sizing::{
    compute_risk_pct, size, worst_entry_for, SizingError, SizingInputs, SizingOutput,
};
