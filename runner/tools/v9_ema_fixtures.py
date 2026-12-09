"""Write the EMA continuation fixtures from passivbot v9's own candle manager (D30).

The fake harness refolds every EMA each cycle, so the live path, where
`CandlestickManager._ema_from_completed_window` continues a cached value
with the new candles, is never recorded. This drives that method directly
(on a stub carrying only the state it touches) through a call sequence per
metric and writes what it returned:

- consecutive minutes (continuation by one candle);
- a skipped minute (continuation by several);
- the same end again (no new candle);
- a revised candle inside the folded prefix (fresh fold);
- an internal gap in the window (trimmed to the rows after it; the prefix
  after the gap is unchanged, so the value continues);
- continuation after each of those.

Candles are a seeded random walk stored as float32, like `CANDLE_DTYPE`.
Run from passivbot v9's `src/` with its venv:

    cd /home/user/passivbot/src && /home/user/venv9/bin/python \
        <runner>/tools/v9_ema_fixtures.py > <runner>/tests/fixtures/emas/v9_continuation.json
"""

from __future__ import annotations

import json
import math
import sys
import types

import numpy as np

import candlestick_manager as cmod

CM = cmod.CandlestickManager
MINUTE = 60_000
T0 = 1_760_000_040_000
N = 400

# (cache metric key, span): `close` and `qv` and `forager_log_range` are the
# `ema_last` folds, `log_range` the bias-corrected one.
METRICS = [("close", 30.5), ("qv", 20.0), ("log_range", 40.25), ("forager_log_range", 40.25)]


def candle_table() -> list[list[float]]:
    rng = np.random.RandomState(9)
    price = 100.0
    rows = []
    for i in range(N):
        o = price
        c = o * math.exp(rng.normal(0.0, 0.002))
        h = max(o, c) * (1.0 + abs(rng.normal(0.0, 0.001)))
        l = min(o, c) * (1.0 - abs(rng.normal(0.0, 0.001)))
        v = float(rng.lognormal(3.0, 1.0)) if i % 37 else 0.0
        rows.append([T0 + i * MINUTE, o, h, l, c, v])
        price = c
    return [[r[0]] + [float(np.float32(x)) for x in r[1:]] for r in rows]


def to_arr(rows: list[list[float]]) -> np.ndarray:
    arr = np.zeros(len(rows), dtype=cmod.CANDLE_DTYPE)
    arr["ts"] = [int(r[0]) for r in rows]
    for i, name in enumerate(("o", "h", "l", "c", "bv"), start=1):
        arr[name] = [r[i] for r in rows]
    return arr


def stub():
    self = types.SimpleNamespace(_ema_cache={}, _ema_inputs={}, exchange_name="bybit")
    self._ema_metric_series = types.MethodType(CM._ema_metric_series, self)
    self._ema = types.MethodType(CM._ema, self)
    self._unverified_synthetic_mask = lambda *a, **k: None
    return self


def window(table: list[list[float]], end_i: int, span: float) -> list[int]:
    n = max(1, math.ceil(2.0 * span))
    return list(range(max(0, end_i - n + 1), end_i + 1))


def main() -> int:
    table = candle_table()
    calls = []
    for metric, span in METRICS:
        self = stub()
        key = (metric, float(span), str(MINUTE))
        steps: list[tuple[str, list[int]]] = []
        end = 200
        for _ in range(5):
            steps.append(("next", window(table, end, span)))
            end += 1
        end += 3
        steps.append(("skip", window(table, end, span)))
        steps.append(("same", window(table, end, span)))
        end += 1
        steps.append(("next", window(table, end, span)))
        # Revise a candle the cached value already folded.
        orig = end - 5
        revised = list(table[orig])
        revised[2] = float(np.float32(revised[2] * 1.01))
        revised[4] = float(np.float32(revised[4] * 1.003))
        table.append(revised)
        rev_i = len(table) - 1

        def with_revision(rows: list[int]) -> list[int]:
            return [rev_i if i == orig else i for i in rows]

        end += 1
        steps.append(("revised", with_revision(window(table, end, span))))
        end += 1
        steps.append(("next", with_revision(window(table, end, span))))
        # Drop one row inside the window: the fold keeps the rows after it.
        end += 1
        dropped = end - 3
        steps.append(("gap", [i for i in with_revision(window(table, end, span)) if i != dropped]))
        end += 1
        steps.append(("next", [i for i in with_revision(window(table, end, span)) if i != dropped]))
        for kind, rows in steps:
            arr = to_arr([table[i] for i in rows])
            end_ts = int(arr[-1]["ts"])
            value = CM._ema_from_completed_window(self, "X", key, arr, span, end_ts, end_ts + MINUTE)
            calls.append({
                "metric": metric,
                "span": span,
                "kind": kind,
                "rows": rows,
                "end_ts": end_ts,
                "expected": float(value),
            })
    json.dump({"candles": table, "calls": calls}, sys.stdout, separators=(",", ":"))
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
