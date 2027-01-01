# Journal and learning

How KAIROS records what it does, and how it is allowed to change itself.

---

## 1. Why this is constrained

The instinct is to let the system tune its own weights on live results. The
research says what happens when you do.

`MooreSi/forex-gold` trained ridge and tree models on exactly this problem —
gold, intraday, structural features. Results:

```
shuffled-label control   +0.397R
ridge model              −0.33R
tree model               −0.33R
ML gate AUC               0.413        (0.50 = coin flip)
```

An AUC below 0.5 means the model was **systematically selecting losers**.
Random noise outperformed it. Every diagnostic they ran clustered at 0.50.

KAIROS has 36 weighted components. Tuning them against live outcomes is
fitting 36 parameters to a few hundred noisy samples, with money attached.
The arithmetic is not in our favour.

So learning here is split by risk. Some of it is pure measurement and safe
to automate. Some of it is a proposal a human approves. Some of it never
runs automatically at all.

**The first hundred trades teach nothing.** They are data collection. Any
system claiming to have learned from twenty trades has learned noise.

---

## 2. The journal

SQLite, local, one file. Every signal is recorded whether or not it was
taken — the rejected ones are half the dataset and the only way to know what
a different threshold would have done.

```sql
-- every message that looked like a signal
CREATE TABLE signals (
  id            INTEGER PRIMARY KEY,
  received_at   TEXT    NOT NULL,      -- ISO8601 UTC
  source_id     TEXT    NOT NULL,      -- channel/group identifier
  source_name   TEXT,
  raw_text      TEXT    NOT NULL,      -- verbatim, for re-parsing later
  message_id    TEXT,                  -- for dedup and edit tracking
  parsed        INTEGER NOT NULL,      -- 0 = parser failed
  parse_error   TEXT,
  side          TEXT,
  entry         TEXT,                  -- Decimal as string, never REAL
  stop          TEXT,
  targets       TEXT                   -- JSON array
);

-- market state at the moment of evaluation, so decisions can be replayed
CREATE TABLE snapshots (
  signal_id     INTEGER PRIMARY KEY REFERENCES signals(id),
  captured_at   TEXT NOT NULL,
  bid           TEXT, ask TEXT, spread TEXT,
  atr_m1        TEXT, atr_m5 TEXT, atr_h1 TEXT,
  session       TEXT,
  regime        TEXT,
  trend_h1      TEXT,
  equity        TEXT,
  open_positions INTEGER,
  daily_loss_r  TEXT,
  bars_ref      TEXT                   -- path to the parquet of bars used
);

-- the full score breakdown, one row per component
CREATE TABLE score_components (
  signal_id     INTEGER NOT NULL REFERENCES signals(id),
  detector      TEXT    NOT NULL,      -- 'fvg', 'pdh_sweep', ...
  fired         INTEGER NOT NULL,
  points        REAL    NOT NULL,
  max_points    REAL    NOT NULL,
  detail        TEXT,                  -- JSON: what it actually found
  PRIMARY KEY (signal_id, detector)
);

CREATE TABLE decisions (
  signal_id     INTEGER PRIMARY KEY REFERENCES signals(id),
  decided_at    TEXT NOT NULL,
  instance_id   TEXT NOT NULL,       -- hostname:pid — which machine decided
  total_score   REAL NOT NULL,
  threshold     REAL NOT NULL,
  threshold_reason TEXT,               -- 'killzone' | 'offpeak' | 'poor_regime'
  source_trust  REAL NOT NULL,
  action        TEXT NOT NULL,         -- 'take' | 'reject' | 'scale_in'
  reject_reason TEXT,                  -- typed enum, not free text
  mc_p_target   REAL, mc_p_stop REAL, mc_avg_r REAL,
  eval_ms       INTEGER                -- how long scoring took
);

CREATE TABLE orders (
  id            INTEGER PRIMARY KEY,
  signal_id     INTEGER NOT NULL REFERENCES signals(id),
  submitted_at  TEXT NOT NULL,
  side          TEXT NOT NULL,
  lots          TEXT NOT NULL,
  intended_entry TEXT NOT NULL,
  stop          TEXT NOT NULL,
  target        TEXT NOT NULL,
  risk_money    TEXT NOT NULL,
  risk_pct      TEXT NOT NULL,
  state         TEXT NOT NULL,         -- submitting|submitted|filled|rejected|failed
  broker_ticket TEXT,
  error         TEXT
);

-- measured, not assumed. feeds the latency model in the simulator.
CREATE TABLE fills (
  order_id      INTEGER PRIMARY KEY REFERENCES orders(id),
  filled_at     TEXT NOT NULL,
  fill_price    TEXT NOT NULL,
  slippage      TEXT NOT NULL,         -- fill − intended
  latency_ms    INTEGER NOT NULL,      -- submit → fill
  spread_at_fill TEXT
);

CREATE TABLE position_events (
  id            INTEGER PRIMARY KEY,
  order_id      INTEGER NOT NULL REFERENCES orders(id),
  at            TEXT NOT NULL,
  event         TEXT NOT NULL,         -- tp1|tp2|be_move|trail|time_stop|sl|manual
  price         TEXT,
  lots_closed   TEXT,
  new_stop      TEXT,
  pnl_r         TEXT
);

CREATE TABLE outcomes (
  order_id      INTEGER PRIMARY KEY REFERENCES orders(id),
  closed_at     TEXT NOT NULL,
  exit_reason   TEXT NOT NULL,         -- target|stop|time|manual|reversal
  gross_r       TEXT NOT NULL,
  net_r         TEXT NOT NULL,         -- after spread and commission
  mae_r         TEXT NOT NULL,         -- worst excursion against
  mfe_r         TEXT NOT NULL,         -- best excursion for
  duration_min  INTEGER NOT NULL
);

-- rolling per-channel performance, rebuilt from outcomes
CREATE TABLE source_stats (
  source_id     TEXT PRIMARY KEY,
  signals_seen  INTEGER NOT NULL,
  signals_taken INTEGER NOT NULL,
  wins          INTEGER NOT NULL,
  losses        INTEGER NOT NULL,
  sum_r         TEXT    NOT NULL,
  avg_win_r     TEXT, avg_loss_r TEXT,
  trust         REAL    NOT NULL,      -- the multiplier actually applied
  trust_updated TEXT,
  sample_ok     INTEGER NOT NULL       -- 0 until the minimum sample is met
);

-- every change the system made to itself, with justification
CREATE TABLE calibrations (
  id            INTEGER PRIMARY KEY,
  at            TEXT NOT NULL,
  tier          INTEGER NOT NULL,      -- 1 | 2 | 3
  parameter     TEXT NOT NULL,
  old_value     TEXT NOT NULL,
  new_value     TEXT NOT NULL,
  sample_size   INTEGER NOT NULL,
  evidence      TEXT NOT NULL,         -- JSON: the stats that justified it
  approved_by   TEXT,                  -- NULL for tier 1, a person for 2 and 3
  reverted_at   TEXT
);
```

