# KAIROS — phases

The project is split into phases so work can be resumed cold. Each phase
has its own document with full context: a fresh session reads the phase
file and knows everything needed to continue.

**Read the phase file before working on that phase.** Do not rely on
conversation history.

| Phase | Scope | State | Document |
|---|---|---|---|
| 1 | Research and foundation | **complete** | [`PHASE1.md`](PHASE1.md) |
| 2 | Core engine — detectors, market state, scoring, simulation, journal, executor Protocol + sim | not started | [`PHASE2.md`](PHASE2.md) |
| 3 | Validation — backtest harness, walk-forward, shuffled control | not started | `PHASE3.md` |
| 4 | Execution — Telegram intake, Playwright executor, position management | not started | `PHASE4.md` |
| 5 | Learning — adaptation layer on top of the journal | not started | `PHASE5.md` |
| 6 | Live micro — smallest lot, real fills, operational proof | not started | `PHASE6.md` |
| 7 | Size up — gated on Phase 3 evidence and Phase 6 cleanliness | not started | `PHASE7.md` |

---

## Entry and exit criteria

A phase is not complete because the code was written. It is complete when
the exit criterion is demonstrably met.

### Phase 1 — Research and foundation
**Exit:** 28 repositories analysed, 36 detectors specified, repository
with green CI and secret hygiene. ✅ Met.

### Phase 2 — Core engine
**Entry:** Phase 1 complete.
**Exit:** every detector in `SPEC.md` implemented and unit-tested; the
no-repaint test in §1 passes; `incremental_matches_batch` in §22.2 passes;
Monte Carlo reproducible from a seed; the journal schema exists and every
decision writes to it; the `Executor` Protocol is defined and `SimExecutor`
passes all six scenarios in §23.2, with the pipeline running end to end
against it and no browser involved.

### Phase 3 — Validation
**Entry:** Phase 2 complete.

**Design constraint, not an entry gate:** threshold search must score every
signal once and sweep the stored component breakdowns, never re-run the
backtest per candidate (`SPEC.md` §22.2). A full two-year pass measures at
~11 minutes, which is fine once and unacceptable a hundred times. Detector
output does not depend on the threshold, so re-running them is wasted work
however fast they become.
**Exit:** backtest over ≥2 years of XAUUSD data with the full reporting
format; threshold search run and a plateau chosen; walk-forward showing
positive expectancy in ≥8 of 12 months; **the scorer beats its shuffled
control**. If it does not, the honest outcome is to stop.

### Phase 4 — Execution
**Entry:** Phase 3 passed.
**Scope note:** the executor interface already exists from Phase 2. This
phase adds Telegram intake, the Playwright implementation behind the same
Protocol, and live position management. Nothing upstream of the Protocol
changes.
**Exit:** signals flow Telegram → parse → score → decide → MT5 demo
account → position managed to close, end to end, with reconciliation
against broker state and no manual intervention; the warm/cold state
machine rejects rather than placing late; `touch ~/.kairos/HALT` stops
trading within one order.

### Phase 5 — Learning
**Entry:** Phase 4 complete and ≥100 journalled trades.
**Exit:** tier-1 adaptation running (see `LEARNING.md`); tier-2 proposals
generated and reviewable; no tier-3 change applied without the full
Phase 3 suite re-run.

### Phase 6 — Live micro

**Revised.** This phase was originally 90 days of demo paper trading. It is
now a short demo soak followed by live trading at the broker minimum.

The reason is that **demo fills are fiction.** A demo account fills
everything, instantly, at the quoted price. Ninety days of that never
exercises a rejection, a partial fill, a requote or a slip — the paths most
likely to cost money — so it cannot prove operational correctness no matter
how long it runs.

**Entry:** Phase 5 running.

**Stage A — demo soak, ~3 days.** Plumbing only: session stays up, orders
route, fills parse, reconciliation catches a deliberately induced
mismatch, the kill switch works. Nothing about strategy.

**Stage B — live at 0.01 lots.** Real account, broker minimum size. On
XAUUSD that is roughly $11 of risk against a typical stop — about 1 % of a
$1,150 account. Real fills, real slippage, real rejections, trivial
exposure.

**Exit is operational, not profitability.** Over ≥40 live trades: no
unexplained position at any reconciliation, every error path observed at
least once and handled correctly, journal complete for every signal
including rejects, measured latency distribution replacing the estimate in
config, and realised slippage within the simulated model.

Expectancy is **not** an exit criterion here, and this is deliberate. Forty
trades — or four hundred — cannot distinguish an edge from noise on a
36-component model. The research settles it: a system with 5,203 trades at
a 74.5 % win rate still had negative expectancy. Statistical evidence comes
from Phase 3's walk-forward and shuffled control, which run on years of
history and do not wait for the calendar.

### Phase 7 — Size up
**Entry:** Phase 6 operational exit met **and** Phase 3 evidence holds.
**Gate:** this is a decision, not a milestone. Phase 6 proves the machine
works. Phase 3 proves the edge is real. Size up only when both are true —
a clean Phase 6 on a model that failed its shuffled control is a system
that will lose money reliably and correctly.

---

## Rule

No phase starts before the previous one's exit criterion is met. The
temptation at every stage is to skip validation and go straight to
execution. The research is clear about where that leads: a 74.5% win rate
system that lost money, and a trained model that performed worse than
random guessing.
