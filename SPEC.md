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
    /// CLOSE time of the bar, not its open. The M5 bar covering
    /// 13:00:00-13:04:59 has ts = 13:05:00. Every timestamp comparison in
    /// this spec assumes this; a start-time convention inverts them all.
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
    let expected: Vec<Swing> = full.iter()
        .filter(|s| s.index + lookback < n)
        .cloned()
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
// The usize is the index of the CONFIRMING CLOSE, not of the last swing.
// MSS (§4) pairs a CHoCH with a sweep "within max_bars", which is only
// meaningful against confirmation-time bar indices.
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
// `atr` is the ATR AT THE MIDDLE CANDLE's index, supplied by the caller.
// The caller computes an ATR series and passes the value for bars[i].
// Passing a single ATR for the whole slice makes the size floor wrong on
// every gap but one.
```

Three-candle imbalance at middle index `i`:

```
Bullish:  bars[i-1].high < bars[i+1].low
          AND bars[i].close > bars[i].open       // directional middle
          zone: top = bars[i+1].low, bottom = bars[i-1].high

Bearish:  bars[i-1].low  > bars[i+1].high
          AND bars[i].close < bars[i].open
          zone: top = bars[i-1].low, bottom = bars[i+1].high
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
pub fn adx(bars: &[Candle], period: usize) -> Vec<Option<Decimal>>
```

`adx` lives here rather than inside §12 because regime classification is a
consumer of it, not its owner. §12's rule needs ADX(14).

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

**12:00–15:00 UTC is both NyAm and Overlap.** Classify it as **Overlap**.
That is the permissive reading — Overlap scores 10 against NyAm's 8 — and
it is chosen on the merits: the London/NY overlap genuinely is the deepest
liquidity window of the gold day, which is what the higher weight is for.

It is stated here rather than left to the implementer because picking the
higher-scoring of two valid labels is a bias toward taking trades, and a
bias that large belongs in the spec where Phase 3 can measure it.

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

// SEEDING. Each replay derives its own RNG:
//     ChaCha8Rng::seed_from_u64(seed ^ (replay_index as u64).wrapping_mul(0x9E3779B97F4A7C15))
// NOT one RNG drawn sequentially across replays. A shared stream makes the
// result depend on completion order, so rayon would break byte-identity —
// and exit criterion 4 requires identical output on both machines.
// Per-replay seeding is order-independent: single-threaded and parallel
// produce the same bytes.
//
// NO FLOATING-POINT TRANSCENDENTALS on this path. A library Normal using
// Box-Muller or Ziggurat routes through ln/sqrt/sin, whose libm results
// differ between platforms. Use Irwin-Hall (sum of 12 uniforms) with
// integer arithmetic. Do not "clean this up" by swapping in rand_distr.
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

### 13.3 Planned R and realised R are different numbers

Two R values exist and they must not be conflated.

| | Anchored to | Used by |
|---|---|---|
| **Planned R** | the *intended* `\|entry - stop\|` | Monte Carlo, sizing, thresholds |
| **Realised R** | the *actual average fill* to the same stop | journal, outcomes, learning |

Monte Carlo anchors to planned R, so slippage shows up as an R drag rather
than silently redefining the unit — otherwise every simulated trade would
measure itself against a different yardstick and the distribution would be
meaningless.

The journal records realised R, because what the trade actually returned is
what the learning layer must read (§26.5, LEARNING.md).

Never compare one to the other without saying which is which.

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
| 8 | `state/market_state.rs` | **`incremental_matches_batch` in §22.2** |
| 9 | `sim/monte_carlo.rs` | same seed ⇒ identical output |
| 10 | `scoring/` | hard rejects fire before scoring |
| 11 | `kairos-risk/` | sizing rejects below minimum |
| 12 | `kairos-py/` | Python imports, calls through |
| 13 | `python/parser/` | fixtures of real signal text |
| 14 | `python/execution/base.py` | Protocol defined, types round-trip |
| 15 | `python/execution/sim.py` | **all six scenarios in §23.2** |
| 16 | full pipeline on `SimExecutor` | end to end, no browser, in CI |
| 17 | `python/execution/playwright.py` | warm/cold state machine, §23.3 |
| 18 | backtest harness | §18 in full |

Two steps carry the rest.

**Step 2** — a repainting swing detector produces a backtest that cannot be
reproduced live, and everything structural reads from it.

**Steps 14–16 come before 17 deliberately.** The pipeline must run end to
end against `SimExecutor` before a browser exists. Build Playwright first
and the error paths — rejection, partial fill, slip, timeout — get written
against a demo account that never exercises them.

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

---

## 21. Concurrency, rate limits and throughput

Every external system has a ceiling. The ones that bind are not the ones
people expect.

### 21.1 Where the limits actually are

| Stage | Limit | Binding? |
|---|---|---|
| Telegram intake | Telethon `FloodWaitError`, variable | **yes** |
| Signal evaluation | ~20 µs against precomputed state (§22.2) | no |
| Redis | 100k+ ops/sec | no |
| Journal write | ~10–50k inserts/sec (WAL, SSD) | no |
| MT5 Web execution | ~1 action/sec, serialised; 300 ms warm / 1.5 s cold (§23.3) | **yes** |
| Telegram notify | 1 msg/sec per chat, ~30/sec global | **yes** |

Evaluation and storage have orders of magnitude of headroom. Execution and
Telegram do not.

### 21.2 SQLite configuration

Set on every connection, before any query:

```sql
PRAGMA journal_mode = WAL;        -- readers do not block the writer
PRAGMA synchronous  = NORMAL;     -- fsync at checkpoints, not every commit
PRAGMA busy_timeout = 5000;       -- wait 5s for a lock rather than failing
PRAGMA foreign_keys = ON;
```

`journal_mode = WAL` is the important one. In the default rollback journal a
reader blocks the writer, so the reconciliation loop reading open positions
would stall a journal write.

`synchronous = NORMAL` trades a theoretical loss of the last few commits on
power failure for a large throughput gain. Acceptable: the broker is the
source of truth, and startup rebuilds state from broker history anyway
(§16.5).

### 21.3 Connection handling

No pool. Pools exist to amortise network handshakes, and there is no
network here.

```
one write connection   owned by the journal writer task, long-lived
read connections       created per reader task, closed after
```

Python's `sqlite3` connections are not safe to share across threads. Each
async task that reads opens its own. All writes go through a single task fed
by an `asyncio.Queue`, which makes write ordering deterministic and removes
lock contention entirely.

Journal writes must never block a trading decision. The queue is unbounded
in normal operation and the writer drains it; if it exceeds 10,000 pending
rows, log an error and drop *snapshot* rows first — they are the largest and
the least load-bearing.

### 21.4 Where limit state lives

| Limit | Store | Reason |
|---|---|---|
| Order throttle | **Redis** | must survive a process restart |
| Account instance lock | **Redis** | must be visible to another machine |
| Telegram flood wait | in-process | transient, tied to one API call |
| Browser execution lock | in-process | the browser belongs to this process |
| Signal queue | **Redis** | already the queue |
| Market state (§22.2) | in-process | rebuilt from bars on start |
| Kill switch (§23.7) | **file** `~/.kairos/HALT` | must work when the process is wedged |

The split is about what a restart must not erase — except the kill switch,
which is a file precisely so that it survives the process being broken.

### 21.5 Execution throttle

Token bucket in front of every order submit and modify, **held in Redis**.

```
key          kairos:throttle:orders
capacity     3
refill       1 token per 20 s        -> 3/min sustained, burst of 3
```

Implemented as a Lua script so check-and-decrement is atomic:

```lua
-- KEYS[1] bucket, ARGV[1] now_ms, ARGV[2] capacity, ARGV[3] refill_ms
local b = redis.call('HMGET', KEYS[1], 'tokens', 'ts')
local tokens = tonumber(b[1]) or tonumber(ARGV[2])
local ts     = tonumber(b[2]) or tonumber(ARGV[1])
local gained = math.floor((tonumber(ARGV[1]) - ts) / tonumber(ARGV[3]))
tokens = math.min(tonumber(ARGV[2]), tokens + gained)
if tokens < 1 then return 0 end
redis.call('HMSET', KEYS[1], 'tokens', tokens - 1, 'ts', ARGV[1])
redis.call('EXPIRE', KEYS[1], 3600)
return 1
```

**Redis, not in-process memory.** An in-process bucket resets on every
start. A crash-restart loop — a bug submits orders, the process dies, it
restarts, the bucket is full again — is exactly the runaway this exists to
catch, and in-process state disables the safety net precisely when it is
needed. Redis persists across restarts; the bucket does not.

This is not performance tuning. The risk rules already cap activity at 2
concurrent positions and 5 trades per day, so normal operation never
approaches 3/min. The bucket catches bugs, not load.

Exceeding the bucket is an **error**, not a wait: log it, alert on Telegram,
and set `TradingState::Halted`. A system trying to trade faster than its own
rules allow is malfunctioning, and queuing the requests would hide that.

### 21.6 Single-instance lock

**Two machines are expected to run KAIROS.** If both point at the same MT5
account, both will act on the same signal and the account is double-traded
at twice the intended risk, with neither instance aware of the other.

Before any order, acquire an exclusive lease on the account:

```
key    kairos:account:{broker}:{login}:owner
value  {hostname}:{pid}:{started_at}
SET key value NX PX 30000          -- 30 s lease
```

Renewed every 10 s while running. Release on clean shutdown; the TTL covers
an unclean one.

- Lease held by this instance → trade normally.
- Held by another → **do not trade.** Run in observe-only: evaluate, score,
  journal everything, place nothing. Log the holder.
- Cannot reach Redis → **do not trade.** An unverifiable lease is not a
  lease.

Two instances on *different* accounts is fine and needs no coordination —
the key includes broker and login.

The journal records `instance_id` on every decision, so a later question of
which machine did what has an answer.

### 21.7 Telegram intake

Telethon raises `FloodWaitError` with a `seconds` field. Honour it exactly:

```python
except FloodWaitError as e:
    log.warning("telegram flood wait", seconds=e.seconds)
    await asyncio.sleep(e.seconds + 1)
