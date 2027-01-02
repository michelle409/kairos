//! SPEC §16.2 — reservations.
//!
//! Between submit and broker acknowledgement, margin is not yet reflected
//! in reported balance. Two signals arriving seconds apart that both read
//! full equity would each size against it, breaching the risk cap by the
//! exact multiple of concurrent signals.
//!
//! The ledger's single invariant: the check and the decrement are one
//! critical section. `reserve` that reads the remaining budget, decides the
//! signal fits, then inserts is not good enough — three threads can all
//! pass the check on the same budget. Holding one [`Mutex`] across both
//! halves makes the race unrepresentable.
//!
//! In production this state lives in Redis (SPEC §16.2). That is a
//! distribution concern; the locality invariant — check and decrement
//! inseparable — is the same there, carried by `EVAL` on a Lua script
//! instead of a Mutex. This module is what Phase 2 tests against.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Opaque signal identifier. A newtype so reservations and the journal
/// cannot accidentally collide with other string keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SignalId(pub String);

impl SignalId {
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A reservation held against free budget between submit and ack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub signal_id: SignalId,
    pub exposure: Decimal,
    pub placed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationError {
    #[error("exposure exceeds the free budget after outstanding reservations")]
    InsufficientBudget,
    #[error("a reservation already exists for this signal id")]
    Duplicate,
    #[error("exposure must be positive")]
    NonPositiveExposure,
}

/// In-memory reservation ledger.
///
/// Internally a single [`Mutex`] — any reservation check-and-decrement
/// traverses exactly one critical section, so concurrent signals cannot
/// race against the same read-then-write window (SPEC §16.2, PHASE2
/// pitfall: two machines or two threads on one account double-trading).
#[derive(Debug)]
pub struct ReservationLedger {
    inner: Mutex<LedgerState>,
}

#[derive(Debug)]
struct LedgerState {
    free_budget: Decimal,
    reservations: HashMap<SignalId, Reservation>,
}

impl ReservationLedger {
    /// New ledger with the given free budget (equity minus already-used
    /// margin, in whatever unit the caller tracks — the ledger is unit-
    /// agnostic).
    #[must_use]
    pub fn new(free_budget: Decimal) -> Self {
        Self {
            inner: Mutex::new(LedgerState {
                free_budget,
                reservations: HashMap::new(),
            }),
        }
    }

    /// Atomic reservation.
    ///
    /// Check remaining budget and insert in one critical section. Returns
    /// [`ReservationError::InsufficientBudget`] when `outstanding +
    /// exposure > free_budget`, [`ReservationError::Duplicate`] on a
    /// re-used signal id, [`ReservationError::NonPositiveExposure`] on
    /// zero or negative exposure.
    pub fn reserve(
        &self,
        signal_id: SignalId,
        exposure: Decimal,
        placed_at: DateTime<Utc>,
    ) -> Result<Reservation, ReservationError> {
        if exposure <= dec!(0) {
            return Err(ReservationError::NonPositiveExposure);
        }
        // Single critical section — concurrent signals cannot race against
        // the same read of the remaining budget.
        let mut state = self.inner.lock().expect("reservation ledger poisoned");
        if state.reservations.contains_key(&signal_id) {
            return Err(ReservationError::Duplicate);
        }
        let outstanding: Decimal = state.reservations.values().map(|r| r.exposure).sum();
        if outstanding + exposure > state.free_budget {
            return Err(ReservationError::InsufficientBudget);
        }
        let res = Reservation {
            signal_id: signal_id.clone(),
            exposure,
            placed_at,
        };
        state.reservations.insert(signal_id, res.clone());
        Ok(res)
    }

    /// Release a reservation on fill or failure. Returns the removed
    /// entry, or [`None`] if no reservation exists for that signal id.
    pub fn release(&self, signal_id: &SignalId) -> Option<Reservation> {
        self.inner
            .lock()
            .expect("reservation ledger poisoned")
            .reservations
            .remove(signal_id)
    }

    /// Sum of outstanding reservation exposures.
    #[must_use]
    pub fn outstanding(&self) -> Decimal {
        self.inner
            .lock()
            .expect("reservation ledger poisoned")
            .reservations
            .values()
            .map(|r| r.exposure)
            .sum()
    }

    /// Remaining budget = free_budget − outstanding.
    #[must_use]
    pub fn remaining(&self) -> Decimal {
        let s = self.inner.lock().expect("reservation ledger poisoned");
        let outstanding: Decimal = s.reservations.values().map(|r| r.exposure).sum();
        s.free_budget - outstanding
    }

