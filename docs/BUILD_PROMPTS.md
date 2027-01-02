# Phase 2 build prompts

Four prompts for Claude Code, each a fresh session. Paste one, let it finish,
verify the gate, then start the next in a **new** session so context stays
clean.

These prompts deliberately **do not restate the spec**. They point at it.
A prompt that paraphrases `SPEC.md` creates a second, lossy copy of the
truth — which is the exact failure mode they exist to prevent.

Cover steps 1–24 of `PHASE2.md`:

| Prompt | Steps | Produces |
|---|---|---|
| 1 | 1–6 | core types, swings, indicators, structure, FVG, liquidity |
| 2 | 7–13 | order blocks, sessions, regime, Monte Carlo, survival, scoring, sizing |
| 3 | 14–19 | reservation, breaker, calendar, aggregator, ring buffer, market state |
| 4 | 20–24 | journal DB, PyO3 bindings, executor protocol, SimExecutor, pipeline |

---

## Shared rules

Every prompt repeats these. They are not boilerplate — each one maps to a
defect found in a real repository during Phase 1 research.

```
ABSOLUTE RULES — these override anything you infer.

1. Read the named SPEC.md sections IN FULL before writing code. Do not work
   from this prompt's summary of them. The prompt tells you what to build;
   SPEC.md tells you how. Where they differ, SPEC.md wins.

2. If the spec is ambiguous, silent on something you need, or contradicts
   itself — STOP AND ASK. Do not guess, do not pick a sensible default, do
   not leave a TODO and continue. This code places real trades with real
   money. A plausible guess that is wrong is worse than a question.

3. rust_decimal::Decimal for every price, lot size and money value. f64
   anywhere near money is a defect, including in tests.

4. No lookahead. A detector evaluating index i may read bars[0..=i] and
   nothing later. This is the single most common bug in the repositories
   surveyed in RESEARCH.md.

5. Implement ONLY the steps listed. Do not start the next step. Do not
   scaffold ahead. Do not add features the spec does not ask for.

6. Every module ships with unit tests that fail before the implementation
   is correct. Negative fixtures matter as much as positive ones: a
   detector that never declines is not a detector.

7. #![forbid(unsafe_code)] stays. No new dependencies without asking.

8. Before reporting done, run the gate commands and paste their real
   output. Do not summarise. Do not claim green without showing it.
```

---

## Prompt 1 — Core types and structural detectors (steps 1–6)

```
You are implementing Phase 2 of KAIROS, an XAUUSD signal-validation engine.
Repo is at ~/Projects/kairos. Nothing is implemented yet beyond a 92-line
kairos-core/src/lib.rs holding the Side enum.

READ FIRST, IN FULL, BEFORE WRITING ANY CODE:
  - PHASE1.md          (what this is, constraints, what research proved)
  - PHASE2.md          (build order, test fixtures, all 24 pitfalls)
  - SPEC.md sections 0, 1, 2, 3, 4, 6, 7, 10

ABSOLUTE RULES
1. Read those spec sections in full. Do not work from my summary below.
   Where this prompt and SPEC.md differ, SPEC.md wins.
2. If the spec is ambiguous, silent, or self-contradictory — STOP AND ASK.
   Do not guess. This code places real trades with real money.
3. rust_decimal::Decimal for every price, lot and money value. No f64.
4. No lookahead: evaluating index i may read bars[0..=i] only.
5. Implement ONLY steps 1-6. Do not start step 7.
6. Unit tests per module, negative fixtures included.
7. Keep #![forbid(unsafe_code)]. No new dependencies without asking.
8. Paste real command output before claiming done.

BUILD, IN THIS ORDER
  Step 1  kairos-core/src/model/       types per SPEC.md §0
          Gate: compiles; Decimal round-trips through serde unchanged.

  Step 2  kairos-core/src/detectors/swing.rs        SPEC.md §1
          Gate: the no-repaint test written out in §1, verbatim, passing.
          THIS IS THE CRITICAL STEP. Everything structural reads from it.
          A repainting swing detector produces a backtest that cannot be
          reproduced live, and the failure stays invisible until real money
          is on it. Do not move to step 3 until that test passes.

  Step 3  kairos-core/src/detectors/indicators.rs   SPEC.md §10
          Gate: ATR matches a hand-computed fixture you write by hand and
          verify by hand. Not by running the code and accepting the answer.

  Step 4  kairos-core/src/detectors/structure.rs    SPEC.md §2, §3, §4
          Gate: BOS and CHoCH on crafted series with known answers.
          The four-swing ordering must be exact.

  Step 5  kairos-core/src/detectors/fvg.rs          SPEC.md §7
          Gate: directional middle candle enforced, mitigation marks the
          gap spent, overlapping same-side gaps merge.
          Pitfall 2: low[i] > high[i-1] is an ordinary gap, NOT an FVG.
          The real condition spans three candles.

  Step 6  kairos-core/src/detectors/liquidity.rs    SPEC.md §6
          Gate: PDH/PDL, sweep detection, wick measured from the BODY.
          Pitfall 3: equal-level tolerance is 0.25 x ATR. Never a
          percentage of dataset range — that is lookahead and wrongly
          scaled.

FIXTURES
Create the fixtures PHASE2.md lists for these steps under tests/fixtures/.
Hand-craft them so the correct answer is known by construction. Include the
negative ones: fvg_nondirectional.json must NOT fire, ob_without_fvg.json
must NOT fire.

GATE — run these, paste the real output:
  cargo fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace

REPORT
  - every test name and whether it passes
  - the no-repaint test output specifically
  - anything in the spec you found ambiguous and how you resolved it
  - anything you could not implement and why
```

