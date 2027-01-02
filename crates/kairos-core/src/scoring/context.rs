//! Scoring inputs and context state.
//!
//! The scoring engine is pure: it takes a `ScoringInputs` bundle and a
//! `SignalChecks` bundle and returns a decision. Building these bundles
//! is the caller's job, and is where the detector outputs get distilled
//! into the handful of facts the scoring math actually reads.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::detectors::{Regime, Session, Trend};
use crate::model::Signal;

/// Drawdown tier from the risk engine (SPEC §16.3). "Halt" is the only
/// state that blocks signalling; the others merely scale size downstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LossTier {
    Normal,
    Alert,
    HalfSize,
    QuarterSize,
    Halt,
    ForceClose,
}

/// Context-level facts that feed hard-reject evaluation.
///
/// All of these change independently of the detector outputs (trend is
/// in there because the detector suite itself produces it but the
/// scorer only reads it). This bundle is what gets serialised into the
/// journal row alongside the decision (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalChecks {
    pub h1_trend: Trend,
    pub m1_atr: Decimal,
    pub spread: Decimal,
    pub mc_avg_win_r: Decimal,
    pub mc_avg_loss_r: Decimal,
    pub mc_win_rate: Decimal,
    pub loss_tier: LossTier,
    pub in_cooldown: bool,
    pub duplicate_open: bool,
}

/// Distilled detector outputs that the component scorer reads.
///
/// This indirection (rather than passing slices of detector structs) is
/// deliberate — tests can construct any combination of conditions
/// without synthesising long bar series, and the scorer's failure modes
/// are easy to enumerate.
#[derive(Debug, Clone, Copy)]
pub struct ScoringInputs<'a> {
    pub signal: &'a Signal,
    // Structure group
    pub trend_aligned: bool,
    pub bos_or_choch: bool,
    pub mss: bool,
    // Liquidity group
    pub sweep_named_level: bool,
    /// Wick-from-body size in USD (for the wick-quality 0–6 scale).
    pub wick_from_body: Decimal,
    /// Level-class points (0..=7). See SPEC §6.1 for the level
    /// taxonomy; this is a pre-computed bucket.
    pub level_class_points: u32,
    // Imbalance group
    pub fvg_present: bool,
    pub entry_inside_fvg: bool,
    pub displacement: bool,
    // Risk context
    pub exposure_headroom: Decimal,
    // Timing + regime
    pub session: Session,
    pub regime: Regime,
}
