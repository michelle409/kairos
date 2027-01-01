# KAIROS

**A signal validator for XAU/USD.**

Most gold signal channels publish entries with no evidence behind them.
KAIROS receives those signals, runs each one through 36 detection methods,
scores it 0–100, and decides whether it is worth taking.

It does not generate signals. It judges them.

```
signal in  ──►  validate  ──►  score  ──►  execute or discard
```

---

## Status

**Pre-alpha. Not trading.** Research complete, implementation starting.

| Phase | State |
|---|---|
| Strategy research | done — [`RESEARCH.md`](RESEARCH.md) |
| Implementation spec | done — [`SPEC.md`](SPEC.md) |
| Rust core | in progress |
| Python orchestration | not started |
| Backtest suite | not started |
| Paper trading | not started |
| Live | gated behind two explicit flags |

---

## Why

Three findings from analysing 28 trading repositories shaped this project.

**Win rate is not edge.** One repository in the sample recorded 5,203 trades
at a 74.5% win rate — and lost money. Average win 0.338R against an average
loss of 1.32R. Profit factor 0.749. A signal channel advertising "80% win
rate" is telling you nothing.

**Most published strategies do not survive costs.** A study of 20 trending
XAU/USD setups across 39,947 trades found the best performer returned
+0.0068R per trade — indistinguishable from zero after spread.

**Backtests lie by default.** In the same sample, a shuffled-label control
outperformed every trained model. The most-starred Smart Money Concepts
library computes swing points with `shift(-25)`, which reads 25 bars into the
future. It backtests beautifully and repaints live.

KAIROS is built around those three problems.

---

## How it works

```
Telegram channels, groups, DMs
        │
        ▼
  parse ──► dedup ──► Redis queue
        │
        ▼
┌─────────────────────────────────────────────┐
│  Rust validator                             │
│                                             │
│  HARD GATE  1H structure must agree         │
│             neutral or opposed → discard    │
│                                             │
│  market structure     30                    │
│  liquidity sweep      25                    │
│  FVG + displacement   20                    │
│  risk and context     15                    │
│  session timing       10                    │
│                                             │
│  Monte Carlo path simulation                │
│  payoff-ratio gate                          │
└─────────────────────────────────────────────┘
        │
        ▼  score vs context-adaptive threshold
        ▼
  risk engine  ──►  MT5  ──►  position manager
                                    │
                    reconcile every 30s against broker
```

The threshold moves with context. In a killzone with a clean regime the bar
is lower; in thin liquidity it rises. A weak-context signal has to be better,
not merely penalised.

---

## Design rules

Each of these exists because something in the research sample got it wrong.

1. **Report payoff ratio, always.** Win rate alone is not a result.
2. **Every backtest runs a shuffled-label control.** If the scorer cannot
   beat randomised outcomes, there is no edge to deploy.
3. **No lookahead.** Swings confirm only after `lookback` bars have closed.
4. **`Decimal`, never `f64`.** Float drift has no place in position sizing.
5. **Never blind-retry a write.** A timed-out order may have filled.
   Reconcile, then decide.
6. **The broker is truth.** Local state is a cache that can be wrong.
7. **Reject rather than round up.** If the minimum lot exceeds the risk
   budget, skip the trade.
8. **Model the latency.** Browser fill delay costs 10–25% of an $11 stop.
   A simulation that ignores it is optimistic.

---

## Layout

```
crates/
  kairos-core/   detectors, Monte Carlo, market model  (pure Rust)
  kairos-risk/   sizing, reservations, circuit breakers
  kairos-py/     PyO3 bindings → _libkairos.so

python/kairos/
  telegram/      listener, notifier
  parser/        signal extraction
  execution/     MT5 driver, position manager
  state/         Redis, SQLite journal
  safety/        breakers, kill switch, reconciliation

config/          default.toml (public) + examples
tests/           cargo + pytest + recorded fixtures
```

Configuration is two-layer: `config/default.toml` ships with the repo,
`~/.kairos/local.toml` holds anything account-specific and never enters the
working tree. See [`config/README.md`](config/README.md).

---

## Setup

Requires Python 3.11+, Rust 1.75+, Redis. macOS and Linux.

```bash
git clone https://github.com/YOURNAME/kairos.git && cd kairos
git config core.hooksPath .githooks     # secret scanner — do this first
./scripts/setup.sh
```

Then fill in `~/.kairos/.env`. The MT5 password is never written to a file;
it goes to the system keychain on first run.

```bash
python -m kairos --dry-run
```

---

## Safety

`DRY_RUN` and `DEMO_ONLY` are both on by default. Live trading requires
changing both and confirming over Telegram.

- `/stop` halts everything immediately
- loss tiers: −2% alert, −3% half size, −4% quarter size, −5% halt,
  −6% force close
- 15-minute cooldown after any stop-out
- daily counters rebuild from broker deal history at startup, so a crash
  cannot reset them

---

## Licence

[MIT](LICENSE).

The code is open. The tuned weights and thresholds are not in it — those are
specific to each operator's signal sources and live in local config.

---

## Disclaimer

This is not financial advice and carries no promise of profitability.
Leveraged gold trading can lose more than it makes, and most retail traders
lose money. Run it on a demo account until you have your own evidence, and
read [`RESEARCH.md`](RESEARCH.md) before trusting any number in it.