```

Never retry sooner. Repeated violations escalate to longer bans, and a ban
on the account means no signals at all.

Intake is read-only and event-driven — the client receives updates rather
than polling — so flood waits are rare. They appear mainly on history
backfill at startup. Backfill is therefore limited to 100 messages per
channel with a 1 second gap between channels.

### 21.8 Telegram notifications

Outbound is where flood limits actually bite, because a burst of rejections
could trigger a message each.

```
per chat     1 msg/sec
coalesce     rejections batched into one message every 60 s
priority     fills, stop-outs and halts bypass the batch, sent immediately
```

A rejection is informational and can wait a minute. A fill cannot.

### 21.9 Execution serialisation

MT5 Web is a browser. Exactly one action at a time, enforced by a lock:

```
asyncio.Lock held for the whole submit → confirm → read-back cycle
timeout 30 s; on timeout, reconcile before any retry (§3.7)
```

Parallel browser actions against one page interleave unpredictably and can
produce a click landing on a re-rendered element. The lock is not a
performance concern — it is correctness.

### 21.10 Evaluation concurrency

The Rust scorer is pure and has no shared state, so concurrent signals
evaluate in parallel via `rayon`. Bounded at `num_cpus` to leave headroom
for the browser and the event loop.

A 20-signal burst evaluates in roughly 200 ms wall clock on 4 cores. The
queue that matters is the execution one behind it, not this.

### 21.11 Backpressure

If signals arrive faster than they can be executed:

```
evaluate everything        — cheap, and the journal wants the record
queue only what passes     — bounded at 5
on overflow                — reject oldest with 'stale_queue', log, notify
```

A signal that has sat in a queue for thirty seconds is describing a price
that no longer exists. Dropping it is correct; executing it late is not.

---

## 22. Hot path and latency budget

Signals arrive rarely — tens per day, three concurrent at worst. KAIROS is
not throughput-bound and never will be. It is **latency-bound on a single
signal**, and the work that decides a trade should already be done before
the signal arrives.

### 22.1 Where the time actually goes

Measured or estimated per signal, end to end:

| Stage | Cost | Controllable? |
|---|---|---|
| Telegram delivery → Telethon | 100 ms – 2 s | no (network) |
| Parse | < 1 ms | — |
| Redis gates | ~0.3 ms (3 round trips) | yes → 22.4 |
| Score 36 detectors over 500 bars | ~300–500 µs | yes → 22.2 |
| Monte Carlo, 10k paths | 50–150 ms | yes → 22.3 |
| **Order submit → fill (Playwright)** | **~1 500 ms cold** | yes → §23.3 |

One stage is 90 % of everything under our control. Optimising the others
without fixing execution is optimising noise. But all of them are cheap to
fix and the variance matters as much as the mean, so all of them get fixed.

### 22.2 Precomputed market state

**Do not compute market structure when a signal arrives.** Maintain it
incrementally on every bar close, when nothing is waiting.

State is **per timeframe**, with derived fields on top. Trend reads H1,
structure reads M5, PDH/PDL reads D1 and the spread filter reads M1 — a
single flat struct cannot hold them.

```rust
pub struct TimeframeState {
    pub tf:           Timeframe,
    pub bars:         RingBuffer<Candle>,
    pub swings:       SwingSet,
    pub structure:    StructureState,   // BOS / CHoCH / MSS
    pub fvgs:         Vec<Fvg>,         // unmitigated only
    pub order_blocks: Vec<OrderBlock>,
    pub indicators:   Indicators,       // ATR, ranges
    pub status:       TfStatus,         // Warming | Ready | Invalid
}

