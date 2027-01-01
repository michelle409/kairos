"""Config integrity.

These guard the invariants the scoring engine assumes. They run in CI, so a
config change that breaks one of them fails the build rather than producing
a quietly wrong score at trade time.
"""

import tomllib
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
DEFAULT_CONFIG = REPO / "config" / "default.toml"


@pytest.fixture(scope="module")
def cfg() -> dict:
    with DEFAULT_CONFIG.open("rb") as fh:
        return tomllib.load(fh)


def test_default_config_exists() -> None:
    assert DEFAULT_CONFIG.is_file(), f"missing {DEFAULT_CONFIG}"


def test_scoring_weights_sum_to_100(cfg: dict) -> None:
    weights = cfg["scoring"]["weights"]
    total = sum(weights.values())
    assert total == 100, f"weights sum to {total}, not 100: {weights}"


def test_thresholds_are_ordered(cfg: dict) -> None:
    """A weaker context must demand a higher score, never a lower one."""
    t = cfg["scoring"]["thresholds"]
    assert t["killzone"] <= t["offpeak"] <= t["poor_regime"], t


def test_thresholds_within_range(cfg: dict) -> None:
    for name, value in cfg["scoring"]["thresholds"].items():
        assert 0 < value <= 100, f"{name} = {value} is not a valid score"


def test_risk_bounds_are_coherent(cfg: dict) -> None:
    r = cfg["risk"]
    assert r["min_pct"] <= r["base_pct"] <= r["max_pct"]
    assert 0 < r["max_pct"] < 0.10, "max risk per trade above 10% is not survivable"
    assert 0 < r["safety_factor"] <= 1.0


def test_loss_tiers_are_ascending(cfg: dict) -> None:
    """Tiers must escalate: alert before halt, halt before force-close."""
    tiers = cfg["risk"]["tiers"]
    order = ["alert", "half_size", "quarter_size", "halt", "force_close"]
    values = [tiers[k] for k in order]
    assert values == sorted(values), f"tiers out of order: {dict(zip(order, values, strict=True))}"


def test_stop_clamps_are_sane(cfg: dict) -> None:
    s = cfg["stops"]
    assert 0 < s["min_usd"] < s["max_usd"]
    assert s["min_rr"] >= 1.0, "accepting reward below risk has negative expectancy"


def test_target_rr_meets_minimum(cfg: dict) -> None:
    s = cfg["stops"]
    assert s["target_rr"] >= s["min_rr"]


def test_partial_exits_do_not_exceed_position(cfg: dict) -> None:
    p = cfg["partial_exits"]
    closed = p["tp1"][1] + p["tp2"][1]
    assert closed < 1.0, f"partial exits close {closed:.0%} — nothing left to run"


def test_partial_exit_levels_ascend(cfg: dict) -> None:
    p = cfg["partial_exits"]
    assert p["tp1"][0] < p["tp2"][0], "TP1 must be nearer than TP2"


def test_sessions_are_valid_utc_hours(cfg: dict) -> None:
    for name, window in cfg["sessions"].items():
        if not isinstance(window, list):
            continue
        start, end = window
        assert 0 <= start < 24, f"{name} start hour out of range: {window}"
        assert 0 < end <= 24, f"{name} end hour out of range: {window}"
        assert start < end, f"{name} does not wrap midnight correctly: {window}"


def test_execution_defaults_to_safe(cfg: dict) -> None:
    """Shipping with live trading enabled would be a serious defect."""
    assert cfg["execution"]["dry_run"] is True, "default config must not execute"
    assert cfg["environment"]["mode"] == "demo", "default config must not point at a live account"


def test_environment_modes_are_both_real(cfg: dict) -> None:
    """A flag framing live as the exception produces a live path nobody tested (SPEC 23.6)."""
    assert cfg["environment"]["mode"] in ("demo", "live")
    assert "demo_only" not in cfg["execution"], "demo_only was removed; use environment.mode"


def test_executor_is_pluggable(cfg: dict) -> None:
    """Execution sits behind a Protocol so the broker can change without a rewrite (SPEC 23.1)."""
    ex = cfg["executor"]
    assert ex["kind"] in ("playwright", "fix", "sim")
    assert ex["warm_deadline_ms"] > 0, "a cold executor must reject, not place late"
    assert ex["heartbeat_seconds"] > 0


