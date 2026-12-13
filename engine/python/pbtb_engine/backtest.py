"""Run a backtest through the Rust engine and shape the report."""

from __future__ import annotations

import json
from dataclasses import dataclass

import pandas as pd

import pbtb_engine_rs

from .data import HourlySource

HOUR_MS = 3_600_000


@dataclass
class BacktestResult:
    summary: dict
    equity: pd.Series
    fills: pd.DataFrame
    raw: dict


def _ms(t) -> int:
    return int(pd.Timestamp(t, tz="UTC").timestamp() * 1000) if not isinstance(t, (int, float)) else int(t)


def run_backtest(
    config: dict | str,
    source: HourlySource,
    start,
    end,
    balance: float,
    warmup_days: float = 45.0,
    **params,
) -> BacktestResult:
    """``config``: a dict or a path to a JSON file. ``params``: any other
    ``SimParams`` field (maker_fee, taker_fee, slippage, min_notional, stale_close_hours).
    Bars older than ``start - warmup_days`` are not sent."""
    if isinstance(config, str):
        with open(config, encoding="utf-8") as f:
            config = json.load(f)
    start_ms, end_ms = _ms(start), _ms(end)
    lo = start_ms - int(warmup_days * 24 * HOUR_MS)
    instruments = source.instruments()
    bars = {}
    for inst in instruments:
        a = source.bars(inst["symbol"])
        a = a[(a[:, 0] >= lo) & (a[:, 0] < end_ms)]
        if len(a):
            bars[inst["symbol"]] = a.tobytes()
    sim = {"start_ms": start_ms, "end_ms": end_ms, "starting_balance": float(balance), **params}
    raw = json.loads(pbtb_engine_rs.run_backtest(json.dumps(config), json.dumps(sim), json.dumps(instruments), bars))
    equity = pd.Series(
        [e for _, e in raw["equity"]], index=pd.to_datetime([t for t, _ in raw["equity"]], unit="ms", utc=True), name="equity"
    )
    fills = pd.DataFrame(raw["fills"])
    if len(fills):
        fills["time"] = pd.to_datetime(fills.ts, unit="ms", utc=True)
    summary = {k: v for k, v in raw.items() if k not in ("fills", "equity")}
    days = max((end_ms - start_ms) / (24 * HOUR_MS), 1e-9)
    if raw["multiple"] > 0:
        summary["annualized"] = raw["multiple"] ** (365.0 / days) - 1.0
    return BacktestResult(summary=summary, equity=equity, fills=fills, raw=raw)
