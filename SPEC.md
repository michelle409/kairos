# KAIROS — implementation spec

Precise definitions for every detector. `RESEARCH.md` says why each exists;
this says what to build. Where the two disagree, this file wins.

Conventions throughout:

- All prices, sizes and money are `rust_decimal::Decimal`. Never `f64`.
- Bars are indexed oldest-first. `bars[i]` is older than `bars[i+1]`.
- A detector may only read `bars[0..=i]` when evaluating index `i`.
  Reading `bars[i+1]` or later is lookahead and is a correctness bug.
- Every detector returns `Vec<T>` sorted by index ascending.
- `atr` is ATR(14) at the index in question unless stated.

---

## 0. Core types

```rust
pub struct Candle {
    pub ts:     DateTime<Utc>,
    pub open:   Decimal,
    pub high:   Decimal,
    pub low:    Decimal,
    pub close:  Decimal,
    pub volume: Decimal,      // tick volume on MT5 — never use for scoring
    pub closed: bool,         // false = forming, must be excluded
}

pub struct Series {
    pub tf:    Timeframe,     // M1 M5 M15 H1 H4 D1
    pub bars:  Vec<Candle>,
}

impl Series {
    /// The only accessor detectors may use. Excludes the forming bar.
    pub fn closed(&self) -> &[Candle];
}

pub enum Side { Buy, Sell }

pub struct Signal {
    pub source:     SourceId,       // which channel
    pub received:   DateTime<Utc>,
    pub side:       Side,
    pub entry:      Decimal,
    pub stop:       Decimal,
    pub targets:    Vec<Decimal>,   // TP1, TP2, ...
    pub raw:        String,         // original text, for the journal
}
```

`Series::closed()` is the enforcement point for the no-lookahead rule.
Detectors take `&[Candle]` from it and never touch `Series.bars` directly.

---

## 1. Swing points

**Status: enabled. Foundation — everything structural reads from this.**

```rust
pub struct Swing {
    pub index: usize,
    pub price: Decimal,
    pub kind:  SwingKind,    // High | Low
}

pub fn detect_swings(bars: &[Candle], lookback: usize) -> Vec<Swing>
```

Algorithm:

1. A bar at index `i` is a swing high when
   `bars[i].high > max(high of bars[i-lookback ..= i-1])`
   **and** `bars[i].high > max(high of bars[i+1 ..= i+lookback])`.
   Swing low is the mirror with `low` and `<`.

2. **Confirmation lag.** A swing at `i` is only emitted once
   `bars.len() > i + lookback`. Until then it does not exist. This is what
   stops the detector repainting.

3. **Alternation pass.** Walk the emitted swings in order. When two
   consecutive swings share a kind, drop the less extreme one (lower high,
   higher low). Repeat until the sequence strictly alternates
   High, Low, High, Low.

Default `lookback = 3`.

Required test — this is the one that matters:

```
for n in (2*lookback + 1)..bars.len() {
    let partial = detect_swings(&bars[0..n], lookback);
    let full    = detect_swings(&bars, lookback);
    let expected: Vec<_> = full.iter()
        .filter(|s| s.index + lookback < n)
        .collect();
    assert_eq!(partial, expected);   // no repaint, ever
}
```

A detector that fails this is worthless live regardless of backtest results.

---

## 2. Trend state

**Status: enabled. Acts as a hard gate, not a score.**

```rust
pub enum Trend { Bullish, Bearish, Neutral }

pub fn trend_state(swings: &[Swing]) -> Trend
```

Take the last four alternating swings. Let `h1, h2` be the two most recent
highs (h2 newer) and `l1, l2` the two most recent lows.

- `Bullish` when `h2 > h1 && l2 > l1` (higher high, higher low)
- `Bearish` when `h2 < h1 && l2 < l1`
- `Neutral` otherwise, and whenever fewer than four swings exist

Evaluated on H1. A signal whose side disagrees with a non-Neutral trend is
rejected before scoring. `Neutral` also rejects.

---

## 3. Break of structure / change of character