pub struct MarketState {
    pub as_of:     DateTime<Utc>,
    pub tfs:       EnumMap<Timeframe, TimeframeState>,
    pub trend:     TrendState,      // derived from H1 (§2)
    pub liquidity: LiquidityMap,    // derived from D1 + intraday
    pub regime:    Regime,          // derived from M5
    pub session:   Session,
    pub warmup:    WarmupStatus,
}
```

On each confirmed bar close: `state.advance(&bar)`. Detectors update
in place. Nothing recomputes from scratch.

On signal arrival, the scorer does **not** build this. It reads the current
snapshot and evaluates *this signal's levels* against it.

```
before   O(bars × detectors)   ~400 µs, spiky
after    O(detectors)          ~20 µs, flat
```

The mean improvement is not the point. The variance is: a signal landing
mid-recompute must not wait on a recompute it did not cause.

**`incremental_matches_batch` is satisfiable by a full rebuild**, and that
is acceptable — with one architectural condition, below. It does make the
test vacuous until a true incremental path exists (batch trivially matches
batch), so the test's value is latent rather than current.

Measured, release build, 200 iterations per timeframe:

| TF | retention | µs/advance | cost ÷ bars, vs M1 |
|---|---|---|---|
| M1 | 720 | 154 | 1.0 |
| M5 | 2880 | **3062** | **5.0** |
| M15 | 960 | 224 | 1.1 |
| H1 | 720 | 151 | 1.0 |
| H4 | 360 | 62 | 0.8 |
| D1 | 120 | 18 | 0.7 |

**Live, this does not matter.** `advance()` runs on bar close, in the
background, with nothing waiting on it — which was §22.2's whole point.
Three milliseconds once per M5 close is free.

**M5 is superlinear**: four times the bars of M1 for twenty times the cost.
The quadratic terms are the detectors that scan swing *pairs* — order
blocks and equal levels. So M5 retention of 2880 is near the practical
ceiling for a rebuild-per-advance; raising it is not a linear trade.

A full two-year backtest across all six timeframes is ~11 minutes, almost
all of it M5.

#### The condition that replaces "make it incremental"

Eleven minutes is fine **once**. It is not fine a hundred times, which is
what a naive threshold search would do.

So the requirement is on the search, not the detectors: **score every
signal once, persist the component breakdown, then sweep thresholds over
the stored scores.** Detector output does not depend on the threshold, so
re-running them per candidate is wasted work regardless of how fast they
get. `score_components` in LEARNING.md already exists for this.

The same holds for walk-forward (the partition changes, the scores do not)
and for the shuffled-label control (the labels shuffle, the scores do not).
Phase 3 therefore needs roughly one scoring pass.

True incremental detectors remain worth doing — they would make the
backtest interactive rather than coffee-length — but they are an
optimisation, not a gate.

**Invariants.**

- `MarketState` is only mutated by the bar-close task, never by a scorer.
- Scorers receive `Arc<MarketState>` — an immutable snapshot. Concurrent
  signals share one allocation and cannot race.
- `advance()` must produce a state identical to a from-scratch build over
  the same bars. This is a test, not an assumption:

```rust
#[test]
fn incremental_matches_batch() {
    for n in WARMUP..bars.len() {
        let mut inc = MarketState::new();
        for b in &bars[0..n] { inc.advance(b); }
        let batch = MarketState::from_bars(&bars[0..n]);
        assert_eq!(inc, batch);        // no drift, ever
    }
}
```

- A signal whose `state.as_of` is older than `max_state_age_seconds`
  (default 90) is rejected with `stale_state`. A fast answer from a stale
  picture is worse than no answer.

### 22.3 Monte Carlo off the hot path

At 50–150 ms, Monte Carlo becomes the largest in-path cost once execution
is fixed. It does not belong there.

Monte Carlo is a **calibration instrument**, not a gate. Its output tells
you whether a threshold was well chosen; it does not need to arrive before
the order does.

```
on bar close      run the full replay set against current state,
                  cache the path distribution          (§13 unchanged)

on signal         read the cached distribution.
                  levels outside anything cached →
                    200-path fast pass (~2 ms)

