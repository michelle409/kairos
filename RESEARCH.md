# Research

Findings from analysing 28 public repositories — XAU/USD bots, Smart Money
Concepts libraries, production trading platforms, signal copiers — plus
published backtest studies.

Everything here is the reasoning behind a design decision in KAIROS. Where a
source got something wrong, the wrong version is recorded too, because the
mistake is usually more instructive than the fix.

---

## 1. What the research invalidated

### 1.1 Win rate without payoff ratio is meaningless

`MooreSi/forex-gold` is a research log that publishes negative results:

```
trades          5,203
win rate        74.5%
expectancy     -0.0845R        ← losing
avg win         0.338R
avg loss       -1.32R
profit factor   0.749
```

A 74.5% win rate, and the system loses money. This reframes the frequently
cited "PDH/PDL sweep, ~70% win rate" figure: neither that backtester nor the
write-ups quoting it report payoff ratios, so the number carries no
information about profitability.

**Gate, enforced before any signal is accepted:**

```
reject when  avg_win_R × WR  <  avg_loss_R × (1 − WR)
```

### 1.2 A shuffled-label control beat every trained model

Same repository. Randomised labels returned **+0.397R**; ridge and tree
models returned **−0.33R**. The ML gate scored **AUC 0.413** — worse than
chance, meaning it was systematically selecting losers. Every diagnostic
clustered around AUC 0.50.

A weighted scorer with 36 components is 36 parameters available for
overfitting. Every evaluation run therefore also runs with shuffled
outcomes. If the real scorer does not beat the shuffle, there is nothing to
deploy.

### 1.3 Costs consume the edge

In the same study, adding 0.25 points of cost moved expectancy from −0.154R
to −0.204R. At 0.01–0.02 lots, spread is roughly a fifth of any edge present.
Every backtest reports a cost-stressed row alongside the nominal one.

### 1.4 The most-starred SMC library has lookahead bias

`joshyattridge/smart-money-concepts`, swing detection:

```python
high.shift(-(L // 2)).rolling(L).max()    # reads L/2 bars into the future
```

Valid for offline analysis, **repaints in live trading**. Any bot importing
this backtests well and degrades in production.

Fix: confirm a swing only once `lookback` bars have closed after it.

### 1.5 Published strategies mostly do not survive costs

A study of 20 trending XAU/USD setups across 39,947 trades found the best
performer returned +0.0068R per trade — not separable from zero after
spread and commission. Several session-breakout strategies were clearly
negative (London killzone breakout: −0.0801R over 1,208 trades).

---

## 2. Detection algorithms

### 2.1 Fair value gap

Requires a directional middle candle. Without that filter, ordinary noise
registers as imbalance.

```
bullish:  high[i-1] < low[i+1]   and  close[i] > open[i]
bearish:  low[i-1]  > high[i+1]  and  close[i] < open[i]

zone_bull = (low[i+1],  high[i-1])
zone_bear = (low[i-1],  high[i+1])
```

Additional state:

- **Merge** consecutive overlapping gaps — max top, min bottom
- **Mitigation**: first bar from `i+2` where `low <= top` (bullish) or
  `high >= bottom` (bearish). A mitigated gap is spent.
- **Size floor**: `max($1.50, 0.5 × ATR)` on XAU

### 2.2 Two repositories implement FVG incorrectly

```
wrong:   low[i] > high[i-1]      adjacent candles — an ordinary gap
right:   low[i] > high[i+2]      three candles, skipping the middle
```

Both repositories making this error also omitted displacement confirmation
and FVG confluence on order blocks — the configuration measured at −7.1R.

### 2.3 Swing detection

1. Detect pivots at lookback N
2. Confirm only after N bars have closed — no repaint
3. Alternation pass: iteratively drop consecutive same-type swings, keeping
   the extreme, so the series is strictly high/low/high/low

Step 3 is not optional. A 3-bar lookback produces clusters without it.

### 2.4 Break of structure and change of character

Over the last four alternating swings (`L` = levels):

