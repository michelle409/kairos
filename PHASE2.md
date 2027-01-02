# Phase 2 — Core engine

**Status: not started.**
**Entry:** Phase 1 complete ✅
**Read first:** [`PHASE1.md`](PHASE1.md), then [`SPEC.md`](SPEC.md).

---

## Goal

Implement every detector in `SPEC.md`, the incremental `MarketState`, the
scoring engine, the Monte Carlo simulator, the risk engine, the journal
schema from [`LEARNING.md`](LEARNING.md), and the executor Protocol with
its simulated implementation.

No Telegram, no MT5, no network. Phase 2 takes bars in and produces a score
and a sizing decision. Everything is testable offline.

---

## Exit criteria

All seven must hold.

1. Every detector in `SPEC.md` implemented, each with unit tests.
2. **The no-repaint test in `SPEC.md` §1 passes.** Non-negotiable.
3. **`incremental_matches_batch` in `SPEC.md` §22.2 passes.** An incremental
   state that drifts from a batch rebuild invalidates every backtest.
4. Monte Carlo reproducible: same seed, same input, identical output, on
   both machines.
5. Journal schema created, and every decision writes a complete row set —
   signal, snapshot, component breakdown, decision.
6. **All six `SimExecutor` scenarios in `SPEC.md` §23.2 pass**, and the
   whole pipeline runs end to end on `SimExecutor` with no browser.
   `higher_tf_never_reads_a_forming_bar` (§22.8) passes, and `advance()`
   rejects a non-contiguous bar (§24.2).
7. `cargo clippy --workspace --all-targets -- -D warnings` clean,
   `cargo test --workspace` green.

---

## Build order

Each step is testable before the next. Do not work ahead.

| # | Module | Gate |
|---|---|---|
| 1 | `kairos-core/model/` | types compile; Decimal round-trips through serde |
| 2 | `kairos-core/detectors/swing.rs` | **the no-repaint test** |
| 3 | `kairos-core/detectors/indicators.rs` | ATR matches a hand-computed fixture |
| 4 | `kairos-core/detectors/structure.rs` | BOS/CHoCH on a crafted series |
| 5 | `kairos-core/detectors/fvg.rs` | directional filter, mitigation, merge |
| 6 | `kairos-core/detectors/liquidity.rs` | PDH/PDL, sweep, wick-from-body |
| 7 | `kairos-core/detectors/orderblock.rs` | both definitions must agree |
| 8 | `kairos-core/detectors/session.rs` | killzones, broker day boundary |
| 9 | `kairos-core/detectors/regime.rs` | trending/ranging/volatile |
| 10 | `kairos-core/sim/monte_carlo.rs` | seed determinism |
| 11 | `kairos-core/sim/survival.rs` | account-level drawdown |
| 12 | `kairos-core/scoring/` | hard rejects fire before scoring |
| 13 | `kairos-risk/sizing.rs` | rejects below broker minimum |
| 14 | `kairos-risk/reservation.rs` | concurrent signals cannot double-size |
| 15 | `kairos-risk/breaker.rs` | cascading tiers, cooldowns |
| 16 | `kairos-core/state/calendar.rs` | a weekend gap is expected, not an error (§25.4) |
| 17 | `kairos-core/state/aggregator.rs` | one tick stream → six timeframes; empty bars synthesized (§25.1–25.3) |
| 18 | `kairos-core/state/ring.rs` | rejects a non-contiguous bar with `GapError` (§24.2) |
| 19 | `kairos-core/state/market_state.rs` | **`incremental_matches_batch` (§22.2)** and **`higher_tf_never_reads_a_forming_bar` (§22.8)** |
| 20 | `python/kairos/state/db.py` | journal schema, migrations, WAL pragmas, single-writer queue (`SPEC.md` §21.2–21.3) |
| 21 | `kairos-py/` | Python imports and calls through |
| 22 | `python/kairos/execution/base.py` | Protocol defined; `OrderIntent`/`Fill` round-trip from Rust without touching float |
| 23 | `python/kairos/execution/sim.py` | **all six scenarios in §23.2** |
| 24 | full pipeline on `SimExecutor` | bars + signal → score → size → fill → journal, in CI |

