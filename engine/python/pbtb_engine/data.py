"""Bar sources. Every hourly source yields the same shape, so a new store
(another exchange, S3, a database, passivbot's caches) is a new subclass and
nothing else changes. ``LayeredSource`` stacks sources in priority order, so
data that already exists somewhere is read from there and only the rest is
downloaded."""

from __future__ import annotations

import abc
import glob
import json
import os

import numpy as np

# Column order the Rust side expects: ts, open, high, low, close, turnover.
COLUMNS = ("ts", "open", "high", "low", "close", "turnover")
HOUR_MS = 3_600_000
DAY_MS = 24 * HOUR_MS


def _sorted_unique(a: np.ndarray) -> np.ndarray:
    """Rows sorted by ts; of rows sharing a ts the first one is kept."""
    a = a[np.argsort(a[:, 0], kind="stable")]
    keep = np.ones(len(a), dtype=bool)
    keep[1:] = a[1:, 0] != a[:-1, 0]
    return np.ascontiguousarray(a[keep])


class HourlySource(abc.ABC):
    @abc.abstractmethod
    def instruments(self) -> list[dict]:
        """``[{"symbol": str, "listed_ms": int}, ...]``."""

    @abc.abstractmethod
    def bars(self, symbol: str) -> np.ndarray:
        """float64 array of shape (n, 6) in ``COLUMNS`` order, sorted by ts, unique ts.
        A symbol the source does not hold gives an empty (0, 6) array."""


class MinuteSource(abc.ABC):
    @abc.abstractmethod
    def symbols(self) -> list[str]:
        """Exchange symbols, e.g. ``BTCUSDT``."""

    @abc.abstractmethod
    def minutes(self, symbol: str) -> np.ndarray:
        """float64 array of shape (n, 6): ts, open, high, low, close, base volume;
        sorted, unique ts. Empty (0, 6) for an unknown symbol."""


def _empty() -> np.ndarray:
    return np.zeros((0, 6), dtype=np.float64)


class NpyDirSource(HourlySource):
    """``<dir>/<SYMBOL>.npy`` arrays ``[ts, o, h, l, c, volume, turnover]`` (the
    lab's Bybit 1h cache) plus a Bybit ``instruments.json`` (the instruments-info
    list, or its rows keyed by symbol) carrying ``launchTime``. A symbol missing
    from the instruments file is listed at its first bar."""

    def __init__(self, directory: str, instruments_json: str | None = None, symbols: list[str] | None = None):
        self.directory = directory
        self._meta = {}
        if instruments_json:
            with open(instruments_json, encoding="utf-8") as f:
                meta = json.load(f)
            # Bybit's instruments-info list, or the same rows keyed by symbol.
            self._meta = {m["symbol"]: m for m in meta} if isinstance(meta, list) else meta
        names = sorted(n[:-4] for n in os.listdir(directory) if n.endswith(".npy")) if os.path.isdir(directory) else []
        wanted = None if symbols is None else set(symbols)
        self._symbols = [s for s in names if wanted is None or s in wanted]
        self._cache: dict[str, np.ndarray] = {}

    def bars(self, symbol: str) -> np.ndarray:
        if symbol not in self._cache:
            path = os.path.join(self.directory, symbol + ".npy")
            if not os.path.exists(path):
                return _empty()
            a = np.load(path)
            self._cache[symbol] = _sorted_unique(a[:, [0, 1, 2, 3, 4, 6]].astype(np.float64))
        return self._cache[symbol]

    def invalidate(self, symbol: str) -> None:
        self._cache.pop(symbol, None)
        if symbol not in self._symbols:
            self._symbols = sorted([*self._symbols, symbol])

    def instruments(self) -> list[dict]:
        out = []
        for s in self._symbols:
            launch = int((self._meta.get(s) or {}).get("launchTime") or 0)
            if launch <= 0:
                b = self.bars(s)
                if not len(b):
                    continue
                launch = int(b[0, 0])
            out.append({"symbol": s, "listed_ms": launch})
        return out