**Status: enabled.**

```rust
pub enum StructureEvent { BosBull, BosBear, ChochBull, ChochBear }

pub fn detect_structure(
    bars: &[Candle],
    swings: &[Swing],
) -> Vec<(usize, StructureEvent)>
```

Over the last four alternating swings, with `L[-1]` the newest price and
`k[-1]` its kind (`1` = High, `-1` = Low):

```
BosBull     k = [-1, 1,-1, 1]   and  L[-4] < L[-2] < L[-3] < L[-1]
BosBear     k = [ 1,-1, 1,-1]   and  L[-4] > L[-2] > L[-3] > L[-1]
ChochBull   k = [-1, 1,-1, 1]   and  L[-1] > L[-3] > L[-4] > L[-2]
ChochBear   k = [ 1,-1, 1,-1]   and  L[-1] < L[-3] < L[-4] < L[-2]
```

**Confirm-or-discard.** An event is only emitted once a later bar closes
beyond the broken level — `close > L[-1]` for bullish, `close < L[-1]` for
bearish. Until that close, it is provisional and must not be returned.

When a later event invalidates an earlier unconfirmed one, drop the earlier.

---

## 4. Market structure shift

**Status: enabled. This is the entry trigger.**

```rust
pub fn detect_mss(
    structure: &[(usize, StructureEvent)],
    sweeps:    &[Sweep],
    max_bars:  usize,        // default 3
) -> Vec<(usize, Side)>
```

An MSS is a CHoCH that occurs within `max_bars` of a liquidity sweep in the
opposite direction:

- sweep of sell-side liquidity (below) + `ChochBull` → `Side::Buy`
- sweep of buy-side liquidity (above) + `ChochBear` → `Side::Sell`

The `max_bars` gate is load-bearing. A sweep twenty bars old is history.

---

## 5. Equal highs and lows

**Status: enabled.**

```rust
pub fn detect_equal_levels(
    swings: &[Swing],
    atr:    Decimal,
    max_gap_bars: usize,     // default 50
) -> Vec<EqualLevel>
```

Two same-kind swings within `max_gap_bars` of each other form an equal level
when `|a.price - b.price| <= 0.25 * atr`.

The level is the mean of the two prices. Three or more clustered swings
collapse into one level at their mean, with `count` recorded.

**Do not** use a percentage of the dataset range. That is both lookahead and
scale-wrong — on 60 days of gold it yields roughly $3 of tolerance.

---

## 6. Liquidity levels and sweeps

**Status: enabled. Highest-weight group.**

```rust
pub struct LiquidityLevel {
    pub price: Decimal,
    pub kind:  LevelKind,   // Pdh Pdl Pwh Pwl AsianHigh AsianLow SwingHigh SwingLow Equal
    pub formed_at: usize,
    pub swept_at:  Option<usize>,
}

pub struct Sweep {
    pub index: usize,
    pub level: LiquidityLevel,
    pub direction: SweepDirection,   // Above | Below
}
```

### 6.1 Level construction

| Level | Definition |
|---|---|
| PDH / PDL | High / low of the previous completed broker day |
| PWH / PWL | High / low of the previous completed week *(flag: off)* |
| Asian high / low | Extremes between 00:00–07:00 UTC of the current day |
| Swing levels | Unswept swings from §1 |
| Equal levels | From §5 |

Broker day boundary is `session_reset_hour` (default 20:00), **not** UTC
midnight.

### 6.2 Sweep detection

A sweep of a level at bar `i`:

```
Above:  bars[i].high > level.price + threshold
        AND bars[i].close < level.price

Below:  bars[i].low  < level.price - threshold
        AND bars[i].close > level.price

threshold = max(0.20 * atr, 0.50)      // USD on XAU
```

The wick pierces, the body closes back. A level sweeps once; mark
`swept_at` and stop evaluating it.

### 6.3 Wick quality

A sweep only counts when the wick is substantial, measured **from the body**:

```
Above:  bars[i].high - max(open, close) >= max(1.00, 0.30 * atr)
Below:  min(open, close) - bars[i].low  >= max(1.00, 0.30 * atr)
```