**Step 2 is the one to get right.** Everything structural reads from swing
detection. A repainting detector produces a backtest that cannot be
reproduced live, and the failure is invisible until real money is on it.

**Step 19 is new and easy to skip.** Scoring against a freshly built state
works fine in a test and is wrong in production: the signal waits on a
recompute it did not cause. Build the incremental state before the scorer
depends on batch behaviour.

**Steps 22–24 end the phase, not Phase 4.** `SimExecutor` has no network
and no browser, so it belongs here — and building it now is what makes the
rejection, partial-fill, slip and timeout paths testable at all. A demo
account will never exercise them: it fills everything, instantly, at the
quoted price.

---

## Test fixtures needed

Hand-crafted series where the correct answer is known by construction, not
by running the detector and accepting what it says.

| Fixture | Purpose |
|---|---|
| `swings_alternating.json` | clean H/L/H/L, known indices |
| `swings_clustered.json` | consecutive same-kind, tests the alternation pass |
| `bos_bull.json` / `bos_bear.json` | the four-swing ordering |
| `choch_bull.json` / `choch_bear.json` | inverted ordering |
| `fvg_valid.json` | gap with directional middle candle |
| `fvg_nondirectional.json` | gap whose middle candle is wrong — must **not** fire |
| `fvg_mitigated.json` | gap later entered — must mark mitigated |
| `sweep_clean.json` | wick through, close back |
| `sweep_doji.json` | small body — wick-from-body must still measure correctly |
| `ob_with_fvg.json` | both definitions agree — must fire |
| `ob_without_fvg.json` | only swing definition — must **not** fire |
| `xauusd_60d_m5.parquet` | real bars for Monte Carlo and the repaint test |
| `exec_reject.json` | broker refuses — state must not change |
| `exec_partial.json` | 0.01 requested, 0.004 filled |
| `exec_slip.json` | fill $4 from intent — R recomputed from the fill |
| `exec_timeout.json` | no response — must reconcile, never blind-retry |
| `exec_orphan.json` | `positions()` returns one KAIROS does not know — must halt |
| `exec_dup_fill.json` | same client id twice — must deduplicate |

The negative fixtures matter as much as the positive ones. A detector that
never declines is not a detector.

---

## Pitfalls

Carried from the research. Each is a real defect found in a real repository.

1. **Lookahead in swing detection.** `shift(-N)` reads the future. Confirm
   after `lookback` bars close.
2. **FVG on adjacent candles.** `low[i] > high[i-1]` is an ordinary gap.
   The real condition spans three candles: `low[i] > high[i+2]`.
3. **Equal-level tolerance as a percentage of dataset range.** Lookahead
   and wrongly scaled — about $3 on 60 days of gold. Use `0.25 × ATR`.
4. **Partial closes sized from the original position** rather than the
   remaining one.
5. **Sequential take-profit evaluation.** TP2 gated on TP1 having been
   processed means a fast spike through both fills the second a tick late.
6. **Rounding lot size up** when it falls below the minimum. Reject.
7. **`f64` anywhere near money.** Decimal, throughout.
8. **Scoring order blocks by volume.** MT5 reports tick count.
9. **Unseeded RNG.** A non-reproducible simulation cannot be debugged.
10. **Storing Decimal as SQLite `REAL`.** It is a double. Store `TEXT`.
11. **Rate-limit state in process memory.** A restart resets it, which
    disables the throttle during the crash-loop it exists to catch. Redis.
12. **No single-instance lock.** Two machines on one account double-trade
    at twice the intended risk, neither aware of the other (`SPEC.md` §21.6).
13. **Incremental state drifting from a batch rebuild.** Silent, and it
    makes the backtest and live disagree about the same bars. Test it.