```
bull BOS     [-1, 1,-1, 1]   L[-4] < L[-2] < L[-3] < L[-1]
bear BOS     [ 1,-1, 1,-1]   L[-4] > L[-2] > L[-3] > L[-1]
bull CHoCH   [-1, 1,-1, 1]   L[-1] > L[-3] > L[-4] > L[-2]
bear CHoCH   [ 1,-1, 1,-1]   L[-1] < L[-3] < L[-4] < L[-2]
```

A break counts only once **later confirmed** by a close beyond the level.
Overlapping earlier unbroken structures are invalidated.

### 2.5 Order blocks

Two definitions, both required to agree:

- **Swing-based** — the extreme candle between the last swing high and the
  candle that closed above it
- **FVG-adjacent** — the last opposing candle before a fair value gap

Measured: order block with FVG returned **+36.8R** over 108 trades (46.3%
win rate, PF 1.62); order block without FVG returned **−7.1R** over 72
trades (31.9% win rate, PF 0.86). Requiring both definitions enforces the
distinction structurally rather than by convention.

Track **breaker** state — a mitigated block flips polarity.

Do not score by volume. MT5 reports tick volume, not traded volume; on XAU
it is noise.

### 2.6 Equal highs and lows

```
tolerance = 0.25 × ATR(14)
```

The library implementation used 1% of the full dataset range, which is both
lookahead and wrongly scaled — roughly $3 across 60 days of gold. A
gold-specific bot used a fixed $0.30, which is closer but does not adapt.

### 2.7 Liquidity grab

Wick measured from the candle **body**, not as a proportion of range:

```
wick >= $1.00
```

Ratio tests misclassify doji candles.

### 2.8 Staleness

```
max_bars_since_structure = 3
```

A sweep twenty bars old is history, not a setup.

### 2.9 Market regime

GMM-based classification into trending / ranging / volatile, with duration
statistics. The same signal behaves differently across regimes; regime
modulates the score rather than only scaling the stop.

---

## 3. Architecture

From `nautechsystems/nautilus_trader` (3,419 Rust files, institutional) and
`nkaz001/hftbacktest`.

### 3.1 Crate layout

```
kairos-core/   pure Rust — model, detectors, simulation
kairos-risk/   sizing, reservations, breakers
kairos-py/     PyO3 aggregator → _libkairos.so
```

Bindings gated behind a feature so detectors stay testable under plain
`cargo test`:

```rust
#[cfg_attr(feature = "python", pyo3::pyclass(module = "kairos.risk"))]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskConfig { /* ... */ }
```

### 3.2 Money arithmetic

`rust_decimal::Decimal` throughout. No `f64` anywhere near a price, a
balance or a size. Every operation is checked, with explicit overflow
errors.

### 3.3 Reservations

Between submit and venue acknowledgement, margin is not yet reflected in the
reported balance. Two signals arriving seconds apart will both read full
equity and both size against it.

```rust
struct Reservation {
    signal_id: SignalId,
    exposure:  ReservedExposure,
}

enum ReservedExposure {
    Balance(Money),
    Position { side: Side, quantity: Decimal },
}
```

Risk checks subtract unreflected reservations from free balance.
Held in Redis, keyed by signal id.

This is the mechanism that makes multi-channel intake safe.

### 3.4 Trading state

```rust
enum TradingState { Active, Reducing, Halted }
```

One gate ahead of every check. The circuit breaker sets `Reducing`
(exits only) or `Halted`.

### 3.5 Order lifecycle

```
Validated → Submitting → Submitted → Filled | Rejected | Failed
```

`Submitting` must be distinct from `Submitted`. Browser automation can die
mid-click, and that state is not "no order" — it is "unknown".

### 3.6 Reconciliation

Browser automation desynchronises. Every 30 seconds:

1. read the broker's position table
2. compare against local state
3. report any discrepancy
4. **trust the broker**

Local state is a cache. It can be wrong, and when it is, the broker wins.

### 3.7 Retries

```
max_retries   3
initial_delay 1000 ms
max_delay     10 s
backoff       2.0
jitter        100 ms
timeout       30 s
```

From their retry module: a timed-out submission **may have filled**. Reads
retry freely. Writes never retry blind — reconcile first, then decide.

### 3.8 Determinism