def test_halt_file_is_outside_the_repo(cfg: dict) -> None:
    """The kill switch must work when the process is wedged (SPEC 23.7)."""
    halt = cfg["execution"]["halt_file"]
    assert halt.startswith("~/"), "halt file must live outside the working tree"


def test_staleness_gate_is_armed(cfg: dict) -> None:
    """The only real defence against slow execution (SPEC 22.6)."""
    st = cfg["staleness"]
    assert st["entry_drift_usd"] > 0, "a zero drift gate lets every stale signal through"
    assert st["entry_drift_atr_ratio"] > 0
    assert st["max_state_age_seconds"] > 0


def test_timeframe_retention_exceeds_minimum(cfg: dict) -> None:
    """Retention below a detector's minimum means it silently reads a short window (SPEC 22.8)."""
    tfs = cfg["timeframes"]
    assert set(tfs) == {"m1", "m5", "m15", "h1", "h4", "d1"}
    for name, tf in tfs.items():
        msg = f"{name}: retain {tf['retain']} too close to min {tf['min']}"
        assert tf["retain"] >= tf["min"] * 2, msg
    total = sum(tf["retain"] for tf in tfs.values())
    assert total < 20000, f"{total} candles will not sit comfortably in process memory"


def test_signals_are_never_retried(cfg: dict) -> None:
    """A retried signal re-enters a trade that stopped being valid while it waited (SPEC 24.4)."""
    q = cfg["queues"]
    assert q["signals_attempts"] == 1, "signals must dead-letter, not retry"
    assert q["journal_attempts"] > 1, "journal rows are idempotent and must be retried"
    assert q["outcomes_attempts"] > 1, "a lost fill is a position with unknown basis"


def test_gap_handling_is_bounded(cfg: dict) -> None:
    """Splicing a non-contiguous bar corrupts every lookback window spanning it (SPEC 24.2)."""
    r = cfg["recovery"]
    assert r["max_backfill_bars"] > 0
    assert r["feed_watchdog_seconds"] <= 30, "a stale feed must be caught well inside max_state_age"
    assert r["shutdown_deadline_seconds"] > 0


def test_empty_bars_are_synthesized(cfg: dict) -> None:
    """Without this the contiguity check fires on every quiet minute (SPEC 25.3)."""
    ing = cfg["ingestion"]
    assert ing["synthesize_empty_bars"] is True
    assert ing["close_on_clock"] is True, "a quiet market must not stall the cascade"
    assert ing["tick_source"] in ("websocket", "dom_poll", "external")


def test_calendar_is_configured(cfg: dict) -> None:
    """A weekend is a 47h gap; untreated, every timeframe rebuilds each Monday (SPEC 25.4)."""
    cal = cfg["calendar"]
    assert cal["path"].startswith("~/"), "calendar lives outside the repo"
    assert cal["week_open_utc"]
    assert cal["week_close_utc"]


def test_ladder_sizes_off_the_worst_price(cfg: dict) -> None:
    """Sizing off the best price means a fill at the worst exceeds the risk budget (SPEC 26.2)."""
    lad = cfg["ladder"]
    assert lad["size_reference"] == "worst"
    assert lad["min_leg_spacing_usd"] > 0
    assert 1 < lad["max_legs"] <= 20
    assert lad["ttl_minutes"] > 0, "unfilled legs must expire or they outlive the setup"
    assert lad["remainder_bias"] in ("best", "near")


def test_simulation_is_seeded(cfg: dict) -> None:
    """An unseeded simulation cannot be reproduced, so a bad trade cannot be debugged."""
    sim = cfg["simulation"]
    assert isinstance(sim["seed"], int)
    assert sim["replays"] >= 100
    assert 0 < sim["fast_replays"] <= sim["replays"], "in-path pass must be cheaper than post-hoc"


def test_latency_is_modelled(cfg: dict) -> None:
    """Fill latency costs 10-25% of an $11 stop. A zero here makes every score optimistic."""
    sim = cfg["simulation"]
    assert sim["latency_mean_ms"] > 0, "latency must be modelled, not assumed away"
