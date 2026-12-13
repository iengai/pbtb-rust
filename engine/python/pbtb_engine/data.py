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

    def first_ts(self, symbol: str) -> int | None:
        m = self.minutes(symbol)
        return int(m[0, 0]) if len(m) else None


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

    def known_symbols(self) -> list[str]:
        """Symbols in the instruments file, stored or not."""
        return sorted(self._meta)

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


def passivbot_coin(symbol: str) -> str:
    """passivbot's v8 coin directory for a Bybit USDT symbol: the quote is
    dropped and a ``1000``/``10000``/... multiplier removed wherever it sits
    (``1000PEPEUSDT`` -> ``PEPE``), as passivbot's ``symbol_to_coin`` does."""
    coin = symbol[: -len("USDT")] if symbol.endswith("USDT") else symbol
    i = coin.find("1000")
    if i >= 0:
        j = i + 1
        while j < len(coin) and coin[j] == "0":
            j += 1
        coin = coin[:i] + coin[j:]
    return coin


class PassivbotCache(MinuteSource):
    """Read-only view of a passivbot checkout's 1m candles for known Bybit
    USDT symbols. Directories are looked up from ``symbols`` (usually the
    exchange's instrument list), never listed blindly, so a passivbot directory
    name can't become a symbol the exchange doesn't have.

    Layouts, in priority order where they overlap:
    - v9: ``caches/ohlcv/<exchange>/1m/<BASE>_USDT_USDT/YYYY-MM-DD.npy``, a
      structured array ``(ts, o, h, l, c, bv)``; ``BASE`` keeps the multiplier.
    - v8: ``historical_data/ohlcvs_<exchange>/<COIN>/*.npy``, plain
      ``[ts, o, h, l, c, volume]`` rows; ``COIN`` per ``passivbot_coin``. A coin
      two known symbols map to (``PEPEUSDT`` and ``1000PEPEUSDT``) is ambiguous
      and not read.
    - older v8: ``historical_data/ohlcvs_<exchange>/<SYMBOL>/*.npy``.
    """

    def __init__(self, root: str, symbols: list[str], exchange: str = "bybit"):
        self.v9 = os.path.join(root, "caches", "ohlcv", exchange, "1m")
        self.v8 = os.path.join(root, "historical_data", f"ohlcvs_{exchange}")
        usdt = sorted({s for s in symbols if s.endswith("USDT")})
        coins: dict[str, list[str]] = {}
        for s in usdt:
            coins.setdefault(passivbot_coin(s), []).append(s)
        self._dirs: dict[str, list[str]] = {}
        for s in usdt:
            dirs = [os.path.join(self.v9, f"{s[: -len('USDT')]}_USDT_USDT")]
            if len(coins[passivbot_coin(s)]) == 1:
                dirs.append(os.path.join(self.v8, passivbot_coin(s)))
            dirs.append(os.path.join(self.v8, s))
            dirs = [d for d in dirs if os.path.isdir(d)]
            if dirs:
                self._dirs[s] = dirs

    def symbols(self) -> list[str]:
        return sorted(self._dirs)

    @staticmethod
    def _load(path: str) -> np.ndarray:
        a = np.load(path)
        if a.dtype.names:
            return np.column_stack([a[n].astype(np.float64) for n in a.dtype.names[:6]])
        return a[:, :6].astype(np.float64)

    def _shards(self, symbol: str):
        for d in self._dirs.get(symbol, []):
            for f in sorted(glob.glob(os.path.join(d, "*.npy"))):
                a = self._load(f)
                if a.ndim == 2 and len(a):
                    yield a

    def minutes(self, symbol: str) -> np.ndarray:
        parts = list(self._shards(symbol))
        return _sorted_unique(np.concatenate(parts)) if parts else _empty()

    def first_ts(self, symbol: str) -> int | None:
        """Earliest minute, from each layout's first shard only."""
        firsts = []
        for d in self._dirs.get(symbol, []):
            for f in sorted(glob.glob(os.path.join(d, "*.npy"))):
                a = self._load(f)
                if a.ndim == 2 and len(a):
                    firsts.append(int(a[:, 0].min()))
                    break
        return min(firsts) if firsts else None


def resample_hourly(m: np.ndarray) -> np.ndarray:
    """1m ``[ts, o, h, l, c, base_volume]`` -> 1h ``COLUMNS``. Turnover is
    approximated as ``sum(volume * close)`` because passivbot keeps base volume
    only. Only hours with all 60 minutes yield a bar: a partial hour (data
    still being written, or a hole) is left missing so a better source or a
    download fills it."""
    if not len(m):
        return _empty()
    hour = (m[:, 0] // HOUR_MS).astype(np.int64)
    starts = np.flatnonzero(np.r_[True, hour[1:] != hour[:-1]])
    ends = np.r_[starts[1:], len(m)]
    full = (ends - starts) == 60
    if not full.all():
        keep = np.repeat(full, ends - starts)
        return resample_hourly(m[keep]) if keep.any() else _empty()
    out = np.empty((len(starts), 6), dtype=np.float64)
    out[:, 0] = hour[starts] * HOUR_MS
    out[:, 1] = m[starts, 1]
    out[:, 2] = np.maximum.reduceat(m[:, 2], starts)
    out[:, 3] = np.minimum.reduceat(m[:, 3], starts)
    out[:, 4] = m[ends - 1, 4]
    out[:, 5] = np.add.reduceat(m[:, 5] * m[:, 4], starts)
    return out


class MinuteToHourly(HourlySource):
    """An hourly view of a minute source; keeps the hourly bars, not the
    minutes. ``listed_ms`` is the first minute."""

    def __init__(self, source: MinuteSource):
        self.source = source
        self._cache: dict[str, np.ndarray] = {}

    def bars(self, symbol: str) -> np.ndarray:
        if symbol not in self._cache:
            self._cache[symbol] = resample_hourly(self.source.minutes(symbol))
        return self._cache[symbol]

    def instruments(self) -> list[dict]:
        out = []
        for s in self.source.symbols():
            t = self.source.first_ts(s)
            if t is not None:
                out.append({"symbol": s, "listed_ms": t})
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