A `Clock` trait with virtual and live implementations. Nothing calls
`SystemTime::now()` directly. Simulation RNG seeded explicitly, using
ChaCha so results reproduce across platforms.

### 3.9 Backtest and live parity

One `MarketAccess` trait, implemented by the live client and by historical
replay. The validator is generic over it, so the same code path runs in
both. This is what makes a thousand-run test suite meaningful.

### 3.10 Latency belongs in the simulation

`hftbacktest` models entry and response latency separately and supports
replaying recorded latency distributions rather than assuming a constant.

Browser click-to-fill is roughly 1.5 s. On gold that is $1–3 of slippage.
Against an $11 stop, **10–25% of the risk is consumed before the position
exists**. A simulation of price paths alone systematically overstates every
score.

Measure real fill latency; feed the empirical distribution in.

---

## 4. Risk engine

### 4.1 Layered multipliers

```
risk  = base_pct                              # 0.7%
risk *= 1 + k × (atr_now / sma(atr) − 1)      # k = 0.8
risk  = clamp(risk, min_pct, max_pct)
risk *= context_quality                       # weekday × hour
risk *= equity_drawdown_guard()               # shrinks as equity falls
risk *= safety_factor                         # 0.5
```

`context_quality` is a configurable map, which also serves as the hook for
per-source trust weighting. The drawdown guard tracks the equity peak
continuously, not only per day.

### 4.2 Tighten filters in weak context, do not merely deduct points

The source implementation raises its entry bars when context quality falls
below 0.35 — increasing the ADX minimum, the impulse multiplier, the close
position requirement.

KAIROS does the equivalent by raising the **score threshold** outside
killzones rather than only subtracting the timing component. A signal in
poor context must be better, not merely able to make the points up
elsewhere.

### 4.3 Sizing

Use the broker's own profit calculation, not tick value — tick value is
unreliable on metals.

```
loss_per_lot(sl_points):
    OrderCalcProfit(BUY, sym, 1.0, price, price − sl_points × point)
    fallback: sl_points × value_per_point

lots = normalize(equity × risk_pct / loss_per_lot(sl_points))
```

Equity, not balance.

### 4.4 Normalisation rounds down and may return zero

```
lots = floor(lots / step) × step
if lots < broker_min:  reject the trade
```

A trade whose minimum lot exceeds the risk budget is skipped, never
rounded up. On a small account with a 0.01 floor, wide-stop signals must be
declined — rounding up silently breaches the risk limit.

### 4.5 Daily loss in R

```
daily_loss_R −= 1.0 per stop-out
halt at −3.0R
```

Normalises across varying position sizes in a way a dollar cap does not.

```
effective_threshold = min(absolute_cap, balance × pct_cap)
```

### 4.6 Spread and volatility gates

```
reject when spread > 0.30 × ATR(M1)
reject when ATR(M1) < 120 points
```

A relative spread gate beats a fixed cap: gold spreads widen with
volatility, so a fixed cap blocks exactly the conditions worth trading.

### 4.7 Cascading loss tiers

```
−2%  alert
−3%  half size
−4%  quarter size
−5%  halt new entries
−6%  force close
```

Plus a halt after three consecutive losses. A single binary breaker
discards the information in the intermediate range.

### 4.8 Cooldowns

```
after a stop-out            15 min
after an order failure      60 s
first minutes of each hour  2 min   (rollover spread spikes)
```

### 4.9 Day boundary

The daily counter resets on the broker's trading day, not UTC midnight.

### 4.10 Stop clamps

```
min $3,  max $20
```

A grid-searched alternative from one source used $2–$5; the wider band is
the conservative starting point pending our own search.

---

## 5. Position management

### 5.1 Partial exits

```
TP1  1.0R   close 40%   stop → breakeven + $0.50
TP2  1.5R   close 35%
runner 25%  trail $3 behind price, stepping every $5 of profit
```

Ratchet guard: a new stop is accepted only if strictly better than the
current one. Stops never loosen.

Two bugs to avoid, both present in the source implementation:

- partial sizes must be a fraction of **remaining** lots, not original
- take-profit levels must be evaluated **independently**; a fast spike
  through two levels in one tick must process both

### 5.2 Time stop

