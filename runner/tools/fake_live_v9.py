"""Run passivbot v9's fake-live harness and record every orchestrator call.

Line-9 counterpart of `fake_live_clock.py`: rebinds the wall-clock helpers
that the harness leaves on real time to the fake exchange's clock, wraps
`passivbot_rust.compute_ideal_orders_json` with the same recorder as
`pb_recorder_plugin.py` (accepted calls in PB_RUNNER_RECORD_DIR, refused ones
in its `rejected/`), gives `fetch_ohlcv` ccxt's `since`/`limit` paging,
vectorises the per-step candle priming, clears the fake exchange's disk
caches, then hands over to `src/tools/run_fake_live.py`.

Usage (cwd = passivbot v9 checkout):

    PB_RUNNER_RECORD_DIR=<dir> python <runner>/tools/fake_live_v9.py <config> <scenario> [run_fake_live args]
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import time

sys.path.insert(0, os.path.join(os.getcwd(), "src"))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import numpy as np  # noqa: E402

import candlestick_manager  # noqa: E402
from candlestick_manager import CANDLE_DTYPE  # noqa: E402
import utils  # noqa: E402
from exchanges.fake import FakeCCXTClient  # noqa: E402
import tools.run_fake_live as run_fake_live  # noqa: E402  (imports passivbot)
import pb_recorder_plugin  # noqa: E402,F401  (wraps compute_ideal_orders_json)

_clients: list[FakeCCXTClient] = []
_orig_init = FakeCCXTClient.__init__


def _tracking_init(self, *args, **kwargs):
    _orig_init(self, *args, **kwargs)
    _clients.append(self)


FakeCCXTClient.__init__ = _tracking_init
_wall = {"utc_ms": utils.utc_ms, "_utc_now_ms": getattr(candlestick_manager, "_utc_now_ms", None)}


def fake_utc_ms() -> float:
    return float(_clients[-1].now_ms) if _clients else _wall["utc_ms"]()


def fake_int_ms() -> int:
    return int(fake_utc_ms())


def install() -> int:
    patched = 0
    for module in list(sys.modules.values()):
        if module is None:
            continue
        for name, wall in _wall.items():
            if wall is not None and getattr(module, name, None) is wall:
                setattr(module, name, fake_utc_ms if name == "utc_ms" else fake_int_ms)
                patched += 1
    return patched


_orig_fetch_ohlcv = FakeCCXTClient.fetch_ohlcv


async def ccxt_like_fetch_ohlcv(self, symbol, timeframe="1m", since=None, limit=None, params=None):
    """`since` + `limit` returns the OLDEST `limit` rows from `since`, as ccxt does.

    fake.py returns `rows[-limit:]`, so a window longer than one page (1000
    hourly candles) would stop at the newest page and the 1h EMAs would fold
    1000 candles instead of `ceil(2 * span)` (D17, RECORDER.md A.3).
    """
    if timeframe == "1h" and since is not None:
        _h1_fetches.setdefault(symbol, []).append([int(time.time() * 1000), int(since)])
    if since is None or limit is None:
        return await _orig_fetch_ohlcv(self, symbol, timeframe, since, limit, params)
    rows = await _orig_fetch_ohlcv(self, symbol, timeframe, since, None, params)
    return rows[: int(limit)]


FakeCCXTClient.fetch_ohlcv = ccxt_like_fetch_ohlcv

# `{symbol: [[wall_ms, since], ...]}` of every 1h fetch, written next to the
# recordings as `h1_fetches.json`. The candle manager's 1h store starts where
# its earliest fetch started (boot warmup: `ceil((1 + activation_span_fraction)
# * span)` hours; a later EMA read: `ceil(2 * span)`), and a recording's stem
# is the wall time of its engine call, so a check rebuilds the store a
# recording saw from the fetches with an earlier wall time (D30).
_h1_fetches: dict[str, list[list[int]]] = {}
_np_candles: dict = {}


def fast_prime_fake_candles(bot, fake_client) -> None:
    """Vectorised `run_fake_live._prime_fake_candles`: same arrays, built once per symbol."""
    if not hasattr(bot, "cm"):
        return
    provider = getattr(bot, "market_snapshot_provider", None)
    if provider is not None and hasattr(provider, "_cache"):
        provider._cache.clear()
    n = int(fake_client.current_index) + 1
    for symbol in fake_client.symbols:
        key = (id(fake_client), symbol)
        full = _np_candles.get(key)
        if full is None:
            raw = np.asarray(fake_client._candles_by_symbol.get(symbol, []), dtype=float).reshape(-1, 6)
            full = np.zeros(len(raw), dtype=CANDLE_DTYPE)
            if len(raw):
                full["ts"] = raw[:, 0].astype(np.int64)
                for col, name in enumerate(("o", "h", "l", "c", "bv"), start=1):
                    full[name] = raw[:, col]
            _np_candles[key] = full
        bot.cm._cache[symbol] = full[:n].copy()
        bot.cm._ema_cache.pop(symbol, None)
        bot.cm._current_close_cache.pop(symbol, None)
        bot.cm._tf_range_cache.pop(symbol, None)


run_fake_live._prime_fake_candles = fast_prime_fake_candles

# Disk caches of the `fake` exchange. The fake clock runs in the past, so a
# markets.json left by another scenario always reads as fresh (utc_ms minus the
# file's mtime is negative) and its symbol set silently replaces the scenario's;
# runtime/fills caches would likewise carry one run's state into the next.
FAKE_CACHE_DIRS = ("caches/fake", "caches/ohlcv/fake", "caches/runtime/fake", "caches/fill_events/fake")


def clear_fake_caches() -> None:
    for rel in FAKE_CACHE_DIRS:
        shutil.rmtree(os.path.join(os.getcwd(), rel), ignore_errors=True)


if __name__ == "__main__":
    clear_fake_caches()
    print(f"[fake_live_v9] patched {install()} clock bindings", flush=True)
    sys.argv = [run_fake_live.__file__, *sys.argv[1:]]
    result = run_fake_live.main()
    record_dir = os.environ.get("PB_RUNNER_RECORD_DIR")
    if record_dir:
        with open(os.path.join(record_dir, "h1_fetches.json"), "w", encoding="utf-8") as f:
            json.dump(_h1_fetches, f, indent=1, sort_keys=True)
    pb_recorder_plugin.pytest_sessionfinish(
        type("S", (), {"items": [], "config": type("C", (), {"rootpath": os.getcwd()})()})(),
        0 if not result else result,
    )
    sys.exit(result or 0)
