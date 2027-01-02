//! SPEC §6 — liquidity levels and sweeps.

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::detectors::swing::{Swing, SwingKind};
use crate::model::Candle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelKind {
    Pdh,
    Pdl,
    Pwh,
    Pwl,
    AsianHigh,
    AsianLow,
    SwingHigh,
    SwingLow,
    Equal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiquidityLevel {
    pub price: Decimal,
    pub kind: LevelKind,
    pub formed_at: usize,
    pub swept_at: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepDirection {
    Above,
    Below,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {
    pub index: usize,
    pub level: LiquidityLevel,
    pub direction: SweepDirection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EqualLevel {
    pub price: Decimal,
    pub kind: SwingKind,
    pub count: usize,
    pub first_index: usize,
    pub last_index: usize,
}

/// Cluster same-kind swings into equal levels (SPEC §5).
///
/// Two same-kind swings within `max_gap_bars` of each other form an equal
/// level when `|a.price - b.price| <= 0.25 × ATR` (PHASE2 pitfall 3 — the
/// tolerance is ATR-scaled, never a percentage of dataset range). Three or
/// more clustered swings collapse into one level at their mean.
#[must_use]
pub fn detect_equal_levels(swings: &[Swing], atr: Decimal, max_gap_bars: usize) -> Vec<EqualLevel> {
    if swings.is_empty() {
        return Vec::new();
    }
    let tol = dec!(0.25) * atr;

    // Cluster same-kind swings greedily: an incoming swing joins the
    // current cluster of its kind when it is within `max_gap_bars` of the
    // cluster's last member AND within `tol` of the cluster's mean.
    struct Cluster {
        kind: SwingKind,
        prices: Vec<Decimal>,
        indices: Vec<usize>,
    }
    let mut clusters: Vec<Cluster> = Vec::new();
    for s in swings {
        let mut joined = false;
        for c in clusters.iter_mut() {
            if c.kind != s.kind {
                continue;
            }
            let last_idx = *c.indices.last().unwrap();
            if s.index - last_idx > max_gap_bars {
                continue;
            }
            let mean: Decimal = c.prices.iter().sum::<Decimal>() / Decimal::from(c.prices.len());
            if (s.price - mean).abs() <= tol {
                c.prices.push(s.price);
                c.indices.push(s.index);
                joined = true;
                break;
            }
        }
        if !joined {
            clusters.push(Cluster {
                kind: s.kind,
                prices: vec![s.price],
                indices: vec![s.index],
            });
        }
    }

    clusters
        .into_iter()
        .filter(|c| c.prices.len() >= 2)
        .map(|c| EqualLevel {
            price: c.prices.iter().sum::<Decimal>() / Decimal::from(c.prices.len()),
            kind: c.kind,
            count: c.prices.len(),
            first_index: c.indices[0],
            last_index: *c.indices.last().unwrap(),
        })
        .collect()
}

/// Build PDH and PDL levels from the previous completed broker day.
///
/// The broker day ends at `session_reset_hour` UTC. Config default is 20
/// (SPEC §6.1 and `config/default.toml`).
#[must_use]
pub fn previous_day_levels(bars: &[Candle], session_reset_hour: u32) -> Vec<LiquidityLevel> {
    if bars.is_empty() {
        return Vec::new();
    }
    let now_day = broker_day(bars.last().unwrap().ts, session_reset_hour);
    let prev_day_start = now_day - Duration::days(1);
    let prev_day_end = now_day;

    let mut high: Option<(usize, Decimal)> = None;
    let mut low: Option<(usize, Decimal)> = None;
    for (i, b) in bars.iter().enumerate() {
        if b.ts >= prev_day_start && b.ts < prev_day_end {
            high = Some(match high {
                Some((_, h)) if h >= b.high => (high.unwrap().0, h),
                _ => (i, b.high),
            });
            low = Some(match low {
                Some((_, l)) if l <= b.low => (low.unwrap().0, l),
                _ => (i, b.low),
            });
        }
    }

    let mut out = Vec::new();
    if let Some((i, h)) = high {
        out.push(LiquidityLevel {
            price: h,
            kind: LevelKind::Pdh,
            formed_at: i,
            swept_at: None,
        });
    }
    if let Some((i, l)) = low {
        out.push(LiquidityLevel {
            price: l,
            kind: LevelKind::Pdl,
            formed_at: i,
            swept_at: None,
        });
    }
    out
}

/// The start of the broker day containing `ts`. Days run from
/// `session_reset_hour` UTC on one calendar day to the same hour the next.
fn broker_day(ts: DateTime<Utc>, session_reset_hour: u32) -> DateTime<Utc> {
    let same_day_start = Utc
        .with_ymd_and_hms(ts.year(), ts.month(), ts.day(), session_reset_hour, 0, 0)
        .single()
        .expect("valid broker-day reset hour");
    if ts.hour() < session_reset_hour {
        same_day_start - Duration::days(1)
    } else {
        same_day_start
    }
}

/// Asian session high/low for the current calendar day (UTC 00:00–07:00).
/// The range itself is SPEC §6.1; individual sessions (§11) handle the
/// 00–07 UTC definition.
#[must_use]
pub fn asian_range(bars: &[Candle]) -> Vec<LiquidityLevel> {
    if bars.is_empty() {
        return Vec::new();
    }
    let today = bars.last().unwrap().ts.date_naive();
    let mut high: Option<(usize, Decimal)> = None;
    let mut low: Option<(usize, Decimal)> = None;
    for (i, b) in bars.iter().enumerate() {
        if b.ts.date_naive() != today {
            continue;
        }
        if b.ts.hour() < 7 {
            high = match high {
                Some((_, h)) if h >= b.high => high,
                _ => Some((i, b.high)),
            };
            low = match low {
                Some((_, l)) if l <= b.low => low,
                _ => Some((i, b.low)),
            };
        }
    }
    let mut out = Vec::new();
    if let Some((i, h)) = high {
        out.push(LiquidityLevel {
            price: h,
            kind: LevelKind::AsianHigh,
            formed_at: i,
            swept_at: None,
        });
    }
    if let Some((i, l)) = low {
        out.push(LiquidityLevel {
            price: l,
            kind: LevelKind::AsianLow,
            formed_at: i,
            swept_at: None,
        });
    }
    out
}

/// Detect level sweeps (SPEC §6.2 and §6.3).
///
/// A level sweeps at bar `i` when the wick pierces through the level and
/// the body closes back on the other side, AND the wick measured from the
/// body clears `max(1.00, 0.30 × ATR)` (SPEC §6.3 — measuring from total
/// range misclassifies dojis). Each level sweeps at most once: the first
/// qualifying bar marks it spent.
#[must_use]
pub fn detect_sweeps(bars: &[Candle], levels: &[LiquidityLevel], atr: Decimal) -> Vec<Sweep> {
    let pierce_threshold = dec!(0.20) * atr;
    let pierce_threshold = pierce_threshold.max(dec!(0.50));
    let wick_floor = (dec!(0.30) * atr).max(dec!(1.00));

    let mut out = Vec::new();
    for lvl in levels {
        let mut marked = lvl.clone();
        for (i, b) in bars.iter().enumerate().skip(lvl.formed_at + 1) {
            let body_high = b.open.max(b.close);
            let body_low = b.open.min(b.close);

            // Above-sweep: wick pierces up through level, close back below.
            let above = b.high > lvl.price + pierce_threshold
                && b.close < lvl.price
                && (b.high - body_high) >= wick_floor;
            let below = b.low < lvl.price - pierce_threshold
                && b.close > lvl.price
                && (body_low - b.low) >= wick_floor;

            if above || below {
                marked.swept_at = Some(i);
                out.push(Sweep {
                    index: i,
                    level: marked.clone(),
                    direction: if above {
                        SweepDirection::Above
                    } else {
                        SweepDirection::Below
                    },
                });
                break; // level sweeps once
            }
        }
    }
    out.sort_by_key(|s| s.index);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn bar_at(ts: DateTime<Utc>, o: Decimal, h: Decimal, l: Decimal, c: Decimal) -> Candle {
        Candle {
            ts,
            open: o,
            high: h,
            low: l,
            close: c,
            volume: dec!(0),
            closed: true,
        }
    }

    // Two broker days' worth of hourly bars. Broker day reset = 20:00 UTC.
    // Day 1: 20:00 day-before → 20:00 this-day. High 105 at mid, low 95.
    // Day 2: 20:00 this-day → next — PDH/PDL should read 105 / 95.
    #[test]
    fn previous_day_levels_uses_session_reset_hour() {
        let mut bars = Vec::new();
        // Day-before 20:00 to this-day 19:00 — the "previous" broker day.
        for h in 0..24 {
            let hour = 20 + h;
            let day = if hour < 24 { 1 } else { 2 };
            let hour = hour % 24;
            let ts = Utc.with_ymd_and_hms(2027, 1, day, hour, 0, 0).unwrap();
            let (hi, lo) = if h == 5 {
                (dec!(105), dec!(95))
            } else {
                (dec!(100), dec!(98))
            };
            bars.push(bar_at(ts, dec!(99), hi, lo, dec!(99)));
        }
        // "This" broker day starts at 2027-01-02 20:00.
        for h in 0..3 {
            let ts = Utc.with_ymd_and_hms(2027, 1, 2, 20 + h, 0, 0).unwrap();
            bars.push(bar_at(ts, dec!(99), dec!(101), dec!(97), dec!(100)));
        }
        let levels = previous_day_levels(&bars, 20);
        assert_eq!(levels.len(), 2);
        let pdh = levels.iter().find(|l| l.kind == LevelKind::Pdh).unwrap();
        let pdl = levels.iter().find(|l| l.kind == LevelKind::Pdl).unwrap();
        assert_eq!(pdh.price, dec!(105));
        assert_eq!(pdl.price, dec!(95));
    }

    // Sweep with ordinary candle — wick clears, body closes back, wick
    // measured from body is well above the floor.
    #[test]
    fn sweep_clean_fires() {
        let level = LiquidityLevel {
            price: dec!(100),
            kind: LevelKind::Pdh,
            formed_at: 0,
            swept_at: None,
        };
        let ts0 = Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap();
        let ts1 = Utc.with_ymd_and_hms(2027, 1, 2, 1, 0, 0).unwrap();
        let bars = vec![
            bar_at(ts0, dec!(99), dec!(100), dec!(98), dec!(99)),
            // Above-sweep: open 99, high 103, close 98.5. Body high = 99.
            // wick = 103 - 99 = 4. Wick floor = max(1.00, 0.30*10)=3. ✓
            bar_at(ts1, dec!(99), dec!(103), dec!(98), dec!(98.5)),
        ];
        let sweeps = detect_sweeps(&bars, &[level], dec!(10));
        assert_eq!(sweeps.len(), 1);
        assert_eq!(sweeps[0].direction, SweepDirection::Above);
        assert_eq!(sweeps[0].index, 1);
    }

    // SPEC pitfall 3 — wick from BODY, not from total range. A doji with a
    // long wick and a symmetric body must still register because the wick
    // above the (tiny) body is long.
    #[test]
    fn doji_sweep_measured_from_body() {
        let level = LiquidityLevel {
            price: dec!(100),
            kind: LevelKind::Pdh,
            formed_at: 0,
            swept_at: None,
        };
        let ts0 = Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap();
        let ts1 = Utc.with_ymd_and_hms(2027, 1, 2, 1, 0, 0).unwrap();
        // Doji: open 99.4, close 99.5, high 103, low 96. Body top 99.5.
        // Wick above body = 103 - 99.5 = 3.5. Must register.
        let bars = vec![
            bar_at(ts0, dec!(99), dec!(100), dec!(98), dec!(99)),
            bar_at(ts1, dec!(99.4), dec!(103), dec!(96), dec!(99.5)),
        ];
        let sweeps = detect_sweeps(&bars, &[level], dec!(10));
        assert_eq!(sweeps.len(), 1);
        assert_eq!(sweeps[0].direction, SweepDirection::Above);
    }

    // Short wick relative to the body must NOT register, even if the
    // pierce condition on total range is technically met.
    #[test]
    fn sweep_with_insufficient_wick_is_rejected() {
        let level = LiquidityLevel {
            price: dec!(100),
            kind: LevelKind::Pdh,
            formed_at: 0,
            swept_at: None,
        };
        let ts0 = Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap();
        let ts1 = Utc.with_ymd_and_hms(2027, 1, 2, 1, 0, 0).unwrap();
        // Strong close above level but small wick over the body.
        // open 98, high 101, close 100.9 (body top = 100.9 — wick = 0.1).
        let bars = vec![
            bar_at(ts0, dec!(99), dec!(100), dec!(98), dec!(99)),
            bar_at(ts1, dec!(98), dec!(101), dec!(97.5), dec!(99.5)),
        ];
        // Actually this one closes below level so it'd pass above condition;
        // but the wick from body is 101 - max(98, 99.5) = 1.5. For atr=10
        // wick_floor = 3. So fails. Good.
        let sweeps = detect_sweeps(&bars, &[level], dec!(10));
        assert!(sweeps.is_empty());
    }

    // A level is marked spent once swept: the second piercing candle must
    // not produce a second sweep.
    #[test]
    fn level_only_sweeps_once() {
        let level = LiquidityLevel {
            price: dec!(100),
            kind: LevelKind::Pdh,
            formed_at: 0,
            swept_at: None,
        };
        let ts = |h| Utc.with_ymd_and_hms(2027, 1, 2, h, 0, 0).unwrap();
        let bars = vec![
            bar_at(ts(0), dec!(99), dec!(100), dec!(98), dec!(99)),
            bar_at(ts(1), dec!(99), dec!(103), dec!(98), dec!(98.5)),
            bar_at(ts(2), dec!(99), dec!(104), dec!(98), dec!(98)),
        ];
        let sweeps = detect_sweeps(&bars, &[level], dec!(10));
        assert_eq!(sweeps.len(), 1);
        assert_eq!(sweeps[0].index, 1);
    }

    // SPEC §5 — equal-level tolerance is 0.25 × ATR. With ATR=10, two
    // highs within 2.5 of each other cluster; two more than 2.5 apart do
    // not. The boundary uses <= so 2.5 exactly still clusters.
    #[test]
    fn equal_level_tolerance_is_atr_scaled() {
        let swings = vec![
            Swing {
                index: 5,
                price: dec!(100),
                kind: SwingKind::High,
            },
            Swing {
                index: 10,
                price: dec!(102.4),
                kind: SwingKind::High,
            }, // within 2.5
            Swing {
                index: 15,
                price: dec!(110),
                kind: SwingKind::High,
            }, // outside
        ];
        let levels = detect_equal_levels(&swings, dec!(10), 20);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].count, 2);
        assert_eq!(levels[0].kind, SwingKind::High);
        // Mean of 100 and 102.4 = 101.2
        assert_eq!(levels[0].price, dec!(101.2));
    }

    #[test]
    fn equal_level_respects_max_gap_bars() {
        let swings = vec![
            Swing {
                index: 5,
                price: dec!(100),
                kind: SwingKind::High,
            },
            Swing {
                index: 100,
                price: dec!(100.5),
                kind: SwingKind::High,
            },
        ];
        // max_gap_bars = 50, indices 5 and 100 differ by 95 — too far.
        let levels = detect_equal_levels(&swings, dec!(10), 50);
        assert!(levels.is_empty());
    }

    // Fixture round-trip for the two sweep fixtures PHASE2.md calls out.
    // Both use atr=10 so the wick floor is max(1.00, 3.00) = 3.00 and the
    // doji's wick-from-body of 3.5 still passes.
    #[test]
    fn sweep_fixtures_round_trip() {
        let load = |name: &str| -> serde_json::Value {
            let path = format!(
                "{}/../../tests/fixtures/{}",
                env!("CARGO_MANIFEST_DIR"),
                name
            );
            let s = std::fs::read_to_string(&path).expect("fixture missing");
            serde_json::from_str(&s).unwrap()
        };
        for name in &["sweep_clean.json", "sweep_doji.json"] {
            let doc = load(name);
            let bars: Vec<Candle> = serde_json::from_value(doc["bars"].clone()).unwrap();
            let level = LiquidityLevel {
                price: Decimal::from_str_exact(doc["level_price"].as_str().unwrap()).unwrap(),
                kind: LevelKind::Pdh,
                formed_at: 0,
                swept_at: None,
            };
            let atr = Decimal::from_str_exact(doc["atr"].as_str().unwrap()).unwrap();
            let sweeps = detect_sweeps(&bars, &[level], atr);
            assert_eq!(sweeps.len(), 1, "{name}: got {sweeps:?}");
            assert_eq!(sweeps[0].direction, SweepDirection::Above, "{name}");
        }
    }

    #[test]
    fn asian_range_window_is_midnight_to_07_utc() {
        let ts = |h, m| Utc.with_ymd_and_hms(2027, 1, 2, h, m, 0).unwrap();
        let bars = vec![
            bar_at(ts(1, 0), dec!(100), dec!(101), dec!(99), dec!(100)),
            bar_at(ts(3, 0), dec!(100), dec!(102), dec!(98), dec!(100)),
            bar_at(ts(6, 59), dec!(100), dec!(103), dec!(97), dec!(100)),
            // Outside the window — must not move the range.
            bar_at(ts(7, 0), dec!(100), dec!(110), dec!(90), dec!(100)),
            bar_at(ts(8, 0), dec!(100), dec!(115), dec!(85), dec!(100)),
        ];
        let levels = asian_range(&bars);
        let high = levels
            .iter()
            .find(|l| l.kind == LevelKind::AsianHigh)
            .unwrap();
        let low = levels
            .iter()
            .find(|l| l.kind == LevelKind::AsianLow)
            .unwrap();
        assert_eq!(high.price, dec!(103));
        assert_eq!(low.price, dec!(97));
    }
}