    /// Whether a reservation exists for this signal id.
    #[must_use]
    pub fn contains(&self, signal_id: &SignalId) -> bool {
        self.inner
            .lock()
            .expect("reservation ledger poisoned")
            .reservations
            .contains_key(signal_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ts() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap()
    }

    #[test]
    fn reserve_deducts_from_remaining() {
        let l = ReservationLedger::new(dec!(1_000));
        let r = l.reserve(SignalId::new("a"), dec!(300), ts()).unwrap();
        assert_eq!(r.exposure, dec!(300));
        assert_eq!(l.remaining(), dec!(700));
        assert_eq!(l.outstanding(), dec!(300));
        assert!(l.contains(&SignalId::new("a")));
    }

    #[test]
    fn reserve_rejects_when_exposure_exceeds_budget() {
        let l = ReservationLedger::new(dec!(100));
        let err = l
            .reserve(SignalId::new("big"), dec!(101), ts())
            .unwrap_err();
        assert_eq!(err, ReservationError::InsufficientBudget);
        assert_eq!(l.outstanding(), dec!(0));
    }

    #[test]
    fn reserve_rejects_when_remaining_is_exhausted() {
        let l = ReservationLedger::new(dec!(100));
        l.reserve(SignalId::new("a"), dec!(60), ts()).unwrap();
        // 60 + 50 > 100 — must reject even though 50 < budget.
        let err = l.reserve(SignalId::new("b"), dec!(50), ts()).unwrap_err();
        assert_eq!(err, ReservationError::InsufficientBudget);
    }

    #[test]
    fn reserve_allows_sum_up_to_budget_exactly() {
        let l = ReservationLedger::new(dec!(100));
        l.reserve(SignalId::new("a"), dec!(40), ts()).unwrap();
        l.reserve(SignalId::new("b"), dec!(60), ts()).unwrap();
        assert_eq!(l.remaining(), dec!(0));
    }

    #[test]
    fn release_returns_the_reservation_and_restores_budget() {
        let l = ReservationLedger::new(dec!(500));
        l.reserve(SignalId::new("a"), dec!(200), ts()).unwrap();
        let released = l.release(&SignalId::new("a")).unwrap();
        assert_eq!(released.exposure, dec!(200));
        assert_eq!(l.remaining(), dec!(500));
        assert_eq!(l.outstanding(), dec!(0));
        assert!(!l.contains(&SignalId::new("a")));
    }

    #[test]
    fn release_on_unknown_signal_is_none() {
        let l = ReservationLedger::new(dec!(500));
        assert!(l.release(&SignalId::new("nope")).is_none());
    }

    #[test]
    fn duplicate_signal_id_rejected() {
        let l = ReservationLedger::new(dec!(1_000));
        l.reserve(SignalId::new("a"), dec!(100), ts()).unwrap();
        let err = l.reserve(SignalId::new("a"), dec!(50), ts()).unwrap_err();
        assert_eq!(err, ReservationError::Duplicate);
        // The original reservation must NOT have been displaced.
        assert_eq!(l.outstanding(), dec!(100));
        assert_eq!(l.remaining(), dec!(900));
    }

    #[test]
    fn non_positive_exposure_rejected() {
        let l = ReservationLedger::new(dec!(1_000));
        assert_eq!(
            l.reserve(SignalId::new("z"), dec!(0), ts()).unwrap_err(),
            ReservationError::NonPositiveExposure,
        );
        assert_eq!(
            l.reserve(SignalId::new("z"), dec!(-1), ts()).unwrap_err(),
            ReservationError::NonPositiveExposure,
        );
        assert_eq!(l.outstanding(), dec!(0));
    }

    // SPEC §16.2 / PHASE2 step 14 gate: concurrent signals cannot
    // double-size. Three signals each checking the same remaining budget
    // of $100, each asking $50, must NOT all pass. Atomic check-and-
    // decrement means exactly two fit and the third rejects.
    //
    // A naive "read free, check, then write" implementation would pass all
    // three in any interleaving where the three reads complete before the
    // first write. Holding one Mutex over both halves makes that
    // interleaving impossible to construct.
    #[test]
    fn concurrent_reservations_cannot_double_size() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let ledger = Arc::new(ReservationLedger::new(dec!(100)));
        let barrier = Arc::new(Barrier::new(3));

        let mut handles = Vec::new();
        for i in 0..3 {
            let l = Arc::clone(&ledger);
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                l.reserve(SignalId::new(format!("sig-{i}")), dec!(50), ts())
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let oks = results.iter().filter(|r| r.is_ok()).count();
        let errs = results
            .iter()
            .filter(|r| matches!(r, Err(ReservationError::InsufficientBudget)))
            .count();
        assert_eq!(
            oks, 2,
            "exactly two reservations fit in budget 100 at 50 each; got {oks}"
        );
        assert_eq!(
            errs, 1,
            "the third must be rejected with InsufficientBudget"
        );
        assert_eq!(ledger.outstanding(), dec!(100));
        assert_eq!(ledger.remaining(), dec!(0));
    }

    // And when the budget cannot fit even one, no thread gets through.
    #[test]
    fn concurrent_reservations_all_reject_when_each_exceeds_budget() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let ledger = Arc::new(ReservationLedger::new(dec!(49)));
        let barrier = Arc::new(Barrier::new(3));

        let mut handles = Vec::new();
        for i in 0..3 {
            let l = Arc::clone(&ledger);
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                l.reserve(SignalId::new(format!("sig-{i}")), dec!(50), ts())
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(results.iter().all(Result::is_err));
        assert_eq!(ledger.outstanding(), dec!(0));
    }
}