Measuring as a fraction of total range misclassifies dojis. Measure from the
body.

### 6.4 Turtle Soup

**Status: enabled but low weight — 33.5% WR in the 20-strategy study.**

A sweep of a level that formed 20+ bars earlier, followed by a close back
inside within 3 bars. Contributes points; never sufficient alone.

### 6.5 Judas Swing

**Status: enabled, low weight. Negative expectancy standalone.**

A sweep of the Asian range within the first 60 minutes of London, reversed
within 3 bars. Scored only in combination with MSS.

---

## 7. Fair value gaps

**Status: enabled. The key filter.**

```rust
pub struct Fvg {
    pub index: usize,         // index of the middle candle
    pub top:   Decimal,
    pub bottom: Decimal,
    pub side:  Side,
    pub mitigated_at: Option<usize>,
}

pub fn detect_fvg(bars: &[Candle], atr: Decimal) -> Vec<Fvg>
```

Three-candle imbalance at middle index `i`:

```
Bullish:  bars[i-1].high < bars[i+1].low
          AND bars[i].close > bars[i].open       // directional middle
          zone = (bars[i+1].low, bars[i-1].high)

Bearish:  bars[i-1].low  > bars[i+1].high
          AND bars[i].close < bars[i].open
          zone = (bars[i-1].low, bars[i+1].high)
```

The directional-middle requirement is not optional. Without it the detector
fires on ordinary noise.

**Size floor:** discard when `top - bottom < max(1.50, 0.5 * atr)`.

**Merge:** consecutive overlapping same-side gaps collapse into one, taking
`max(top)` and `min(bottom)`.

**Mitigation:** first bar at `j >= i+2` where the zone is entered —
`bars[j].low <= top` for bullish, `bars[j].high >= bottom` for bearish.
A mitigated gap is spent and scores zero.

Note this detector needs `bars[i+1]`, so an FVG at `i` is only emitted once
bar `i+1` has closed. Same confirmation discipline as swings.

### 7.1 FVG retest entry

The signal's entry price falls within an unmitigated gap. Full points when
within the middle 50% of the zone, half otherwise.

### 7.2 Inverse FVG — *flag: off*

A mitigated gap treated as a zone of the opposite polarity. Widely taught,
no measured result found. Ships disabled.

### 7.3 Nested confluence — *flag: off*

An M15 gap inside an H1 gap inside an H4 gap. Plausible, unmeasured.

---

## 8. Order blocks

**Status: enabled. Both definitions must agree.**

```rust
pub fn detect_order_blocks(
    bars: &[Candle],
    swings: &[Swing],
    fvgs: &[Fvg],
) -> Vec<OrderBlock>
```

Definition A — swing-based: the last opposing candle between a swing and the
candle that closed beyond it.

Definition B — FVG-adjacent: the last opposing candle immediately before an
FVG's impulse.

**An order block is only valid when both definitions identify the same
candle, or candles within 1 bar of each other.**

Measured: OB with FVG returned +36.8R over 108 trades; OB without FVG
returned −7.1R over 72. The agreement requirement is how that finding is
enforced in code rather than by convention.

**Do not score by volume.** MT5 reports tick count, not traded volume.

### 8.1 Breaker blocks — *flag: off*

A mitigated OB treated as the opposite polarity. No measured result.

---

## 9. Displacement

**Status: enabled.**

```rust
pub fn is_displacement(bar: &Candle, atr: Decimal) -> bool {
    let body = (bar.close - bar.open).abs();
    let range = bar.high - bar.low;
    body >= dec!(1.5) * atr && body / range >= dec!(0.6)
}
```

A strong directional candle confirming a sweep was rejection rather than
continuation. Required for MSS to score.

---

## 10. Indicators

**Status: enabled. Streaming, no lookahead.**

