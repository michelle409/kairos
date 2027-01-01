# Phase 1 — Research and foundation

**Status: complete, 1 January 2027.**

This document is a cold handoff. Reading it should be enough to continue
without any conversation history.

---

## 1. What KAIROS is

A signal validator for XAU/USD.

Gold signals arrive from Telegram channels. KAIROS reads each one, checks it
against the live chart with 36 detectors, scores it 0–100, and either places
it on a MetaTrader account or discards it with a logged reason.

**It does not generate signals.** Without channels feeding it, it does
nothing. It is a filter.

```
Telegram → parse → score → decide → execute → manage → journal
```

Name: Greek *kairos*, the opportune moment.

---

## 2. Constraints

These were established by the operator and are not open questions.

| Constraint | Detail |
|---|---|
| Machines | Two MacBooks. **No VM** — must not slow them down |
| Instrument | XAU/USD only |
| Broker | M4Markets MT5, demo account ~$1,100 |
| Cost | $0/month. No paid APIs, no VPS, no LLM calls at runtime |
| Autonomy | Full auto execution above threshold; full position management |
| Signals | Multiple Telegram channels, groups and DMs simultaneously |
| Risk | Dynamic per trade, derived from stop distance — not fixed |
| Repository | **Public**, github.com/michelle409/kairos |
| Attribution | No AI co-author lines on commits |

Two consequences worth restating:

- **No VM** ruled out the `MetaTrader5` Python package, which is Windows
  only. Execution therefore goes through MT5 Web Terminal driven by
  Playwright.
- **Public repository** means secrets cannot live in the working tree at
  all. They live in `~/.kairos/`, outside it.

---

## 3. Tech stack

**Split:** Rust for anything computed, Python for anything with a library.

```
kairos-core/   Rust   detectors, Monte Carlo, scoring       (pure, no PyO3)
kairos-risk/   Rust   sizing, reservations, breakers
kairos-py/     Rust   PyO3 aggregator → _libkairos.so

python/kairos/ Python telegram, parser, execution, state, safety
```

| Rust | Version | Role |
|---|---|---|
| rust_decimal | 1.36 | money math — `f64` banned near prices |
| serde / serde_json | 1.0 | serialisation |
| chrono / chrono-tz | 0.4 | sessions, broker day boundary |
| rand / rand_chacha | 0.8 / 0.3 | Monte Carlo — ChaCha reproduces across platforms |
| rayon | 1.10 | parallel replays |
| thiserror | 2.0 | typed errors |
| pyo3 | **0.30** | bindings — 0.22 fails on Python 3.14 |

| Python | Version | Role |
|---|---|---|
| telethon | 1.36 | reads all channels as the user's account |
| python-telegram-bot | 21.6 | notifications out |
| playwright | 1.47 | MT5 Web Terminal |
| redis[hiredis] | 5.1 | hot state: queue, reservations, dedup |
| pydantic | 2.9 | config validation at startup |
| keyring | 25.4 | MT5 password → macOS keychain |
| pandas / numpy | 2.2 / 2.1 | orchestration-layer data |
| aiohttp | 3.10 | async HTTP |

| Infrastructure | Role |
|---|---|
| Redis | sub-ms state, signal queue, in-flight reservations |
| SQLite | journal, backtests, per-source statistics |
| MT5 Web Terminal | execution — no VM, no Wine |
| macOS keychain | broker password |

Dev: maturin 1.7, pytest 8.3, ruff 0.7, mypy 1.12, cargo fmt/clippy/test,
gitleaks.

---

## 4. What the research found

28 repositories analysed plus published backtest studies. Full detail in
[`RESEARCH.md`](RESEARCH.md). Three findings drove the design.

### 4.1 Win rate is not edge

`MooreSi/forex-gold` published honest results:

```
5,203 trades · 74.5% win rate · −0.0845R expectancy
avg win 0.338R · avg loss −1.32R · PF 0.749
```

Three quarters won, and it lost money. An earlier citation of "PDH/PDL
sweep, 70% win rate" was therefore withdrawn as evidence — neither that
source nor the write-ups quoting it reported payoff ratios.

**Consequence:** a payoff gate sits in the hard-reject list, before scoring.

### 4.2 Random beat the trained models

Same project: shuffled labels returned **+0.397R**; ridge and tree models
returned **−0.33R**. The ML gate scored **AUC 0.413**.

A 36-component weighted scorer is 36 parameters available to overfit.

**Consequence:** every evaluation run also runs with randomised outcomes. If
the real scorer does not beat the shuffle, there is no edge. This is a gate
on Phase 3, not a nicety.

### 4.3 The most popular SMC library reads the future

`joshyattridge/smart-money-concepts`:

```python
high.shift(-(L//2)).rolling(L).max()    # looks L/2 bars ahead
```

