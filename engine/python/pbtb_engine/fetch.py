"""Fill the engine's own 1h store only where no other source has the hours.

``fill_missing`` asks a ``have`` source (usually a ``LayeredSource`` over
passivbot's caches and the store itself) which hours exist, fetches only the
gaps and merges them into ``<store>/<SYMBOL>.npy`` in the
``[ts, o, h, l, c, volume, turnover]`` layout that ``NpyDirSource`` reads.
"""

from __future__ import annotations

import json
import os
import time
import urllib.parse
import urllib.request
from typing import Callable

import numpy as np

from .data import HOUR_MS, HourlySource, NpyDirSource, missing_hours

# fetch(symbol, start_ms, end_ms) -> rows [ts, o, h, l, c, volume, turnover]
# with ts in [start_ms, end_ms).
Fetcher = Callable[[str, int, int], np.ndarray]

BYBIT = "https://api.bybit.com"


def bybit_hourly(symbol: str, start_ms: int, end_ms: int, pause: float = 0.1, retries: int = 5) -> np.ndarray:
    """Bybit v5 linear klines, 1000 per request, oldest first."""
    rows: list[list[float]] = []
    lo = start_ms
    while lo < end_ms:
        hi = min(end_ms, lo + 1000 * HOUR_MS) - 1
        q = urllib.parse.urlencode(
            {"category": "linear", "symbol": symbol, "interval": "60", "start": lo, "end": hi, "limit": 1000}
        )
        for attempt in range(retries):
            try:
                with urllib.request.urlopen(f"{BYBIT}/v5/market/kline?{q}", timeout=20) as r:
                    body = json.load(r)
                if body.get("retCode") != 0:
                    raise RuntimeError(body.get("retMsg"))
                break
            except Exception:
                if attempt == retries - 1:
                    raise
                time.sleep(pause * 2 ** (attempt + 2))
        got = [[float(x) for x in k[:7]] for k in body["result"]["list"]]
        rows.extend(r for r in got if start_ms <= r[0] < end_ms)
        lo = hi + 1
        time.sleep(pause)
    a = np.array(rows, dtype=np.float64).reshape(-1, 7)
    return a[np.argsort(a[:, 0], kind="stable")]


def fill_missing(
    store: NpyDirSource,
    have: HourlySource,
    symbol: str,
    start_ms: int,
    end_ms: int,
    listed_ms: int = 0,
    fetch: Fetcher = bybit_hourly,
    now_ms: int | None = None,
) -> int:
    """Fetch the hours of ``[max(start_ms, listed_ms), end_ms)`` that ``have``
    lacks into ``store``; returns the number of rows added. The hour still
    open at ``now_ms`` (default: the clock) and later ones are never fetched,
    so a partial candle is never stored. Hours the exchange has no candle for
    stay missing and are asked for again on the next call."""
    now_ms = int(time.time() * 1000) if now_ms is None else now_ms
    end_ms = min(end_ms, now_ms // HOUR_MS * HOUR_MS)
    lo = max(start_ms, listed_ms)
    gaps = missing_hours(have.bars(symbol)[:, 0], lo, end_ms)
    new = [r for r in (fetch(symbol, a, b) for a, b in gaps) if len(r)]
    if not new:
        return 0
    path = os.path.join(store.directory, symbol + ".npy")
    old = np.load(path) if os.path.exists(path) else np.zeros((0, 7))
    merged = np.concatenate([old, *new])
    merged = merged[np.argsort(merged[:, 0], kind="stable")]
    keep = np.ones(len(merged), dtype=bool)
    keep[1:] = merged[1:, 0] != merged[:-1, 0]
    os.makedirs(store.directory, exist_ok=True)
    tmp = path + ".part"
    with open(tmp, "wb") as f:
        np.save(f, merged[keep])
    os.replace(tmp, path)
    store.invalidate(symbol)
    return int(keep.sum()) - len(old)