```rust
pub fn atr(bars: &[Candle], period: usize) -> Vec<Option<Decimal>>
pub fn rsi(bars: &[Candle], period: usize) -> Vec<Option<Decimal>>
pub fn ema(bars: &[Candle], period: usize) -> Vec<Option<Decimal>>
pub fn sma(values: &[Decimal], period: usize) -> Vec<Option<Decimal>>
```

ATR uses Wilder smoothing:

```
tr[i]  = max(high-low, |high - prev_close|, |low - prev_close|)
atr[0..period-1] = None
atr[period-1]    = mean(tr[0..period])
atr[i]           = (atr[i-1] * (period-1) + tr[i]) / period
```

Output index `i` uses only `bars[0..=i]`. These are inputs to filters, not
signals in their own right — RSI mean reversion tested at 33.0% WR,
PF 0.98, and EMA 9/21 crossover at 32.4% WR, PF 0.96. Neither is a detector
here.

---

## 11. Sessions

**Status: enabled.**

```rust
pub enum Session { Asian, London, NyAm, NyPm, Overlap, Dead }

pub fn classify(ts: DateTime<Utc>) -> Session
```

| Session | UTC |
|---|---|
| Asian | 00:00–07:00 |
| London killzone | 07:00–10:00 |
| NY AM killzone | 12:00–15:00 |
| Overlap | 12:00–16:00 |
| NY PM | 16:00–20:00 |
| Dead | everything else |

Scoring: Overlap 10, London 9, NyAm 8, Asian 2, NyPm 2, Dead 0.

Measured basis: NY morning averages ~$23/hour of range against London's ~$14.

### 11.1 Silver Bullet and Power of 3 — *documented, not implemented*

Both were tested and failed (−0.07R; 35.5% WR at +0.002R). They appear in
the registry so nobody re-adds them believing they were overlooked.

### 11.2 News blackout

No new entries within ±15 minutes of a high-impact USD release. Calendar
supplied as a static file; absent file means no blackout, logged as a
warning.

---

## 12. Market regime

**Status: enabled as a score modulator.**

```rust
pub enum Regime { Trending, Ranging, Volatile }

pub fn classify_regime(bars: &[Candle], lookback: usize) -> Regime
```

Simple and deterministic — no GMM in v1:

```
adx      = ADX(14)
atr_pct  = atr / close
atr_norm = atr / sma(atr, 200)

Trending  adx > 25
Volatile  atr_norm > 1.5
Ranging   otherwise
```

Regime raises the score threshold rather than subtracting points. See §15.

---

## 13. Monte Carlo

**Status: enabled.**

```rust
pub struct McResult {
    pub p_target:  Decimal,
    pub p_stop:    Decimal,
    pub p_neither: Decimal,
    pub avg_r:     Decimal,
    pub median_close: Decimal,
}

pub fn monte_carlo(
    pool:    &[Vec<(Decimal, Decimal, Decimal, Decimal)>],  // o,h,l,c ratios by slot
    entry:   Decimal,
    stop:    Decimal,
    target:  Decimal,
    side:    Side,
    bars_remaining: usize,
    replays: usize,          // default 1000
    seed:    u64,            // default 19
    latency: LatencyModel,
) -> McResult
```

1. Build the pool from the instrument's own bars over the prior 60 sessions.
   `pool[slot]` holds each past session's bar at that time of day, expressed
   as ratios to the previous close.
2. Per replay, walk forward from entry. At bar `i` draw from
   `pool[clamp(i ± window)]`, `window = 2`.
3. **Check stop before target within each bar.** A bar touching both counts
   as a stop. Conservative and deliberate.
4. Apply entry slippage from `LatencyModel` before the walk begins.

### 13.1 Latency

```rust
pub struct LatencyModel {
    pub mean_ms: u32,      // measured, default 1500
    pub std_ms:  u32,      // default 400
}
```

Browser click-to-fill is ~1.5s. On gold that is $1–3 of slippage; against an
$11 stop that is 10–25% of the risk consumed before the position exists.
A simulation without it is systematically optimistic.

Replace the defaults with measured values once live fills exist.

### 13.2 Account survival