class PassivbotCache(MinuteSource):
    """Read-only view of a passivbot checkout's 1m candles for one exchange.

    Two layouts exist and both are read; where they overlap the v9 one wins:
    - v9: ``caches/ohlcv/<exchange>/1m/<COIN>_USDT_USDT/YYYY-MM-DD.npy``, a
      structured array ``(ts, o, h, l, c, bv)``.
    - v8: ``historical_data/ohlcvs_<exchange>/<COIN>/YYYY-MM-DD.npy``, a plain
      ``(1440, 6)`` array ``[ts, o, h, l, c, volume]``.
    Only USDT-margined linear contracts are mapped (``COIN`` -> ``COINUSDT``).
    """

    def __init__(self, root: str, exchange: str = "bybit"):
        self.v9 = os.path.join(root, "caches", "ohlcv", exchange, "1m")
        self.v8 = os.path.join(root, "historical_data", f"ohlcvs_{exchange}")
        self._cache: dict[str, np.ndarray] = {}

    def _dirs(self, symbol: str) -> list[str]:
        if not symbol.endswith("USDT"):
            return []
        coin = symbol[: -len("USDT")]
        return [os.path.join(self.v9, f"{coin}_USDT_USDT"), os.path.join(self.v8, coin)]

    def symbols(self) -> list[str]:
        out = set()
        if os.path.isdir(self.v9):
            out |= {n[: -len("_USDT_USDT")] + "USDT" for n in os.listdir(self.v9) if n.endswith("_USDT_USDT")}
        if os.path.isdir(self.v8):
            out |= {n + "USDT" for n in os.listdir(self.v8) if os.path.isdir(os.path.join(self.v8, n))}
        return sorted(out)

    @staticmethod
    def _load(path: str) -> np.ndarray:
        a = np.load(path)
        if a.dtype.names:
            return np.column_stack([a[n].astype(np.float64) for n in a.dtype.names[:6]])
        return a[:, :6].astype(np.float64)

    def minutes(self, symbol: str) -> np.ndarray:
        if symbol not in self._cache:
            parts = []
            for d in self._dirs(symbol):
                for f in sorted(glob.glob(os.path.join(d, "*.npy"))):
                    a = self._load(f)
                    if a.ndim == 2 and len(a):
                        parts.append(a)
            self._cache[symbol] = _sorted_unique(np.concatenate(parts)) if parts else _empty()
        return self._cache[symbol]


def resample_hourly(m: np.ndarray) -> np.ndarray:
    """1m ``[ts, o, h, l, c, base_volume]`` -> 1h ``COLUMNS``. Turnover is
    approximated as ``sum(volume * close)`` because passivbot keeps base volume
    only. Every hour with at least one minute yields a bar."""
    if not len(m):
        return _empty()
    hour = (m[:, 0] // HOUR_MS).astype(np.int64)
    starts = np.flatnonzero(np.r_[True, hour[1:] != hour[:-1]])
    ends = np.r_[starts[1:], len(m)]
    out = np.empty((len(starts), 6), dtype=np.float64)
    out[:, 0] = hour[starts] * HOUR_MS
    out[:, 1] = m[starts, 1]
    out[:, 2] = np.maximum.reduceat(m[:, 2], starts)
    out[:, 3] = np.minimum.reduceat(m[:, 3], starts)
    out[:, 4] = m[ends - 1, 4]
    out[:, 5] = np.add.reduceat(m[:, 5] * m[:, 4], starts)
    return out


class MinuteToHourly(HourlySource):
    """An hourly view of a minute source. ``listed_ms`` is the first minute."""

    def __init__(self, source: MinuteSource):
        self.source = source

    def bars(self, symbol: str) -> np.ndarray:
        return resample_hourly(self.source.minutes(symbol))

    def instruments(self) -> list[dict]:
        out = []
        for s in self.source.symbols():
            m = self.source.minutes(s)
            if len(m):
                out.append({"symbol": s, "listed_ms": int(m[0, 0])})
        return out


class LayeredSource(HourlySource):
    """Sources in priority order: for each hour the first source holding it
    wins. ``listed_ms`` is the earliest any source reports, so a source that
    knows the real launch time (an instruments file) is not overridden by one
    whose data merely starts later."""

    def __init__(self, *sources: HourlySource):
        self.sources = sources

    def bars(self, symbol: str) -> np.ndarray:
        parts = [b for b in (s.bars(symbol) for s in self.sources) if len(b)]
        if not parts:
            return _empty()
        return _sorted_unique(np.concatenate(parts))

    def instruments(self) -> list[dict]:
        listed: dict[str, int] = {}
        for src in self.sources:
            for i in src.instruments():
                s, t = i["symbol"], int(i["listed_ms"])
                listed[s] = min(listed.get(s, t), t)
        return [{"symbol": s, "listed_ms": t} for s, t in sorted(listed.items())]


def missing_hours(have_ts: np.ndarray, start_ms: int, end_ms: int) -> list[tuple[int, int]]:
    """Half-open ``[lo, hi)`` ranges of hour starts in ``[start_ms, end_ms)``
    that ``have_ts`` lacks."""
    start = -(-start_ms // HOUR_MS) * HOUR_MS
    grid = np.arange(start, end_ms, HOUR_MS, dtype=np.int64)
    if not len(grid):
        return []
    miss = grid[~np.isin(grid, np.asarray(have_ts, dtype=np.int64))]
    if not len(miss):
        return []
    breaks = np.flatnonzero(np.diff(miss) != HOUR_MS)
    los = np.r_[miss[0], miss[breaks + 1]]
    his = np.r_[miss[breaks], miss[-1]] + HOUR_MS
    return [(int(a), int(b)) for a, b in zip(los, his)]