---

## Prompt 2 — Remaining detectors, simulation, scoring, sizing (steps 7–13)

```
Continuing Phase 2 of KAIROS at ~/Projects/kairos. Steps 1-6 are done and
their tests pass. You are building steps 7-13.

READ FIRST, IN FULL:
  - PHASE2.md          (build order, pitfalls — all 24 apply)
  - SPEC.md sections 5, 8, 9, 11, 12, 13, 14, 15, 16
  - the code already in kairos-core/src/ — do not duplicate it

ABSOLUTE RULES
1. Read those spec sections in full. SPEC.md wins over this prompt.
2. Ambiguous or silent spec — STOP AND ASK. Never guess. Real money.
3. Decimal everywhere. No f64 near money, including in tests.
4. No lookahead. Index i reads bars[0..=i] only.
5. Implement ONLY steps 7-13. Do not start step 14.
6. Unit tests per module, negative fixtures included.
7. Paste real command output before claiming done.

BUILD, IN THIS ORDER
  Step 7  detectors/orderblock.rs      SPEC.md §8
          Gate: BOTH definitions must agree before it fires.
          ob_with_fvg.json fires, ob_without_fvg.json does not.
          Pitfall 8: do not score order blocks by volume. MT5 reports tick
          count, not traded volume.

  Step 8  detectors/session.rs         SPEC.md §11
          Gate: killzones in UTC, and the broker day boundary at
          session_reset_hour — NOT UTC midnight.

  Step 9  detectors/regime.rs          SPEC.md §12
          Gate: trending / ranging / volatile classification on fixtures.

  Step 10 sim/monte_carlo.rs           SPEC.md §13
          Gate: same seed + same input = byte-identical output, twice in a
          row, and on a second machine. Use rand_chacha, seeded explicitly.
          Pitfall 9: an unseeded RNG makes a bad trade undebuggable.

  Step 11 sim/survival.rs              SPEC.md §13
          Gate: account-level drawdown across a sequence of trades.

  Step 12 scoring/                     SPEC.md §14, §15
          If you call detect_fvg here, pass the ATR AT THE MIDDLE CANDLE's
          index, not one ATR for the whole slice (pitfall 24). Nothing
          fails if you get this wrong — the size floor is just silently
          wrong on every gap but one.
          Gate: hard rejects fire BEFORE any scoring work happens. A signal
          that fails a hard reject must never reach the component loop.
          The weights in config are PLACEHOLDERS — do not treat them as
          tuned. Phase 3 sets them.

  Step 13 kairos-risk/src/sizing.rs    SPEC.md §16
          Gate: size below broker minimum is REJECTED, never rounded up
          (pitfall 6). Stop distance measured from the worst price when a
          range is involved (§26.2).

GATE — run these, paste the real output:
  cargo fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace

REPORT
  - every test name and pass/fail
  - proof of Monte Carlo determinism: same seed run twice, outputs identical
  - anything ambiguous in the spec and how you resolved it
  - anything not implemented and why
```

---

## Prompt 3 — Risk controls and market state (steps 14–19)