```
max_bars_hold = 30      # M5 — 2.5 hours
```

Five of eight analysed bots have one. A position that has neither resolved
nor progressed is capital doing nothing at risk.

### 5.3 Unresolved counts as a loss

```python
if outcome == "OPEN":
    outcome = "LOSS"
```

Prevents optimistic accounting of trades that never closed.

---

## 6. State recovery

The single highest-value pattern found.

```
on startup:
    replay 3 days of broker deal history
    rebuild trades_today, daily_loss_R, last_stop_time
```

Rebuilt from **broker history**, not local state, so it survives a crash, a
flushed cache or a reboot.

Without it, the bot restarts after losing 2R and resumes with a clean
counter — which is how a daily loss limit silently stops existing.

---

## 7. Signal intake

### 7.1 No usable parser exists in the sample

`TG2MT5` is a showcase README; its source is explicitly withheld.
`zrakd/mt5-risk-management-ea` is mislabelled — it contains C# banking
dialog code. The parser is built from scratch.

### 7.2 Message taxonomy

```
signal | tp1_hit | tp2_hit | sl_hit | approaching | running | closed
```

### 7.3 Deduplication

```
message id → content hash (60 s window) → cooldown → open-position check
```

### 7.4 Edits

Signal providers edit messages after posting — commonly to correct a stop.
Deduplicating on message id alone treats the correction as a duplicate and
silently discards it.

Edit events map to **modify** actions on live positions.

---

## 8. Validation methodology

From `hungpixi/xauusd-smc-signal-engine`, the most rigorous pipeline in the
sample.

### 8.1 Walk-forward

Six months train, one month test, rolling. Report expectancy **per month**
and the count of positive months. A strategy that is positive overall but
positive in only four months of twelve is regime-dependent.

### 8.2 Threshold search, not a chosen number

Sweep the acceptance threshold and report trade count, win rate, expectancy
and trades per month at each level. Take the plateau, not the peak.

The 65 in the current config is a placeholder. It has not been searched.

### 8.3 Sensitivity tables

Every tunable parameter gets one. A plateau is a real optimum; a spike is
an artefact.

Observed in one source (take-profit as ATR multiple):

```
4.0   WR 38.2%   PF 1.09
6.0   WR 25.8%   PF 1.17     ← plateau
7.0   WR 20.1%   PF 1.14
8.0   WR 16.3%   PF 1.08
```

Risk percentage against drawdown was linear below 0.30% and non-linear
above it (0.35% → 12.1% drawdown).

### 8.4 Required reporting

```
trades | expectancy_R | WR | avg_win_R | avg_loss_R | payoff | PF | maxDD
+ shuffled-label control row
+ cost-stressed row (+0.25 pt)
```

### 8.5 Account survival

Path simulation of a single trade answers the wrong question. A second
simulator runs 30 days × 3 trades per day against a trailing drawdown floor
that ratchets with the equity high-water mark, and answers whether the
configured risk survives a realistic losing streak.

---

## 9. Scoring

### 9.1 Higher-timeframe bias is a gate, not a component

```
bias = structure(candles_1h)
if bias is NEUTRAL:        discard
if signal.side != bias:    discard
# scoring begins only here
```

A weighted component can be outvoted. A gate cannot.

### 9.2 Weights

| Component | Points |
|---|---|
| Market structure | 30 |
| Liquidity sweep | 25 |
| Imbalance and displacement | 20 |
| Risk and context | 15 |
| Session timing | 10 |

### 9.3 Hard rejects, bypassing scoring

- higher-timeframe bias neutral or opposed
- no stop in the signal
- reward-to-risk below 1.2
- stop outside the clamp band
- spread above 0.30 × ATR(M1)
- ATR below the volatility floor
- computed lot size below broker minimum
- payoff-ratio gate fails
- loss tier at halt
- inside a cooldown window

### 9.4 Thresholds

Context-adaptive, pending the search in §8.2:

```
killzone, clean regime    65
outside killzone          75
poor regime or thin book  80
```

### 9.5 Two-sided breakout window

For signals whose entry has not yet triggered:

```
window_top    = last_high + range × offset
window_bottom = last_low  − range × offset
```