Fine offline, repaints live. Anything built on it backtests beautifully and
degrades in production.

**Consequence:** swings confirm only after `lookback` bars close, and
`SPEC.md` §1 specifies the test that proves it.

### 4.4 Other measured results

| Finding | Number |
|---|---|
| Order block **with** FVG | +36.8R over 108 trades, PF 1.62 |
| Order block **without** FVG | −7.1R over 72 trades, PF 0.86 |
| FVG standalone on gold | PF 1.18 — weakest of the instruments tested |
| Optimal R:R on gold | 1.5 — 2R+ degrades win rate |
| NY morning range | ~$23/hour vs London ~$14/hour |
| Days taking PDH or PDL by 17:00 | 85% |
| Asian range swept before London | 47% of days |
| 20 trending strategies, 39,947 trades | best +0.0068R — indistinguishable from zero |
| RSI mean reversion | 33.0% WR, PF 0.98 |
| EMA 9/21 crossover | 32.4% WR, PF 0.96 |
| Raw sweep fade, no MSS | won 8.2% of 733 trades |
| Cost sensitivity | +0.25pt moved expectancy −0.154R → −0.204R |

### 4.5 Architecture taken from nautilus_trader

- **Reservation pattern** — between submit and broker ack, margin is not in
  the reported balance. Two signals seconds apart would both read full
  equity. Reservations fix this.
- **Never blind-retry a write** — a timed-out submit may have filled.
  Reconcile first.
- **Reconciliation loop** — re-read broker state every 30s; the broker is
  truth, local state is a cache.
- **Decimal everywhere**, `Clock` trait for determinism, `MarketAccess`
  trait so backtest and live run the same code.

### 4.6 Latency is part of the model

Browser click-to-fill ≈ 1.5s ⇒ $1–3 slippage on gold. Against an $11 stop
that is **10–25% of the risk** consumed before entry. A simulation of price
paths alone is systematically optimistic.

### 4.7 No prior art

Grepping all 28 repositories for pyramiding, scale-in, conflict or opposing
returns nothing. **Multi-channel arbitration and scaling into a winner have
no existing implementation.** Built from first principles; needs the
heaviest testing.

---

### 4.8 Broker transport — researched, decision recorded

Investigated whether the ~1.5 s Playwright execution path could be replaced.

| Route | Finding |
|---|---|
| `MetaTrader5` Python package | Windows only. Needs a VM — refused. |
| MT5 Web + Playwright | Works on macOS. ~1.5 s cold, ~300–400 ms warm. |
| cTrader FIX + Open API | Free to every cTrader account holder. Sockets, no browser. **M4Markets offers cTrader; CMS Prime does not.** |
| CMS Prime FIX API | Advertised, pitched at brokers and hedge funds. Minimum deposit not published. Unresolved. |
| MetaApi / Zeta / similar | $10–100 per month per account. Out — the project has a $0 running-cost constraint. |

**Account reality as of Phase 1:**

| Account | Broker | Platform | Balance |
|---|---|---|---|
| 4033462 | CMSPrime-Server | MT5 | $1,153.54 **live** |
| 3624204 | M4Markets-MT5 | MT5 | $1,135.67 demo |

The live money is at CMS Prime, which has no cTrader. So cTrader is not
available for the account that matters without moving brokers.

**Decision: stay on MT5 Web + Playwright.** It runs on both existing
accounts with no new KYC and no waiting. The cost is ~1.5 s per order,
reduced to ~300–400 ms by the warm-browser state machine (`SPEC.md` §23.3)
and contained by the staleness gate (§22.6).

**The door is kept open deliberately.** Execution sits behind the
`Executor` Protocol (§23.1), so if CMS Prime's FIX turns out to be
available at a retail minimum, it is one new file and no other change.
A support enquiry about the FIX minimum deposit is outstanding.

---

## 5. Design decisions made

| Decision | Reason |
|---|---|
| Rust core, Python shell | 36 detectors × concurrent signals needs real parallelism; the I/O libraries only exist in Python |
| Higher-timeframe bias is a **gate**, not a weighted component | A weighted component can be outvoted. A gate cannot |
| Threshold **rises** in weak context (65 → 75 → 80) | Subtracting timing points lets a signal make them up elsewhere |
| Order blocks require **both** definitions to agree | Enforces +36.8R vs −7.1R in code, not in a comment |
| Reject rather than round up when below minimum lot | Rounding up silently breaches the risk limit |
| Daily loss counted in **R**, not dollars | Normalises across position sizes |
| Cascading loss tiers, not a binary breaker | −2% alert → −6% force close |
| State rebuilt from **broker history** on startup | A crash otherwise resets the daily counter |
| Secrets outside the working tree | A public repo plus `git add -f` is one mistake from a leak |
| Five detectors ship **disabled** | Unverified. Enabling requires a walk-forward, not an opinion |