14. **Blind resend after a timeout.** If the connection drops before
    confirmation, the order may already be live. Query by client id first
    (`SPEC.md` §23.5).
15. **Sizing from the intent rather than the fill.** A partial fill or a
    slip means the position and its R are not what the risk engine
    computed. Recompute from what actually filled.
16. **Splicing a bar across a feed gap.** Silent, and it corrupts every
    lookback window spanning the hole — an ATR over bars that aren't
    evenly spaced, a swing confirmed because its invalidating bars never
    arrived. `advance()` must reject a non-contiguous bar (`SPEC.md` §24.2).
17. **A forming higher-timeframe bar reaching a detector.** The §1
    no-repaint test is single-timeframe and will not catch it. An H1 bar
    is readable only once it has closed (`SPEC.md` §22.8).
18. **`sl` as `Option<Decimal>`.** An order without a stop must be
    unrepresentable, not merely discouraged. Stops are broker-side and
    attached at submit (`SPEC.md` §23.1).
19. **Trading before warmup completes.** A restarted process will happily
    score against a trend built from twenty H1 bars and report full
    confidence (`SPEC.md` §22.8).
20. **Closing a bar only when the next tick arrives.** Gold at 03:00 is
    quiet, not broken. The cascade stalls, `as_of` freezes, and the
    staleness gate rejects signals in a working market. Close on the
    clock (`SPEC.md` §25.2).
21. **Skipping empty bars.** A minute with no ticks must still produce a
    bar, or §24.2's contiguity check invalidates the timeframe every
    quiet minute overnight (`SPEC.md` §25.3).
22. **No market calendar.** A weekend is a 47-hour gap. Without a
    calendar every timeframe invalidates and rebuilds each Monday
    (`SPEC.md` §25.4).
23. **Polling each timeframe separately.** They drift out of agreement
    and nothing fails — H1 trend can contradict the M5 bars beneath it
    while both are individually correct. Derive all six from one tick
    stream (`SPEC.md` §25.1).
24. **Passing one ATR for a whole slice of candles.** `detect_fvg` takes a
    scalar `atr`, which by SPEC.md line 13 means the ATR *at the index in
    question* — the middle candle of each gap. A caller that computes one
    ATR and passes it for the entire slice gets the size floor wrong on
    every gap but one, and nothing fails. The detector cannot catch this;
    only the call site can. No call site exists yet — it lands in scoring
    or market state.
25. **A library Normal distribution in the Monte Carlo.** Box-Muller and
    Ziggurat both route through `ln`/`sqrt`/`sin`, and libm results differ
    between platforms — so the same seed gives different bytes on two
    Macs, which is exit criterion 4. Irwin-Hall with integer arithmetic
    instead (`SPEC.md` §13). This one looks like cleanup when someone
    finds it later; it is not.
26. **One RNG drawn sequentially across Monte Carlo replays.** The result
    then depends on completion order, so the loop can never be
    parallelised without changing its output. Derive a per-replay seed
    (`SPEC.md` §13).
27. **Conflating planned R with realised R.** Monte Carlo anchors to the
    intended stop distance; the journal records what the fill actually
    returned. Comparing them without saying which is which makes every
    expectancy number suspect (`SPEC.md` §13.3).
28. **An uncommitted `Cargo.lock`.** Exit criterion 4 requires Monte Carlo
    to produce identical output on both machines. Without a committed lock
    file, CI and each Mac resolve their own dependency versions, and a
    different `rust_decimal` or `rand_chacha` build can change numerical
    behaviour silently. KAIROS is an application, not a library: commit
    the lock.

---

## Not in this phase

Telegram, MT5, Playwright, Redis, live position management, the backtest
harness, any network call.

Phase 2 takes bars and a signal and produces a score, a size, and a
simulated fill — end to end, offline, deterministic. The only thing Phase 4
then replaces is which `Executor` implementation is plugged in.