after the order   full 10 000-path run, journalled for calibration
```

The scoring threshold decides the trade. Monte Carlo decides whether the
threshold was right, and that answer is allowed to be late.

`simulation.replays` in config now means the *post-hoc* count.
`simulation.fast_replays` (default 200) is the in-path count.

### 22.4 Redis access pattern

Two changes, both free.

**One round trip, not three.** Dedup, instance-lock check and throttle
collapse into a single Lua script evaluated once per signal. Three
sequential `await`s become one.

**Unix socket, not TCP loopback.** Roughly 150 µs → 60 µs per round trip.

```toml
[redis]
url = "unix:///tmp/kairos-redis.sock"   # fall back to redis://127.0.0.1:6379
```

Redis is not the bottleneck at any point. These are listed because they
cost nothing, not because they matter much.

### 22.5 Write-behind journaling

The SQLite write must never sit on the order path.

```
decision made    → XADD kairos:journal  (Redis stream, ~50 µs)
                 → return; order proceeds
background       → drain stream → SQLite (§21.3 writer queue)
```

**One ordering rule that is not optional.** The *intent* record is written
to Redis **before** the order leaves, the *fill* after. An order that fires
with no prior intent record is a position you do not know you hold.

Redis runs with `appendonly yes`, `appendfsync everysec`.

**Dual-write reads. Never dual-write money.** The broker is the only source
of truth for what positions exist. Redis holds what KAIROS *believes*, and
belief is reconciled against the broker on every startup, every reconnect,
and every `reconcile_interval_seconds`. A cache that disagrees with the
broker about exposure is worse than no cache at all.

### 22.6 Staleness gate

Sits above the executor, so it applies identically to every implementation.

Immediately before `place()`:

```
drift = |live_mid - signal.entry|

drift > max(entry_drift_usd, entry_drift_atr_ratio × atr_m1)
    → reject 'price_moved', journal, notify
