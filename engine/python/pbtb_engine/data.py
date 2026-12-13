"""Hourly bar sources. Every source yields the same shape, so a new store
(another exchange, S3, a database) is a new subclass and nothing else changes."""

from __future__ import annotations

import abc
import json
import os

import numpy as np

# Column order the Rust side expects: ts, open, high, low, close, turnover.
COLUMNS = ("ts", "open", "high", "low", "close", "turnover")


class HourlySource(abc.ABC):
    @abc.abstractmethod
    def instruments(self) -> list[dict]:
        """``[{"symbol": str, "listed_ms": int}, ...]``."""

    @abc.abstractmethod
    def bars(self, symbol: str) -> np.ndarray:
        """float64 array of shape (n, 6) in ``COLUMNS`` order, sorted by ts, unique ts."""


class NpyDirSource(HourlySource):
    """``<dir>/<SYMBOL>.npy`` arrays ``[ts, o, h, l, c, volume, turnover]`` (the
    lab's Bybit 1h cache) plus a Bybit ``instruments.json`` (the instruments-info
    list, or its rows keyed by symbol) carrying ``launchTime``. A symbol missing from the instruments file is listed at its
    first bar."""

    def __init__(self, directory: str, instruments_json: str | None = None, symbols: list[str] | None = None):
        self.directory = directory
        self._meta = {}
        if instruments_json:
            with open(instruments_json, encoding="utf-8") as f:
                meta = json.load(f)
            # Bybit's instruments-info list, or the same rows keyed by symbol.
            self._meta = {m["symbol"]: m for m in meta} if isinstance(meta, list) else meta
        names = sorted(n[:-4] for n in os.listdir(directory) if n.endswith(".npy"))
        self._symbols = [s for s in names if symbols is None or s in set(symbols)]
        self._cache: dict[str, np.ndarray] = {}

    def bars(self, symbol: str) -> np.ndarray:
        if symbol not in self._cache:
            a = np.load(os.path.join(self.directory, symbol + ".npy"))
            a = a[:, [0, 1, 2, 3, 4, 6]].astype(np.float64)
            a = a[np.argsort(a[:, 0], kind="stable")]
            keep = np.ones(len(a), dtype=bool)
            keep[1:] = a[1:, 0] != a[:-1, 0]
            self._cache[symbol] = np.ascontiguousarray(a[keep])
        return self._cache[symbol]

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