Decimal values are stored as `TEXT`, never `REAL`. SQLite's `REAL` is a
double, and rounding money through a double is the defect `rust_decimal`
exists to avoid.

`bars_ref` points at a parquet snapshot of the bars used for that decision.
Without it a decision cannot be honestly replayed — the chart has moved on.

---

## 3. What gets journalled

Everything, including:

- signals the parser **failed** on — these show which formats are missing
- signals **rejected**, with the typed reason — these are how a threshold
  change is evaluated without risking anything
- the **full component breakdown**, not just the total — a score of 68 tells
  you nothing; knowing it was 68 because liquidity scored 24 of 25 and
  timing scored 0 tells you a lot
- **measured** slippage and latency per fill — these replace the estimated
  values in the simulator
- every **self-change**, with the evidence that justified it

A rejected signal whose levels later proved correct is as informative as a
taken one that won. Both are in the journal.

---

## 4. Learning, by tier

### Tier 1 — measurement, automatic

Pure observation. No model, no fitting. Safe because it is describing what
happened, not predicting what will.

| What | Source | Minimum sample | Update |
|---|---|---|---|
| Fill latency distribution | `fills.latency_ms` | 30 fills | rolling, daily |
| Slippage distribution | `fills.slippage` | 30 fills | rolling, daily |
| Spread by session | `snapshots.spread` | 200 observations | rolling, weekly |
| Detector fire rates | `score_components` | 100 signals | rolling, weekly |