Breaking the success side confirms. Breaking the failure side resets to
armed — it indicates instability, not an inverse signal.

---

## 10. Without precedent

Searching all 28 repositories for pyramiding, scaling in, conflict
resolution or opposing-signal handling returns nothing.

**Multi-source arbitration and scaling into a winning position have no
implementation in this sample.** They are built from first principles and
warrant the heaviest testing.

```
conflicting signals within the window:
    score each independently
    apply the structure gate — usually eliminates one
    if both survive: take the higher, require a margin of 15 points
    if the margin is smaller: take neither

confirming signal while positioned:
    require the open position to be in profit
    require combined risk within the per-trade limit
    check reservations for in-flight orders
    require the new score to be at least the original
    add only within the remaining lot budget
    tighten the stop to the better of the two
```

---

## Sources

**Studied closely**

| Repository | For |
|---|---|
| `nautechsystems/nautilus_trader` | architecture, risk engine, reconciliation |
| `MooreSi/forex-gold` | negative results, shuffled-label methodology |
| `hungpixi/xauusd-smc-signal-engine` | walk-forward, threshold search |
| `joshyattridge/smart-money-concepts` | detection algorithms, and their bugs |
| `BosSis1/XAU-USD-Signal-Bot` | scoring structure, gold-specific thresholds |
| `ricardobarato/xauusd-mt5-expert-advisor` | layered risk, state recovery |
| `nkaz001/hftbacktest` | latency modelling, fill realism |
| `rithsila/mt5-sniper-strategy-ea` | progressive breakeven ladder |
| `dzakiart19/xauusdbottelev2` | partial exit tiers |

**Useful in part**

`MT5-Automation-Labs/mt5-xauusd-bot` (risk manager structure) ·
`maker-tung/xauusd-trend-follow` (sensitivity tables) ·
`smtlab/smartmoneyconcepts` (order block from FVG) ·
`starckyang/smc_quant` (detection sequencing) ·
`triqbit/mt5-ai-xauusd-trader` (regime detection, cascading tiers) ·
`ilahuerta-ia/mt5_live_trading_bot` (two-sided breakout window) ·
`martin254/asian-turtle-soup-trading-bot` (state machine shape; code broken)

**No usable source**

`nguyendunghd69-hash/TG2MT5` (showcase only) ·
`zrakd/mt5-risk-management-ea` (mislabelled) ·
`cedinvest/awesome-smart-money-concepts` (link list) ·
`hansparson/metatrader5-xauusd-bot` (no published backtest; confidence
threshold 0.45, below chance)

---

## 11. Detector registry

Every detector, with its evidence and its status. Nothing in the build that
is not on this list; nothing on this list without a reason to be.

**Evidence** is what the research actually supports:
*measured* — a published backtest with trade counts;
*structural* — no standalone number, but it gates or feeds a measured one;
*unverified* — widely taught, no result we could confirm. Unverified
detectors ship behind a config flag, default off, until our own walk-forward
says otherwise.

### Structure — 30 points

| # | Detector | Evidence | Note |
|---|---|---|---|
| 1 | Swing high / low | structural | 3-bar lookback, confirmed after N closes, alternation enforced |
| 2 | Trend state (HH/HL vs LH/LL) | structural | The 1H gate. Vetoes, does not score |
| 3 | BOS — break of structure | measured | 4-swing ordering, §2.4. Confirm-or-discard |
| 4 | CHoCH — change of character | measured | Same ruleset, inverted ordering |
| 5 | MSS — market structure shift | structural | A CHoCH that follows a sweep. The entry trigger |
| 6 | Equal highs / lows | structural | Tolerance 0.25 × ATR, not % of range |

### Liquidity — 25 points

| # | Detector | Evidence | Note |
|---|---|---|---|
| 7 | PDH / PDL sweep | measured | 85% of days take one side. Payoff ratio unverified — see §1.1 |
| 8 | Previous week H/L | unverified | Same mechanic, higher timeframe. No separate backtest found |
| 9 | Asian range H/L | measured | Swept before London on 47% of days |
| 10 | Session range sweep | structural | London range taken during NY |
| 11 | Liquidity pool map | structural | Untapped swings where stops cluster |
| 12 | Sweep detection | measured | Wick through + close back. Raw version won 8.2% of 733 — needs MSS |
| 13 | Turtle Soup | measured | Failed breakout reversal. 33.5% WR over the 20-strategy study — marginal |
| 14 | Judas Swing | measured | False move at London open. Negative expectancy standalone |

