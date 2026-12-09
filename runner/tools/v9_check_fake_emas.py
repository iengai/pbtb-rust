"""Recompute every EMA of line-9 fake-exchange recordings from the replay candles (D30).

An executable statement of the v9 EMA semantics the runner ports, kept
independent of the candle manager: it rebuilds the fake exchange's candle
timeline from the scenario's `.npy` files and folds each value itself, then
compares with the recorded `OrchestratorInput` exactly (`==` on f64).

- Candles: `fake.py` replay timeline (union of all symbols' timestamps; a
  missing minute is a flat zero-volume candle at the previous close), stored
  as the candle manager's `CANDLE_DTYPE` (OHLCV float32).
- Window: the last `ceil(2 * span)` completed candles ending at the last
  completed bucket before `timestamp_ms`; 1h candles are aggregated from 1m
  and start where the harness' 1h store started before the engine call
  (`h1_fetches.json`, written by `fake_live_v9.py`).
- Fold: strategy log range (1m and 1h) is the bias-corrected numerator /
  denominator fold; close, quote volume and the forager log range are
  `passivbot_rust.ema_last` (outside forager mode `forager_m1.log_range`
  copies `emas.m1.log_range`); RMS directionality is
  `calc_signed_rms_directionality` over `rms_directionality_warmup_returns + 1`
  closes.

Run with passivbot v9's venv (`passivbot_rust` importable):

    python tools/v9_check_fake_emas.py --scenario <rec>/../scenario.json \
        --config tests/fixtures/configs/fake_v9/tm.json \
        --recordings tests/fixtures/recordings/fake_v9/tm
"""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path

import numpy as np
import passivbot_rust as pbr

ONE_MIN = 60_000
ONE_HOUR = 3_600_000


def replay_candles(scenario: dict) -> dict[str, np.ndarray]:
    raw = {
        symbol: np.concatenate([np.load(f) for f in spec["files"]])
        for symbol, spec in scenario["replay"]["symbols"].items()
    }
    union = np.unique(np.concatenate([a[:, 0] for a in raw.values()]))
    out = {}
    for symbol, a in raw.items():
        idx = np.minimum(np.searchsorted(a[:, 0], union), len(a) - 1)
        hit = a[idx, 0] == union
        last = np.maximum.accumulate(np.where(hit, np.arange(len(union)), -1))
        rows = np.zeros((len(union), 6))
        rows[:, 0] = union
        rows[:, 1:5] = a[idx[last], 4:5]
        rows[hit, 1:] = a[idx[hit], 1:]
        rows[:, 1:] = rows[:, 1:].astype(np.float32).astype(np.float64)
        out[symbol] = rows
    return out


