"""Run passivbot v9's fake-live harness and record every orchestrator call.

Rebinds the wall-clock helpers that passivbot v9's fake-live harness leaves
on real time (and the order churn gate's `time.monotonic`) to the fake
exchange's clock, wraps
`passivbot_rust.compute_ideal_orders_json` with the same recorder as
`pb_recorder_plugin.py` (accepted calls in PB_RUNNER_RECORD_DIR, refused ones
in its `rejected/`), gives `fetch_ohlcv` ccxt's `since`/`limit` paging,
vectorises the per-step candle priming, clears the fake exchange's disk
caches, then hands over to `src/tools/run_fake_live.py`.

Usage (cwd = passivbot v9 checkout):

    PB_RUNNER_RECORD_DIR=<dir> python <runner>/tools/fake_live_v9.py <config> <scenario> [run_fake_live args]

PB_FAKE_STOP_AT_UNSETTLED=1 ends the run at the first bar the harness refuses
to advance (pending confirmation or execution; more frequent on a loaded CPU)
and still writes the artifacts of the steps before it.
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


class _ChurnClock:
    """`time` for the order churn gate: `monotonic()` reads the fake clock, so
    its rolling window counts fake minutes, as a live bot's counts real ones."""

    def __getattr__(self, name):
        return getattr(time, name)

    @staticmethod
    def monotonic() -> float:
        return fake_utc_ms() / 1000.0


def install() -> int:
    patched = 0
    from live import executor, reconciler

    for module in (executor, reconciler):
        module.time = _ChurnClock()
        patched += 1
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


# HSL native calls, recorded when PB_RUNNER_RECORD_DIR is set: one JSON line
# per evaluation in `hsl_calls.jsonl` (wall and fake clocks, metadata, a digest
# of each price grid, output). A grid spans up to 90 days of minutes, so it is
# kept as its length, edges and the SHA-256 of its (i64 ts, f64 price)
# little-endian rows in timestamp order, which a Rust check recomputes from the
# same candles.
def _grid_digest(grid) -> dict:
    import hashlib
    import struct

    values = sorted((int(t), float(p)) for t, p in grid.values().items())
    h = hashlib.sha256()
    for t, p in values:
        h.update(struct.pack("<qd", t, p))
    return {
        "len": len(values),
        "first": list(values[0]) if values else None,
        "last": list(values[-1]) if values else None,
        "sha256": h.hexdigest(),
    }


def install_hsl_recorder(record_dir: str) -> None:
    import passivbot_rust as pbr

    path = os.path.join(record_dir, "hsl_calls.jsonl")
    native_replay = pbr.HslV9Replay
    native_grids = pbr.hsl_v9_evaluate_grids

    def record(kind, replay_id, metadata, grids, output):
        row = {
            "wall_ms": int(time.time() * 1000),
            "fake_ms": fake_int_ms(),
            "kind": kind,
            "replay": replay_id,
            "metadata": json.loads(metadata),
            "grids": [_grid_digest(g) for g in grids],
            "output": json.loads(output),
        }
        with open(path, "a", encoding="utf-8") as f:
            f.write(json.dumps(row, allow_nan=False) + "\n")

    class RecordingReplay:
        """`HslV9Replay` that records each `evaluate_grids` call."""

        _next = 0

        def __init__(self):
            self._native = native_replay()
            RecordingReplay._next += 1
            self._id = RecordingReplay._next

        def evaluate_grids(self, metadata, grids):
            output = self._native.evaluate_grids(metadata, grids)
            record("replay", self._id, metadata, grids, output)
            return output

        def __getattr__(self, name):
            return getattr(self._native, name)

    def recording_grids(metadata, grids):
        output = native_grids(metadata, grids)
        record("one_shot", None, metadata, grids, output)
        return output

    pbr.HslV9Replay = RecordingReplay
    pbr.hsl_v9_evaluate_grids = recording_grids


def install_stop_at_unsettled() -> None:
    """With PB_FAKE_STOP_AT_UNSETTLED set, a bar that ends with pending
    confirmation or execution stops the run there instead of raising, so the
    steps before it still yield `remote_calls.json` and the recordings."""
    refuse = run_fake_live._refuse_unsettled_fake_bar

    def stop(result, summaries, snapshot_dir):
        try:
            refuse(result, summaries, snapshot_dir)
        except RuntimeError as exc:
            print(f"[fake_live_v9] stopping at step {len(summaries)}: {exc}", flush=True)
            for client in _clients:
                client.has_next_step = lambda: False

    run_fake_live._refuse_unsettled_fake_bar = stop


def clear_fake_caches() -> None:
    for rel in FAKE_CACHE_DIRS:
        shutil.rmtree(os.path.join(os.getcwd(), rel), ignore_errors=True)


if __name__ == "__main__":
    clear_fake_caches()
    print(f"[fake_live_v9] patched {install()} clock bindings", flush=True)
    if os.environ.get("PB_RUNNER_RECORD_DIR"):
        install_hsl_recorder(os.environ["PB_RUNNER_RECORD_DIR"])
    if os.environ.get("PB_FAKE_STOP_AT_UNSETTLED"):
        install_stop_at_unsettled()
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