```rust
pub fn survival(
    expectancy_r: Decimal,
    win_rate:     Decimal,
    risk_pct:     Decimal,
    trades_per_day: usize,
    days:         usize,      // default 30
    replays:      usize,
) -> SurvivalResult        // p_ruin, max_dd_distribution, final_equity_p5/p50/p95
```

Path simulation of one trade answers the wrong question. This answers
whether the configured risk survives a realistic losing streak, against a
drawdown floor that ratchets with the equity high-water mark.

---

## 14. Scoring

**Status: enabled.**

### 14.1 Hard rejects — evaluated first, bypass scoring

```
trend_state(h1) == Neutral
trend_state(h1) disagrees with signal.side
stop is absent
|entry - stop| outside [3.00, 20.00]
reward/risk < 1.2
spread > 0.30 * atr(m1)
atr(m1) < 1.20                       // dead market
computed lot size < broker minimum   // reject, never round up
payoff gate fails (§14.3)
loss tier at Halt
inside a cooldown window
duplicate of a signal already open
```

### 14.2 Components

| Group | Max | Composition |
|---|---|---|
| Structure | 30 | trend alignment 12, BOS/CHoCH 10, MSS 8 |
| Liquidity | 25 | sweep of a named level 12, wick quality 6, level class 7 |
| Imbalance | 20 | FVG present 8, entry inside zone 7, displacement 5 |
| Risk context | 15 | R:R 6, ATR sanity 4, spread 3, exposure headroom 2 |
| Timing | 10 | session table in §11 |

Per-source trust multiplies the final score, initialised at 1.0 and updated
from realised outcomes.

### 14.3 Payoff gate

```
reject when  avg_win_r * win_rate  <  avg_loss_r * (1 - win_rate)
```

Using the Monte Carlo estimates. This exists because a 74.5% win rate system
in the research sample lost money — average win 0.338R against average loss
1.32R.

---

## 15. Thresholds

```
killzone + clean regime     65
outside killzone            75
poor regime or thin book    80
```

The threshold **rises** in weak context. It does not merely subtract the
timing points, because a signal could otherwise make them up elsewhere.

All three numbers are placeholders. Run the threshold search (§18.2) before
trusting any of them.

---

## 16. Risk engine

### 16.1 Sizing

```
risk  = base_pct                                   // 0.007
risk *= 1 + 0.8 * (atr / sma(atr, 200) - 1)        // volatility regime
risk  = clamp(risk, min_pct, max_pct)              // 0.003 .. 0.020
risk *= context_quality                            // weekday x hour
risk *= drawdown_guard()                           // shrinks from equity peak
risk *= safety_factor                              // 0.5

risk_money = equity * risk                         // equity, not balance
lots_raw   = risk_money / (stop_distance * contract_value)
lots       = floor(lots_raw / lot_step) * lot_step

if lots < broker_min { return Reject::BelowMinimum }
```

The final check is a rejection, never a round-up. Rounding up breaches the
risk limit silently.

### 16.2 Reservations

```rust
pub struct Reservation {
    pub signal_id: SignalId,
    pub exposure:  Decimal,
    pub placed_at: DateTime<Utc>,
}
```

Between submit and broker acknowledgement, margin is not yet reflected in
reported balance. Without reservations, two signals arriving seconds apart
both read full equity and both size against it.

Risk checks subtract outstanding reservations from free balance. Held in
Redis, keyed by signal id, cleared on fill or failure.

### 16.3 Loss tiers

| Drawdown | State |
|---|---|
| −2% | Alert |
| −3% | size × 0.5 |
| −4% | size × 0.25 |
| −5% | Halt — no new entries |
| −6% | ForceClose |

Plus: halt after 3 consecutive losses.

Daily loss is counted in **R**, not dollars, and capped at −3.0R. R
normalises across varying position sizes; a dollar cap does not.

### 16.4 Cooldowns

```
after a stop-out             15 min
after an order failure       60 s
first N minutes of the hour   2 min   // rollover spread spikes
```

### 16.5 State recovery