```
Continuing Phase 2 of KAIROS at ~/Projects/kairos. Steps 1-13 are done and
their tests pass. You are building steps 14-19.

READ FIRST, IN FULL:
  - PHASE2.md          (build order, pitfalls — all 24 apply)
  - SPEC.md sections 16, 17, 21, 22, 24, 25, 26
  - the code already in kairos-core/ and kairos-risk/

ABSOLUTE RULES
1. Read those spec sections in full. SPEC.md wins over this prompt.
2. Ambiguous or silent spec — STOP AND ASK. Never guess. Real money.
3. Decimal everywhere. No f64 near money.
4. No lookahead, and no CROSS-TIMEFRAME lookahead (see step 19).
5. Implement ONLY steps 14-19. Do not start step 20.
6. Paste real command output before claiming done.

BUILD, IN THIS ORDER
  Step 14 kairos-risk/src/reservation.rs    SPEC.md §16
          Gate: concurrent signals cannot double-size. Three signals each
          checking the same remaining budget must not all pass. Atomic
          check-and-decrement.

  Step 15 kairos-risk/src/breaker.rs        SPEC.md §16
          Gate: cascading loss tiers and cooldowns per config.

  Step 16 kairos-core/src/state/calendar.rs SPEC.md §25.4
          Gate: a weekend gap is EXPECTED, not an error. Gold runs roughly
          Sun 22:00 UTC to Fri 22:00 UTC. Without this, every timeframe
          invalidates and rebuilds each Monday (pitfall 22).

  Step 17 state/aggregator.rs               SPEC.md §25.1-25.3
          Gate: ONE tick stream drives all six timeframes by cascade.
          Never six independent pollers (pitfall 23) — they drift out of
          agreement and nothing fails.
          Bars close on the CLOCK, not on tick arrival (pitfall 20).
          Empty bars are SYNTHESIZED, not skipped (pitfall 21) — otherwise
          step 18's contiguity check fires every quiet minute overnight.

  Step 18 state/ring.rs                     SPEC.md §24.2
          Gate: advance() rejects a non-contiguous bar with GapError.
          Consult the calendar BEFORE raising: a gap inside a known closure
          is not a gap.

  Step 19 state/market_state.rs             SPEC.md §22.2, §22.8
          Gate: BOTH of these, written out in the spec, passing:
            - incremental_matches_batch
            - higher_tf_never_reads_a_forming_bar
          State is PER TIMEFRAME (EnumMap<Timeframe, TimeframeState>) with
          trend/liquidity/regime derived on top. A flat struct cannot hold
          H1 trend and M5 structure at once.
          A forming bar lives in a separate field detectors cannot reach.
          Retention and warmup minimums are in §22.8 and config.
          When wiring detectors in, detect_fvg needs the ATR at each
          middle candle's index, not one ATR for the slice (pitfall 24).

GATE — run these, paste the real output:
  cargo fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace

REPORT
  - every test name and pass/fail
  - incremental_matches_batch output specifically
  - higher_tf_never_reads_a_forming_bar output specifically
  - anything ambiguous and how resolved
  - anything not implemented and why
```

---

## Prompt 4 — Python layer and end-to-end pipeline (steps 20–24)

```
Finishing Phase 2 of KAIROS at ~/Projects/kairos. Steps 1-19 are done and
cargo test --workspace is green. You are building steps 20-24, which end
the phase.

READ FIRST, IN FULL:
  - PHASE2.md          (exit criteria — all seven must hold when you finish)
  - LEARNING.md        (journal schema, all 10 tables, and the tier model)
  - SPEC.md sections 21.2, 21.3, 22.5, 23, 24.3, 24.4
  - the existing empty packages under python/kairos/

ABSOLUTE RULES
1. Read those sections in full. SPEC.md and LEARNING.md win over this prompt.
2. Ambiguous or silent spec — STOP AND ASK. Never guess. Real money.
3. Decimal across the FFI boundary. A value that becomes float in transit
   is a defect. Store Decimal as TEXT in SQLite, never REAL (pitfall 10).
4. Implement ONLY steps 20-24.
5. Local env: source .venv/bin/activate first. Python 3.11, matching CI.
6. Paste real command output before claiming done.

BUILD, IN THIS ORDER
  Step 20 python/kairos/state/db.py      LEARNING.md + SPEC.md §21.2-21.3
          Gate: all 10 journal tables created, migrations, WAL pragmas set
          on every connection, single writer fed by an asyncio.Queue.
          Decimal stored as TEXT. instance_id on the decisions table.

  Step 21 crates/kairos-py/              SPEC.md §23.1
          Gate: maturin develop succeeds; Python imports the module and
          calls through; OrderIntent and Fill round-trip without touching
          float.

  Step 22 python/kairos/execution/base.py   SPEC.md §23.1
          Gate: Executor Protocol defined exactly as specified.
          OrderIntent.sl and .tp are REQUIRED, not Option/None. An order
          without a stop must be unrepresentable (pitfall 18).

  Step 23 python/kairos/execution/sim.py    SPEC.md §23.2
          Gate: ALL SIX scenarios pass — rejection, partial fill, $4 slip,
          timeout with unknown outcome, orphan position, duplicate fill.
          These are the paths a demo account will NEVER exercise, which is
          the whole reason this exists. Fills deterministic under a seed.

  Step 24 full pipeline on SimExecutor
          Gate: bars + signal -> score -> size -> fill -> journal, end to
          end, no browser, no network, running in CI.
          Sizing comes from the FILL, not the intent (pitfall 15).

GATE — run these, paste the real output:
  source .venv/bin/activate
  ruff check python tests
  pytest tests/python -q
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace

Then verify all seven PHASE2.md exit criteria explicitly, one by one, and
state for each whether it holds and what proves it.

REPORT
  - the seven exit criteria, each with its evidence
  - every test name and pass/fail
  - anything ambiguous and how resolved
  - anything not implemented and why
```

---

## What these four prompts do NOT produce

Phase 2 only. At the end of prompt 4 KAIROS can take bars and a signal and
produce a scored, sized, simulated fill with a full journal entry — offline,
deterministically, with no browser and no network.

It cannot trade. No Telegram intake, no MT5, no Playwright, no Redis, no
live position management. Those are Phase 4, and Phase 3 (validation) comes
first and may say stop.

Expect each prompt to need iteration. A step whose gate fails is a step that
is not done; the correct response is to fix it, not to move on.