These feed the simulator. The biggest single win here: replacing the
estimated 1500ms latency with the measured distribution. Every Monte Carlo
result before that substitution is optimistic by an unknown amount.

### Tier 2 — proposals, human-approved

The system computes a suggested change, writes it to `calibrations` with
`approved_by = NULL`, and sends it to Telegram. It does not apply.

**Per-source trust.** Beta-binomial on each channel's realised outcomes:

```
prior      Beta(2, 2)         weak, centred on 0.5
posterior  Beta(2 + wins, 2 + losses)
trust      clamp(0.5 + (mean − 0.5) × 1.5, 0.7, 1.3)

applied only when signals_taken >= 30
```

The clamp matters. A channel cannot be trusted to zero, nor to double. The
multiplier nudges; it does not decide.

**Threshold recalibration.** Monthly, re-run the threshold search against
all journalled signals — taken and rejected. Propose a change only when:

- ≥ 100 signals since the last calibration, and
- the proposed threshold shows better expectancy across a walk-forward, and
- it beats the shuffled-label control, and
- it is a plateau rather than a spike

Any one failing means no proposal.

### Tier 3 — offline only, never automatic

**Component weight tuning.** The 36 weights. This is where the research's
warning applies directly.

Rules:

1. Runs only as an explicit offline job. No scheduler, no trigger.
2. Requires ≥ 500 journalled outcomes.
3. The full Phase 3 suite must pass on the proposed weights: walk-forward,
   shuffled control, cost-stressed.
4. The shuffled control must lose by a margin, not marginally.
5. A human approves, and the change is written to `calibrations` with their
   name.
6. The previous weights stay recorded and revertible.

**Enabling a disabled detector.** Same bar. The five experimental detectors
(previous-week levels, inverse FVG, breaker blocks, nested FVG, DXY) each
need a walk-forward showing they add expectancy over the baseline — not that
they look reasonable.

---

## 5. What is deliberately not here

**No neural network. No gradient boosting. No reinforcement learning.**

Not from conservatism — from the measured result above. On this exact
problem, with this instrument and these features, a trained model scored
AUC 0.413 and a randomised control beat it.

If that is ever revisited, the bar is: beat the shuffled control, on
out-of-sample data, across a walk-forward, after costs. Until something
clears that, added model complexity is added overfitting.

**No online/incremental fitting.** Nothing updates per trade. Everything is
batched with a minimum sample, because per-trade updates chase noise.

**No auto-revert on a losing streak.** Tempting, and wrong — a drawdown is
expected behaviour, not evidence the parameters are broken. Losing streaks
are handled by the cascading risk tiers, which reduce size. They do not
change the model.

---

## 6. Reporting

**Daily**, to Telegram: signals seen, taken, rejected with reason counts,
open positions, daily R.

**Weekly**: per-source table, expectancy, payoff ratio, detector fire rates,
any tier-2 proposals awaiting approval.

**Monthly**: the full Phase 3 reporting format over live results —

```
trades | expectancy_R | WR | avg_win_R | avg_loss_R | payoff | PF | maxDD
+ shuffled-label control row
+ cost-stressed row
```

The monthly report is the one that answers whether the thing works. The
daily one is operational noise by comparison.

---

## 7. Export

The journal is SQLite and queryable directly. A `scripts/export.py` writes
CSV for a spreadsheet, or Google Sheets if a connector is configured.

The database is the record; exports are copies. Exports are gitignored —
they contain account balances and broker tickets.

---

## 8. Write path

Journal writes never block a trading decision. All writes go through a
single task fed by an `asyncio.Queue`, which makes ordering deterministic
and removes lock contention.

SQLite configuration, throughput figures and the backpressure rule are in
[`SPEC.md`](SPEC.md) §21.