```rust
pub fn rebuild_daily_state(deals: &[BrokerDeal], now: DateTime<Utc>) -> DailyState
```

On startup, replay three days of **broker deal history** and rebuild
`trades_today`, `daily_loss_r` and `last_stop_time`.

Rebuilt from the broker, not from local state, so it survives a crash, a
flushed cache or a reboot. Without this, a restart resets the counter and
the daily limit silently stops existing.

---

## 17. Position management

### 17.1 Partial exits

```
TP1 @ 1.0R   close 40%   stop → breakeven + 0.50
TP2 @ 1.5R   close 35%
runner 25%   trail 3.00 behind price, stepping every 5.00 of profit
```

Two implementation notes, both bugs observed in the source material:

- Partial sizes are a fraction of **remaining** lots, not original.
- Targets are evaluated **independently**. A fast spike through both levels
  in one tick must process both, not TP1 this tick and TP2 the next.

### 17.2 Ratchet

```rust
fn new_stop(current: Decimal, proposed: Decimal, side: Side) -> Decimal {
    match side {
        Side::Buy  => proposed.max(current),
        Side::Sell => proposed.min(current),
    }
}
```

Stops never loosen.

### 17.3 Time stop

```
max_bars_hold = 30      // M5 = 2.5 hours
```

Close at market. In backtests an unresolved trade counts as a **loss**, not
as break-even.

---

## 18. Validation

No configuration ships without these three.

### 18.1 Shuffled-label control

Every evaluation run also runs with randomised outcomes. If the real scorer
does not beat the shuffle, there is no edge.

In the research sample, shuffled labels returned +0.397R against −0.33R for
the trained models. Thirty-six weighted components is thirty-six parameters
available to overfit.

### 18.2 Threshold search

Sweep the cutoff from 50 to 90 in steps of 5. At each level report trades,
win rate, expectancy, trades per month. **Take the plateau, not the peak.**

### 18.3 Walk-forward

Six months train, one month test, rolling. Report expectancy per month and
count the positive months. Positive overall but positive in only 4 of 12 is
regime dependence, not edge.

### 18.4 Required reporting

```
trades | expectancy_R | WR | avg_win_R | avg_loss_R | payoff | PF | maxDD
+ shuffled-label control row
+ cost-stressed row (+0.25 pt)
```

Cost sensitivity is not optional: +0.25 pt moved expectancy from −0.154R to
−0.204R in the research sample. At 0.01–0.02 lots, spread is roughly a fifth
of any edge.

---

## 19. Build order

Each step is testable before the next begins.

| # | Module | Gate |
|---|---|---|
| 1 | `model/` | types compile, Decimal round-trips |
| 2 | `detectors/swing.rs` | **the no-repaint test in §1** |
| 3 | `detectors/indicators.rs` | ATR matches a hand-computed fixture |
| 4 | `detectors/structure.rs` | BOS/CHoCH on a crafted series |
| 5 | `detectors/fvg.rs` | directional filter, mitigation, merge |
| 6 | `detectors/liquidity.rs` | PDH/PDL, sweep, wick quality |
| 7 | `detectors/orderblock.rs` | both definitions must agree |
| 8 | `sim/monte_carlo.rs` | same seed ⇒ identical output |
| 9 | `scoring/` | hard rejects fire before scoring |
| 10 | `kairos-risk/` | sizing rejects below minimum |
| 11 | `kairos-py/` | Python imports, calls through |
| 12 | `python/parser/` | fixtures of real signal text |
| 13 | `python/execution/` | paper mode only |
| 14 | backtest harness | §18 in full |

Step 2 is the one to get right. Everything structural reads from it, and a
repainting swing detector produces a backtest that cannot be reproduced live.

---

## 20. Feature flags

Five detectors ship disabled. Enabling one requires a walk-forward showing
it adds expectancy over the 36-detector baseline — not that it looks
sensible.

```toml
[detectors.experimental]
previous_week_levels = false
inverse_fvg          = false
breaker_blocks       = false
nested_fvg           = false
dxy_correlation      = false
```