### Imbalance — 20 points

| # | Detector | Evidence | Note |
|---|---|---|---|
| 15 | FVG | measured | PF 1.18 on gold alone. Directional middle candle required |
| 16 | FVG retest entry | measured | Entry at 50% of the gap |
| 17 | Inverse FVG | unverified | Mitigated gap flips polarity. Taught widely, no result found |
| 18 | Order block | measured | +36.8R with FVG, −7.1R without. Both definitions must agree |
| 19 | Breaker block | unverified | Failed OB that flips. No standalone number |
| 20 | Displacement candle | structural | Momentum confirmation after a sweep |
| 21 | Nested FVG confluence | unverified | 15m inside 1H inside 4H. Plausible, unmeasured |

### Timing — 10 points

| # | Detector | Evidence | Note |
|---|---|---|---|
| 22 | Killzone classifier | measured | NY AM $23/hr vs London $14/hr |
| 23 | London–NY overlap | measured | 25–30% of daily volume in 3 hours |
| 24 | Silver Bullet window | measured | 10:00–11:00 NY. −0.07R in the 20-strategy study |
| 25 | Power of 3 | measured | 35.5% WR, +0.002R. Indistinguishable from zero |
| 26 | News blackout | structural | No entry ±15 min around high-impact USD releases |

Detectors 24 and 25 are in the registry because they were tested and
**failed**. They are recorded so nobody re-adds them later believing they
were overlooked.

### Statistical

| # | Method | Evidence | Note |
|---|---|---|---|
| 27 | Monte Carlo path replay | structural | 1,000–10,000 draws from the instrument's own bars, plus fill latency (§3.10) |
| 28 | Historical setup replay | structural | Same rule over the prior 60 sessions |
| 29 | ATR normalisation | structural | Is this stop plausible for current volatility |
| 30 | Per-source win rate | structural | Channel trust weight, learned from outcomes |
| 31 | Account survival sim | structural | 30 days × 3 trades against a ratcheting drawdown floor |

### Risk and execution — 15 points

| # | Control | Evidence | Note |
|---|---|---|---|
| 32 | Dynamic position sizing | structural | Broker profit calc, floor to step, reject below minimum |
| 33 | Reward-to-risk gate | measured | Reject < 1.2. Target 1.5 — 2R+ degrades win rate on gold |
| 34 | Spread filter | measured | Relative: > 0.30 × ATR(M1) rejects |
| 35 | DXY correlation | unverified | Gold inverse to the dollar. Directionally accepted, strength unmeasured |
| 36 | Exposure cap and breakers | structural | Cascading tiers, cooldowns, concurrency limit |

### Tested and excluded

Not in the build. Recorded so the decision is not silently reversed.

| Strategy | Result |
|---|---|
| RSI mean reversion | 33.0% WR, PF 0.98 over 261 trades |
| EMA 9/21 crossover | 32.4% WR, PF 0.96 |
| London killzone breakout | −0.0801R over 1,208 trades |
| NY killzone breakout | −0.0698R over 1,217 trades |
| Order block without FVG | 31.9% WR, −7.1R over 72 trades |
| Raw sweep fade, no MSS | won 8.2% of 733 trades |
| Volume-weighted OB scoring | MT5 reports tick volume, not traded volume |

### Count

36 detectors: 20 measured, 11 structural, 5 unverified.

The five unverified ones (8, 17, 19, 21, 35) ship disabled. Enabling any of
them requires a walk-forward run showing it adds expectancy over the
36-detector baseline — not that it looks sensible.

---

## 12. Implementation

This document records findings and the reasoning behind them. The
implementable form — exact algorithms, conditions, thresholds, types and
required tests — is [`SPEC.md`](SPEC.md).

Where the two disagree, SPEC.md is authoritative: it is what the code is
built against.