```

Defaults: `entry_drift_usd = 2.0`, `entry_drift_atr_ratio = 0.35`.

This is the only real defence against slow execution. A 1.5-second-old
signal on a news spike describes a trade that no longer exists, and sizing
computed against the old entry is wrong in both directions — the stop
distance is not what the risk engine thought it was.

### 22.7 Budget

Target, with §22.2–22.5 applied:

| | Current design | Target |
|---|---|---|
| Signal → decision | ~500 ms | **5–20 ms** |
| Decision → order sent | ~1 500 ms | 300–400 ms (warm) |
| Signal → confirmed fill | ~2 s | **~400 ms** |

Everything except the last row is ours. The last row belongs to the
browser, and §23 is about shrinking and containing it.

### 22.8 Timeframes, retention and warmup

Six timeframes. Retention is roughly 3× each detector's minimum, because
the whole cache is under a megabyte and there is no reason to be tight.

| TF | Read by | Min | Retain | Span |
|---|---|---|---|---|
| M1 | spread/ATR filter, sweep wick quality | 100 | 720 | 12 h |
| M5 | swings, BOS/CHoCH, FVG, order blocks, regime, time stop | 200 | 2 880 | ~10 trading days |
| M15 | intermediate structure, nested FVG (disabled) | 200 | 960 | ~10 trading days |
| H1 | trend state §2 | 200 | 720 | ~6 weeks |
| H4 | higher-timeframe bias | 100 | 360 | ~12 weeks |
| D1 | PDH/PDL, PWH/PWL, session reset | 10 | 120 | ~5.5 months |

**5 760 candles.** At 96 bytes each — timestamp, four Decimals, tick volume
— about 540 KB, plus ~100 KB of derived state. The Monte Carlo pool is
separate: 60 calendar days of M5, ~11 900 bars stored as OHLC ratios per
§13, about 800 KB.

**Under 1.5 MB in process memory.** Not Redis. Detectors read contiguous
slices (`bars[i-lookback..=i]`), which in RAM is a pointer offset and
through Redis is a range query plus thousands of deserialisations per bar
close. Redis holds coordination state that must survive a restart (§21.4);
bars are re-fetchable from the broker in seconds, so they fail that test.

Each machine holds its own copy. Sharing through Redis would mean paying
serialisation on every read to avoid a one-time startup fetch.

**Disk cache.** The 60-day backfill persists to `~/.kairos/cache/*.parquet`
and is topped up incrementally. A cold start reads the file and fetches
only the tail, rather than pulling 12 000 bars from the broker every time.

#### Warmup gate

On a cold start M1 and M5 backfill in seconds, but 200 H1 bars is six weeks
of history and D1 needs months. Until **every** timeframe reaches its
minimum, trend and liquidity are meaningless.

```
any tf.status != Ready  ->  reject 'warmup_incomplete'
```

Distinct from `stale_state`: that means the data stopped arriving, this
means it never fully arrived. Without this gate a freshly restarted process
scores signals against a trend computed from twenty H1 bars and reports
full confidence.

#### Cross-timeframe repaint

An H1 bar closes once an hour; M5 closes twelve times inside it. A signal
at 14:20 must read the H1 bar that **closed** at 14:00, never the one still
forming at 14:00–15:00.

Using the forming bar is lookahead across timeframes — the same defect
class the research found in the popular SMC library, at a different seam.
The no-repaint test in §1 is single-timeframe and does **not** catch it.

```rust
#[test]
fn higher_tf_never_reads_a_forming_bar() {
    for t in timestamps {
        let state = MarketState::at(t);
        for tf in Timeframe::all() {
            let last = state.tfs[tf].bars.last().unwrap();
            // the bar must have CLOSED at or before t
            // ts is CLOSE time (§0), so a bar is readable once its close
            // has passed. With start-time ts this would be
            // `last.ts + tf.duration() <= t`; under close-time that hides
            // a closed bar for a whole extra period.
            assert!(last.ts <= t,
                    "{tf:?} exposed a forming bar at {t}");
        }
    }
}
```

`RingBuffer::push` only accepts closed bars. A forming bar is held in a
separate `forming: Option<Candle>` field that detectors cannot reach.

---

## 23. Execution layer

### 23.1 The Executor protocol

Rust never talks to a broker. Rust decides; Python executes. The boundary
is a message, not a function call across the FFI.

```python
# python/kairos/execution/base.py
from typing import Protocol
from decimal import Decimal

class Executor(Protocol):
    async def place(self, intent: OrderIntent) -> Fill | Rejected: ...
    async def modify(self, ticket: str, sl: Decimal, tp: Decimal) -> None: ...
    async def close(self, ticket: str, lots: Decimal | None = None) -> Fill: ...
    async def positions(self) -> list[Position]: ...
    async def account(self) -> AccountState: ...
    async def health(self) -> Health: ...
```

`OrderIntent`, `Fill`, `Rejected`, `Position`, `AccountState` are defined
once in `kairos-core` and exposed through PyO3, so both sides agree on what
an order is and Decimal never becomes float in transit.

#### Stops are broker-side. Always.

`OrderIntent` carries `sl` and `tp`, and **both are attached at submit and
held on the broker's server.** Never tracked in process memory, never
applied by a follow-up call that could fail.

```rust
pub struct OrderIntent {
    pub client_order_id: String,
    pub side:   Side,
    pub lots:   Decimal,
    pub sl:     Decimal,    // required — no Option
    pub tp:     Decimal,    // required — no Option
    ...
}
```

`sl` is not `Option<Decimal>`. An order without a stop is unrepresentable,
so it cannot be placed by mistake.

This is what makes every failure in §24 survivable. If KAIROS held the stop
in memory and the process died — lid closed, wifi dropped, OOM kill — there
would be an open gold position with no stop on it, overnight. The broker
holds the risk, not the process.

The trailing logic in §17 **moves** a stop that already exists. It is never
the only thing keeping one.

Three implementations, selected by config:

```toml
[executor]
kind = "playwright"          # playwright | fix | sim
```

Nothing upstream of the Protocol knows which it got.

### 23.2 SimExecutor — build this first

`SimExecutor` implements the Protocol against a scripted tape. It exists
because **demo accounts cannot test the paths most likely to hurt you.**

A demo account fills everything, instantly, at the quoted price. So the
code handling a partial fill, a rejection, or a $4 slip gets written, never
runs, and executes for the first time on a live account with real money
behind it.

`SimExecutor` makes those paths testable today:

| Scenario | Assert |
|---|---|
| Order rejected | state unchanged, reason journalled, no retry storm |
| Partial fill (0.01 → 0.004) | position sized to what actually filled |
| Slip $4 from entry | R recomputed from the real fill, not the intent |
| Timeout, outcome unknown | reconcile before any resend; never blind retry |
| `positions()` returns an unknown position | halt, do not guess |
| Fill arrives twice for one client ID | deduplicated |

It is also what lets the whole pipeline run end to end in CI with no
browser, no broker and no network.

Fills are deterministic under a seed, like §13.

### 23.3 PlaywrightExecutor and the warm browser

A cold page costs ~1 500 ms: launch, restore session, log in, select symbol,
open the ticket, then four DOM operations. Only the last part is the order.

Keep the page warm so only the last part remains.

**State machine.** Orders are accepted in exactly one state.

```
COLD ──launch──> WARMING ──ready──> WARM
  ^                                   │
  └────────── heartbeat fails ────────┘
```

**Warming.** Persistent context, so the session survives a restart:

```python
ctx = await playwright.chromium.launch_persistent_context(
    user_data_dir=Path.home() / ".kairos" / "browser" / account_id,
    headless=True,
    viewport={"width": 1440, "height": 900},
)
```

`user_data_dir` lives under `~/.kairos/`, outside the repo, like every
other credential. It is per-account: two accounts never share a profile.

Then: load the terminal, log in if the session expired, select the symbol,
open the order ticket, leave it open.

**Staying warm.** Every 30 s, read the current bid/ask from the DOM. Two
jobs: it prevents the session idling out, and it is the liveness check.

> The heartbeat must never navigate. A navigation resets the ticket and
> returns the page to cold without changing the reported state.

**Placing.** Four DOM operations — volume, SL, TP, click — then read back
the confirmation. Target 300–400 ms.

**Going cold.** When the heartbeat fails, the state flips to COLD and
`health()` reports it. An order arriving while not WARM **is not placed
late**:

```
wait for WARM, deadline warm_deadline_ms (default 2000)
    still not WARM → Rejected('executor_cold'), journal, notify
```

A missed trade is cheap. A trade placed four seconds late at a price that
no longer exists is not. This is why it is a state machine and not a
`try/except` around the click.

§21.9's single-action lock is unchanged: one browser, one action at a time.

### 23.4 FixExecutor — deferred, not designed away

CMS Prime advertises FIX API access; it is pitched at institutional
clients and the minimum deposit is unknown as of this writing. M4Markets
offers cTrader, whose FIX and Open APIs are free to every account holder,
but the live account is not at M4Markets.

If either door opens, FIX replaces Playwright as **one file** behind the
Protocol in §23.1 — ~30–80 ms per order instead of 300–400 ms, no browser,
no DOM, real `ExecutionReport` confirmations instead of screen-scraping.

Note for whoever implements it: cTrader FIX carries no account state and no
historical bars. Bars and balance come from the Open API alongside it.

Nothing in the rest of KAIROS changes. That is the entire reason the
Protocol exists.

### 23.5 Idempotency and reconciliation

Only bites with real money, so it must be built before real money.

**Every order carries a client-generated ID**, derived from the signal:

```
client_order_id = blake3(signal_id | side | entry | lots)[0:16]
```

If the connection drops before confirmation, **never resend blind.** Query
by that ID first. If the broker has it, adopt the fill; if not, resend the
same ID.

**Reconcile on startup, on reconnect, and on a timer.** Read positions from
the broker, compare to KAIROS's own state:

- match → continue
- broker has a position KAIROS does not → **halt**, notify, do not guess
- KAIROS has a position the broker does not → journal as closed-externally,
  notify, continue

Halting on an unexplained position is deliberate. An automated system that
invents an explanation for money it cannot account for is the failure mode
that empties accounts.

### 23.6 Environment

Demo and live are **both first-class**. There is no code path that only
ever executes in one of them.

```toml
[environment]
mode = "demo"                # demo | live
```

Each mode carries its own credentials, server and account ID, all in
`~/.kairos/local.toml`, never here. Switching is a config change, not a
code change, and the live path is exercised in CI through `SimExecutor`
configured as live.

The former `demo_only` flag is removed. A flag framing live as the
exception produces a live path that was never tested.

### 23.7 Kill switch

An in-process stop is useless when the process is the thing that is wrong.

Before every `place()`, `modify()` and `close()`, check for a file:

```
~/.kairos/HALT
```

Present → refuse, log once, notify. Removing it resumes. The file is
checked on the order path itself, not by the supervisor, so it works even
when the main loop is wedged, and it works from a phone over SSH.

`touch ~/.kairos/HALT` must stop trading within one order.

---

## 24. Resilience and recovery

### 24.1 What survives what

Three failures get conflated. They have different answers.

| Breaks | Bars | Open position | Response |
|---|---|---|---|
| Process restarts | lost → re-fetch | broker holds it | reconcile, re-warm, **no trading until warm** |
| Feed drops, process alive | **gap** | fine | detect, backfill, invalidate if unfillable |
| Machine dies | lost | broker holds it | other instance takes the lease after TTL, reconciles |

Losing 650 KB of candles is a non-event. An open position with no stop is
not — which is why §23.1 puts the stop on the broker.

### 24.2 Bar feed gaps

The feed drops for three minutes, reconnects, and `advance()` is called
with the next bar that arrives. The ring buffer now has a hole.

Every lookback window spanning that hole is silently wrong: an ATR over
"14 bars" that are seventeen minutes apart, a swing that looks confirmed
because the bars which would have invalidated it never came. Nothing
throws, and the backtest never reproduces it, because the backtest has
contiguous data.

```rust
pub fn advance(&mut self, bar: &Candle) -> Result<(), GapError> {
    let expected = self.bars.last().ts + self.tf.duration();
    if bar.ts != expected {
        return Err(GapError { expected, got: bar.ts });
    }
    ...
}
```

On `GapError`:

```
gap spans a known market closure -> expected, continue (§25.4)
gap <= max_backfill_bars         -> fetch the range, replay in order, continue
gap >  max_backfill_bars         -> tf.status = Invalid
backfill fails                   -> tf.status = Invalid

Invalid -> rebuild that timeframe from scratch, warmup gate applies
```

Default `max_backfill_bars = 200`. Never splice a non-contiguous bar.

**Two things make this rule workable rather than self-defeating.**

*Empty bars are synthesized, not skipped.* A minute with no ticks still
produces an M1 bar — OHLC all equal to the previous close, volume 0.
Without it this check fires on every quiet minute overnight and invalidates
the timeframe. The aggregator owns this (§25.3).

*The calendar is consulted before the gap is judged.* Gold closes Friday
~22:00 UTC and reopens Sunday ~22:00 — a 47-hour gap, far past
`max_backfill_bars`. Treated naively, every timeframe would invalidate and
rebuild each Monday. A gap spanning a known closure is expected and the
sequence continues across it (§25.4).

### 24.3 Queues — Redis Streams, not a message broker

Three things need durable queues. **None of them are bars** (§24.4).

| Stream | Producer | Consumer | Why durable |
|---|---|---|---|
| `kairos:signals` | Telethon listener | evaluator | unrepeatable — Telegram will not resend |
| `kairos:journal` | decision and order path | SQLite writer | write-behind; rows must not vanish |
| `kairos:outcomes` | executor | position manager, journal | a lost fill is a position with unknown basis |
| `kairos:dlq` | any consumer, after its retry budget | a human | needs eyes |

**Redis Streams with consumer groups**, not RabbitMQ, Kafka or SQS.

`XADD` → `XREADGROUP` → `XACK`. An entry that is read but never acked
stays in the Pending Entries List; `XAUTOCLAIM` recovers it on restart.
**That is the retry queue** — no separate machinery, no second daemon.

Not pub/sub (fire and forget, nothing persists). Not lists (`LPUSH`/`BRPOP`
has no ack, so popping and then crashing loses the entry).

RabbitMQ would mean a second broker to install, supervise and keep alive on
a laptop, with an Erlang VM and ~100 MB of RAM, to move roughly a hundred
messages a day across three queues. Redis is already in the stack for the
throttle and the lease. Volume here is three orders of magnitude below the
point where a dedicated broker earns its keep.

```
MAXLEN ~ 10000 per stream, trimmed on write
appendonly yes, appendfsync everysec        (§22.4)
```

**These queues are not for throughput.** There is none. They exist so that
"what was in flight when it died?" has an answer.

### 24.4 Retry policy, and why it inverts for signals

Usual practice is to retry the message. For one of these streams that is
actively dangerous.

| Stream | Attempts | Backoff | Then |
|---|---|---|---|
| `kairos:signals` | **1** | none | DLQ with reason |
| `kairos:journal` | 10 | exponential, 100 ms → 60 s | DLQ + alert |
| `kairos:outcomes` | 10 | exponential, 100 ms → 60 s | DLQ + **immediate** alert |

**Signals are never retried.** A signal that failed to evaluate thirty
seconds ago describes a price that no longer exists; retrying it risks
entering a trade that stopped being valid while the retry was waiting. This
holds even when the failure was pure infrastructure — a Redis blip does not
make the signal fresh again. It goes to the DLQ with its reason, journalled.

**Journal rows and outcomes are retried hard.** Both are idempotent — keyed
by `client_order_id` or `signal_id` plus row type — and neither is time
sensitive. Losing them is the only failure mode, so retry until it lands.

The rule: **retry what is idempotent and timeless; dead-letter immediately
whatever is time-sensitive.**

Outcomes have a backstop the others do not. Even if an outcome record is
lost entirely, reconciliation (§23.5) rediscovers the position against the
broker within `reconcile_interval_seconds`. The stream is belt and braces,
not the only path.

### 24.5 Missed signals

Signals that arrived while KAIROS was down are fetched on reconnect,
journalled as `missed_while_down`, and **not traded**. The staleness gate
(§22.6) would reject them anyway; making it an explicit reason means the
journal shows what was missed rather than leaving a silent hole in the
record.

### 24.6 Graceful shutdown

On SIGTERM, in order:

1. stop accepting new signals
2. **finish any in-flight order** — never abandon mid-submit; that is the
   idempotency problem in §23.5 created deliberately
3. drain the journal queue to SQLite
4. persist the bar tail to the parquet cache
5. **release the Redis lease explicitly**, so the other machine takes over
   in under a second instead of waiting out the 30 s TTL
6. exit

Deadline 10 s, then hard exit.

On SIGKILL, power loss or a closed lid, every one of those is covered by
something else: the lease by its TTL, the journal by the Redis stream
(which is why intent is written *before* the order, §22.5), the bars by
re-fetch, the position by broker-side stops.

**The graceful path is an optimisation, never a requirement.** If crashing
loses something the clean path would have saved, the design is wrong.

### 24.7 Supervision

Cron is the wrong tool for almost all of this.

| Need | Mechanism | Why not cron |
|---|---|---|
| Feed health | in-process watchdog, 10 s | cron's floor is 60 s |
| Reconciliation | existing 30 s timer | same |
| Journal drain | continuous task | not periodic |
| Process restart | **launchd `KeepAlive`** | cron cannot supervise; a "is it running" job races a restart |
| Parquet compaction, journal rollup | daily launchd job | genuinely periodic — the one real fit |

`launchd` restarts the process; the warmup gate (§22.8) then stops it
trading on half-built state, and reconciliation (§23.5) stops it trading on
a position it does not recognise. A restart loop therefore trades nothing,
which is the correct behaviour.

### 24.8 The crash test

Phase 4 does not exit until this passes, run against `SimExecutor`:

```
1. open a position
2. SIGKILL the process mid-hold
3. restart
4. assert: position rediscovered by reconciliation
5. assert: stop and target still live on the broker
6. assert: no duplicate order placed
7. assert: journal shows the intent, the fill, and the gap
8. assert: no trading until every timeframe is Ready
```

Step 5 is the one that matters. If it fails, nothing else in this section
is worth anything.


---

## 25. Bar ingestion and aggregation

§22.8 says what the cache holds. This says who fills it.

### 25.1 One writer, one cascade

Six timeframes are **not** six pollers. Polling each separately lets them
disagree: M5 fetched at 14:05:02 and M1 at 14:05:04 need not be the same
five bars, and then H1 trend can contradict the M5 bars underneath it while
each timeframe is individually correct and no test fails.

One tick stream in, everything derived from it.

```
tick source
    |  Tick { ts, bid, ask }
BarAggregator            <- single task, sole writer of MarketState
    |
    M1 close  -> advance(M1)
      every 5 -> close M5  -> advance(M5)
        every 3 -> close M15 -> advance(M15)
          every 4 -> close H1  -> advance(H1)
            every 4 -> close H4  -> advance(H4)
              at session_reset_hour -> close D1 -> advance(D1)
    |
MarketState -> Arc snapshot -> scorers (read-only, lock-free)
```

M5 *is* the five M1 bars held in memory, by construction. Cross-timeframe
disagreement becomes unrepresentable rather than merely unlikely.

The aggregator is the only writer. Scorers take an `Arc<MarketState>`
snapshot, so concurrent signals share one allocation and the read path
takes no locks (§22.2).

D1 closes at `sessions.session_reset_hour` (default 20 UTC) — the broker
day boundary, not midnight.

### 25.2 Closes are driven by the clock

A bar that closes only when the next tick arrives stalls the cascade in a
quiet market. Gold at 03:00 UTC is quiet: few ticks, wide spread, nothing
wrong. `as_of` would stop advancing, `max_state_age_seconds` would trip at
90 s, and KAIROS would reject signals for staleness in a market that is
working fine.

**A timer fires each bar close on schedule. Ticks only fill the bar.** The
14:23 M1 bar closes at 14:24:00 whether or not anything traded.

### 25.3 Empty bars

No ticks in a minute still produces a bar:

```
open = high = low = close = previous close
volume = 0
```

This is what keeps §24.2 from firing on every quiet minute. A feed that
omits empty bars is normalised here, not passed through.

An empty bar is still a real bar for every detector. ATR treats it as zero
range, which is correct — nothing moved.

### 25.4 Market calendar

Gold trades roughly Sunday 22:00 UTC to Friday 22:00 UTC, with broker
holidays on top. Closures are **expected gaps**, not errors.

```rust
pub trait Calendar {
    fn is_open(&self, t: DateTime<Utc>) -> bool;
    fn expected_bars_between(&self, tf: Timeframe,
                             a: DateTime<Utc>, b: DateTime<Utc>) -> usize;
}
```

`advance()` consults the calendar before raising `GapError`. A gap whose
missing bars all fall inside a closure is not a gap.

The calendar is broker-specific — trading hours differ, and holidays more
so. It lives in `~/.kairos/calendar.toml`, refreshed from observed data: if
bars consistently stop appearing at a given time, that is the real session
boundary regardless of what the broker's website says.

### 25.5 Startup

```
1. read ~/.kairos/cache/*.parquet          (§22.8 disk cache)
2. fetch the tail from the broker, per timeframe
3. replay into the aggregator in timestamp order
4. warmup gate clears when every tf.status == Ready   (§22.8)
5. subscribe to the live tick stream
6. only now may a signal be scored
```

Steps 4 and 6 are the point. A restarted process must not score anything
against half-built state.

### 25.6 Tick source — unresolved

The warm browser reads bid/ask off the DOM every 30 s as a heartbeat
(§23.3). That is nowhere near enough to build M1 bars.

| Route | Assessment |
|---|---|
| Intercept the terminal's WebSocket (`page.on("websocket")`) | preferred, if the frames parse — format unknown |
| High-frequency DOM polling | works, fragile, terminal may throttle its own render |
| Separate free bar feed, broker for execution only | fallback, with the caveat below |

**The caveat on route 3.** Yahoo's `GC=F` is gold *futures*, not the
broker's spot XAUUSD. They differ by the basis, typically a few dollars.
Tolerable for structure detection, where swings and gaps are relative.
**Not** tolerable for the staleness gate (§22.6) or fill comparison, which
would be measuring a different instrument's price against the signal's
entry and rejecting or passing trades on pure basis.

Under any route: structure may come from elsewhere, the staleness gate and
fill comparison use the broker's own quote.

**Resolve this with a 20-minute experiment in Phase 4**: open the web
terminal under Playwright, log the WebSocket frames, read what is in them.
Do not design around an assumed protocol.

---

## 26. Scaled entry across a signal range

Most Telegram signals give an entry *range*, not a price: "buy gold
3000–3004". KAIROS fills that range as a ladder of limit orders rather than
one order at one price.

Counting is **inclusive of both endpoints at $1 spacing**: 3000–3004 is
five levels (3000, 3001, 3002, 3003, 3004), not four.

### 26.1 The ladder

```
total_lots          from the risk engine (§16), unchanged
span     = |range_high - range_low|
fine_legs = floor(span / min_leg_spacing) + 1      // $1 default
max_legs  = floor(total_lots / broker_min_lot)     // what risk affords
n         = min(fine_legs, max_legs, max_ladder_legs)
```

| n | Meaning | Action |
|---|---|---|
| 0 | `total_lots < broker_min_lot` | **reject** `below_min_lot` — never round up (§16) |
| 1 | only one minimum lot affordable | single order at the reference price (§26.2) |
| ≥ 2 | ladder | `spacing = span / (n - 1)`, legs at `low + i × spacing` |

Worked example, 3000–3004:

```
total_lots 0.05 -> max_legs 5, fine_legs 5, n = 5
                   0.01 at 3000, 3001, 3002, 3003, 3004

total_lots 0.03 -> max_legs 3, fine_legs 5, n = 3
                   spacing = 4 / 2 = 2.00
                   0.01 at 3000, 3002, 3004
```

When lots are scarce the legs spread across the **whole** range rather than
clustering at one end. Spacing is derived, never fixed at $1 — a 3000–3030
range on a $1,150 account is three legs $15 apart, not thirty-one legs.

`max_ladder_legs` caps it regardless (default 8): past that the legs are
smaller than the spread and the laddering is noise.

### 26.2 Sizing reference — the worst price in the range

Lot size is computed from the **worst** price in the range: the highest for
a buy, the lowest for a sell.

```
buy  3000-3004, stop 2990:
  reference 3004 -> stop distance 14 -> fewer lots
  reference 3000 -> stop distance 10 -> more lots
```

Size off 3004 and fill at 3000, and actual risk comes in *under* budget.
Size off 3000 and fill at 3004, and actual risk *exceeds* it. Only one of
those errors is acceptable with real money.

### 26.3 Remainder

`total_lots / n` rarely divides into whole lot steps. Allocate in units of
`broker_min_lot` rather than dividing and flooring, which strands size.

```
0.05 over 3 legs -> 5 units over 3 legs -> 2, 2, 1
```

Surplus units go to the legs nearest the **best** price — the favourable
end of the range is where the signal's edge is assumed to be. Configurable
to `near` if you would rather weight toward the legs most likely to fill.

### 26.4 One R for the whole ladder

Every leg carries the **same SL and TP**, computed once from the reference
price in §26.2.

R is not recomputed as fills arrive. This is deliberate: §23.1 requires SL
and TP to be attached at submit and held broker-side, which is impossible
if R is unknown until the last leg fills. A floating R would also mean
moving TP orders on the broker every time a leg fills, with the TP
potentially crossing the current price.

Fixed SL and TP, known before the first order leaves.

### 26.5 Partial deployment

A ladder routinely fills in part. Price touches 3001 and runs; two legs
fill, three do not.

```
planned    0.05 across 5 legs
filled     0.02 across 2 legs
```

Three consequences, all mandatory:

1. **Release the reservation.** The risk engine reserved for 0.05. The
   unfilled 0.03 is returned when the legs are cancelled, or later signals
   are blocked by exposure that does not exist (§16).
2. **Average entry is of filled legs only.** Journalled per leg and in
   aggregate. The position's real R is measured from the true average, even
   though SL and TP were set from the reference.
3. **Partial exits scale to what filled.** §17's TP1 at 40 % means 40 % of
   0.02, never of 0.05. Sizing a partial close from the intended position
   rather than the actual one is pitfall 4.

### 26.6 Unfilled legs expire

Resting limit orders outlive the setup that justified them. Price runs
away, returns ninety minutes later, and fills a leg for a trade whose
premise is long gone.

Cancel every unfilled leg on the first of:

```
ladder_ttl_minutes          default 30
the stop is hit on any filled leg
the time stop fires          max_bars_hold, 30 M5 bars
the structural premise breaks (CHoCH against the signal)
```

A ladder with no fills at TTL is journalled `ladder_expired_unfilled` — a
distinct outcome from a rejection, and one worth counting: a source whose
ranges never fill is telling you something.

### 26.7 A ladder is one position, not n positions

Both accounts are hedging accounts, so each filled leg is its own broker
ticket. Counted naively, a five-leg ladder is five positions and blows
through `max_concurrent_positions = 2` on the first signal.

```rust
pub struct LogicalPosition {
    pub id:        PositionId,
    pub signal_id: SignalId,
    pub legs:      Vec<Leg>,      // one per broker ticket
    pub planned:   Decimal,
    pub filled:    Decimal,
    pub avg_entry: Option<Decimal>,
    pub sl: Decimal,
    pub tp: Decimal,
}
```

- `max_concurrent_positions` counts **logical** positions.
- `max_total_lots` counts **filled** lots across all legs.
- Reconciliation (§23.5) maps broker tickets back to legs. A ticket with no
  matching leg is an orphan and halts, as before.

### 26.8 Throttle

§21.5 allows 3 orders with a refill of one per 20 s. A five-leg ladder
would exhaust it on a single signal and halt the system for a malfunction
that did not occur.

**The throttle counts decisions, not orders.** One ladder consumes one
token however many legs it contains. The bucket exists to catch a runaway
loop, and a runaway loop submits repeated *decisions* — which this still
catches.

Leg submission has its own limit: `max_ladder_legs` (8), and the legs go
out as one batch behind the §21.9 execution lock.