---

## 6. What was built

```
kairos/
├── README.md              architecture, design rules, setup
├── RESEARCH.md            findings + 36-detector registry with evidence grades
├── SPEC.md                implementation spec — algorithms, types, tests
├── PHASES.md              roadmap and exit criteria
├── PHASE1.md              this file
├── LEARNING.md            journal schema and adaptation tiers
├── SECURITY.md            credential locations, rotation table
├── LICENSE                MIT + financial software notice
├── Cargo.toml             3-crate workspace
├── pyproject.toml         maturin config
├── requirements.txt       10 runtime deps
├── config/
│   ├── default.toml       public defaults — weights, thresholds, risk
│   ├── env.example        credential template
│   ├── local.example.toml private override template
│   └── README.md          two-layer config, Python version ceiling
├── crates/                3 Rust crates, compiling, 5 tests
├── python/kairos/         5 empty modules
├── tests/python/          14 config-integrity tests
├── .githooks/pre-commit   secret scanner, tested against 4 secret types
└── .github/workflows/ci.yml   rust · python · secrets, all green
```

**Code written: 68 lines.** A `Side` enum with `flip()` and
`is_favourable()`, plus tests. Everything else is specification.

### CI

Three jobs, all green. Two bugs were found and fixed getting there:

1. `{ components: clippy, rustfmt }` in YAML flow style parses as
   `components: clippy` plus a stray null key. The action rejects it.
2. pyo3 0.22 caps at Python 3.13; the runner ships 3.14. Upgraded to 0.30
   and pinned Python 3.11 in the rust job.

A third was pre-empted: `extension-module` was always-on in the workspace
dependency, which breaks `cargo test --all-targets` once a test touches the
bindings crate. It is now a feature maturin enables.

### Secret hygiene

Credentials live in `~/.kairos/`, **outside the repository**. Three layers:

1. `.gitignore` — filenames, databases, logs, state
2. `.githooks/pre-commit` — scans staged content. Tested against a planted
   Telegram bot token, API hash, AWS key and hardcoded password; all four
   blocked. `git add -f .env` also blocked
3. gitleaks in CI

One bug found: the Telethon session pattern used `{300,}`, and BSD grep caps
repetition at 255. It failed silently while still printing "clean". Changed
to `{200,}`.

---

## 7. Scoring model as specified

**Hard rejects, before any scoring:**

```
trend neutral, or disagreeing with the signal
no stop
|entry − stop| outside [$3, $20]
reward:risk < 1.2
spread > 0.30 × ATR(M1)
ATR(M1) < 1.20
lot size below broker minimum
payoff gate fails
loss tier at halt
inside a cooldown
duplicate of an open position
```

**Components, 100 points:**

| Group | Points |
|---|---|
| Structure — trend, BOS/CHoCH, MSS | 30 |
| Liquidity — sweep, wick quality, level class | 25 |
| Imbalance — FVG, entry in zone, displacement | 20 |
| Risk context — R:R, ATR, spread, headroom | 15 |
| Timing — session | 10 |

**Thresholds** (placeholders until the Phase 3 search): 65 in a killzone,
75 off-peak, 80 in a poor regime.

---

## 8. Open questions for later phases

| Question | Phase |
|---|---|
| What is the real threshold? | 3 — threshold search |
| Do the component weights survive a shuffled control? | 3 |
| Measured fill latency distribution? | 4 — replaces the 400 ms warm estimate |
| Is CMS Prime FIX available at a retail minimum? | enquiry outstanding; answer swaps one file |
| Does multi-channel arbitration work? No prior art | 4 |
| Does scaling into a winner help or hurt? | 4 |
| Which of the 5 disabled detectors earn their place? | 5 |
| Per-source trust — what prior, what minimum sample? | 5 |

---

## 9. Where things are

| Thing | Location |
|---|---|
| Repository | github.com/michelle409/kairos (public) |
| Local clone | `~/Projects/kairos` |
| Credentials | `~/.kairos/.env`, `~/.kairos/local.toml` |
| MT5 password | macOS keychain |
| Browser profile | `~/.kairos/browser/{account_id}/` |
| Kill switch | `touch ~/.kairos/HALT` |
| Plain-English explainer | Claude doc, shared separately |

---

## 10. Honest position

Nothing is trading. Nothing is built beyond scaffolding.

The research found more failures than successes. The most rigorous project
in the sample published negative results across 5,203 trades and a
randomised control that beat its own models.

Phase 3 exists to answer one question: does this scorer beat random? If it
does not, the correct outcome is to stop, and that outcome is genuinely on
the table.

Most retail traders lose money — 70–80% at every broker required to publish
the figure. An automated system removes hesitation, which helps, and removes
the pause before a bad trade, which does not.