def aggregate_1h(rows: np.ndarray) -> np.ndarray:
    buckets = (rows[:, 0] // ONE_HOUR) * ONE_HOUR
    keys, starts = np.unique(buckets, return_index=True)
    ends = np.r_[starts[1:], len(rows)]
    return np.array([
        [k, rows[s, 1], rows[s:e, 2].max(), rows[s:e, 3].min(), rows[e - 1, 4], rows[s:e, 5].sum()]
        for k, s, e in zip(keys, starts, ends)
    ])


def series(metric: str, rows: np.ndarray) -> np.ndarray:
    if metric == "close":
        return rows[:, 4]
    if metric == "volume":
        return rows[:, 5] * (rows[:, 2] + rows[:, 3] + rows[:, 4]) / 3.0
    return np.log(np.maximum(rows[:, 2], 1e-12) / np.maximum(rows[:, 3], 1e-12))


def ema(values: np.ndarray, span: float, bias_corrected: bool) -> float:
    window = np.ascontiguousarray(values[-max(1, math.ceil(2.0 * span)):], dtype=np.float64)
    if not bias_corrected:
        return float(pbr.ema_last(window, span))
    alpha = min(1.0, 2.0 / (span + 1.0))
    numerator = denominator = 0.0
    for sample in window:
        numerator = alpha * float(sample) + (1.0 - alpha) * numerator
        denominator = alpha + (1.0 - alpha) * denominator
    return numerator / denominator


def strategy_log_range_spans(config: dict) -> set[float]:
    spans: set[float] = set()

    def walk(node):
        if isinstance(node, dict):
            for key, value in node.items():
                if key == "log_range_ema_span_minutes" and isinstance(value, (int, float)):
                    spans.add(float(value))
                walk(value)

    for side in ("long", "short"):
        walk(config["bot"].get(side, {}).get("strategy", {}))
    walk(config["bot"]["global"].get("strategy", {}))
    return spans


def side_value(config: dict, side: str, *path: str):
    """`bot_value`: the side's leaf, else `bot.global`'s (ignores coin overrides)."""
    for scope in (side, "global"):
        node = config["bot"].get(scope, {})
        for key in path:
            node = node.get(key) if isinstance(node, dict) else None
        if node is not None:
            return node
    return None


def forager_mode(config: dict) -> bool:
    """`Passivbot.is_forager_mode()` without forced modes and ignored coins."""
    for side in ("long", "short"):
        twel = side_value(config, side, "risk", "total_wallet_exposure_limit_ratio") or 0.0
        n_positions = side_value(config, side, "risk", "max_positions") or 0
        approved = side_value(config, side, "universe", "approved_coins") or []
        if twel > 0.0 and 0 < n_positions < len(approved):
            return True
    return False


def h1_start(fetches: dict, symbol: str, recorded_wall_ms: int) -> int:
    starts = [since for wall_ms, since in fetches.get(symbol, []) if wall_ms < recorded_wall_ms]
    return min(starts) if starts else 0


def check(path: Path, candles, strategy_spans, fetches, forager: bool) -> tuple[int, list[str]]:
    record = json.loads(path.read_text(encoding="utf-8"))
    now = int(record["timestamp_ms"])
    end_m1 = (now // ONE_MIN) * ONE_MIN - ONE_MIN
    end_h1 = (now // ONE_HOUR) * ONE_HOUR - ONE_HOUR
    total, bad = 0, []
    for sym in record["symbols"]:
        rows = candles[sym["symbol"]]
        m1 = rows[rows[:, 0] <= end_m1]
        h1_rows = rows[(rows[:, 0] < end_h1 + ONE_HOUR) & (rows[:, 0] >= h1_start(fetches, sym["symbol"], int(path.name.split("_", 1)[0])))]
        h1 = aggregate_1h(h1_rows) if len(h1_rows) else np.zeros((0, 6))
        forager_spans = {span for span, _ in sym["forager_m1"]["log_range"]}
        expected = []
        for scope, emas in (("m1", sym["emas"]["m1"]), ("forager_m1", sym["forager_m1"])):
            for metric, pairs in emas.items():
                for span, value in pairs:
                    if metric == "signed_rms_directionality":
                        count = pbr.rms_directionality_warmup_returns(span) + 1
                        got = pbr.calc_signed_rms_directionality(m1[-count:, 4].tolist(), span)
                    else:
                        # Outside forager mode `forager_m1.log_range` copies the
                        # `emas.m1` values over the forager spans.
                        bias = (
                            metric == "log_range"
                            and (scope == "m1" or not forager)
                            and (span in strategy_spans or span not in forager_spans)
                        )
                        got = ema(series(metric, m1), span, bias)
                    expected.append((scope, metric, span, value, got))
        for metric, pairs in sym["emas"]["h1"].items():
            for span, value in pairs:
                expected.append(("h1", metric, span, value, ema(series(metric, h1), span, True)))
        for scope, metric, span, value, got in expected:
            total += 1
            if got != value:
                bad.append(f"{path.name} {sym['symbol']} {scope}.{metric}[{span}] recorded={value!r} rebuilt={got!r}")
    return total, bad


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--scenario", required=True, type=Path)
    ap.add_argument("--config", required=True, type=Path)
    ap.add_argument("--recordings", required=True, type=Path)
    args = ap.parse_args()
    candles = replay_candles(json.loads(args.scenario.read_text(encoding="utf-8")))
    config = json.loads(args.config.read_text(encoding="utf-8"))
    strategy_spans = strategy_log_range_spans(config)
    forager = forager_mode(config)
    fetches_path = args.recordings / "h1_fetches.json"
    fetches = json.loads(fetches_path.read_text(encoding="utf-8")) if fetches_path.exists() else {}
    files = sorted(args.recordings.glob("*.in.json"))
    total = 0
    mismatches: list[str] = []
    for path in files:
        n, bad = check(path, candles, strategy_spans, fetches, forager)
        total += n
        mismatches += bad
    for line in mismatches[:40]:
        print(line)
    print(f"files={len(files)} values={total} mismatches={len(mismatches)}")
    return 1 if mismatches else 0


if __name__ == "__main__":
    raise SystemExit(main())
