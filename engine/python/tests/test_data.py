import os

import numpy as np

from pbtb_engine.data import (
    HOUR_MS,
    LayeredSource,
    MinuteToHourly,
    NpyDirSource,
    PassivbotCache,
    passivbot_coin,
    missing_hours,
    resample_hourly,
)
from pbtb_engine.fetch import fill_missing

MIN = 60_000
DAY = 24 * HOUR_MS


def minutes(t0, n, base=100.0):
    ts = t0 + np.arange(n) * MIN
    c = base + np.arange(n, dtype=float)
    return np.column_stack([ts, c, c + 0.5, c - 0.5, c, np.ones(n)])


def test_resample_hourly_aggregates_each_hour():
    h = resample_hourly(minutes(0, 120))
    assert h.shape == (2, 6)
    assert list(h[0, :5]) == [0, 100.0, 159.5, 99.5, 159.0]
    assert h[1, 0] == HOUR_MS and h[1, 1] == 160.0 and h[1, 4] == 219.0
    assert h[0, 5] == sum(100.0 + i for i in range(60))
    # Hour 1 has only 37 minutes and is dropped.
    assert list(resample_hourly(minutes(0, 97))[:, 0]) == [0]


def _v9_shard(path, rows):
    dt = np.dtype([("ts", "<i8"), ("o", "<f4"), ("h", "<f4"), ("l", "<f4"), ("c", "<f4"), ("bv", "<f4")])
    a = np.zeros(len(rows), dtype=dt)
    for i, n in enumerate(dt.names):
        a[n] = rows[:, i]
    os.makedirs(os.path.dirname(path), exist_ok=True)
    np.save(path, a)


def _v8_shard(path, rows):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    np.save(path, rows)


def test_passivbot_cache_reads_both_layouts_v9_first(tmp_path):
    root = str(tmp_path)
    _v9_shard(f"{root}/caches/ohlcv/bybit/1m/AAA_USDT_USDT/1970-01-01.npy", minutes(0, 60, base=1.0))
    # v8 overlaps the v9 hour with other prices and adds the next hour.
    _v8_shard(f"{root}/historical_data/ohlcvs_bybit/AAA/1970-01-01.npy", minutes(0, 120, base=50.0))
    _v8_shard(f"{root}/historical_data/ohlcvs_bybit/BBB/1970-01-01.npy", minutes(0, 60))
    c = PassivbotCache(root, ["AAAUSDT", "BBBUSDT", "CCCUSDT"])
    assert c.symbols() == ["AAAUSDT", "BBBUSDT"]
    m = c.minutes("AAAUSDT")
    assert len(m) == 120 and m[0, 1] == 1.0 and m[60, 1] == 110.0
    assert len(c.minutes("ZZZUSDT")) == 0
    hourly = MinuteToHourly(c)
    assert [i["symbol"] for i in hourly.instruments()] == ["AAAUSDT", "BBBUSDT"]


def _store(tmp_path, symbol, hours, close=1.0, launch=None):
    d = tmp_path / "store"
    d.mkdir(exist_ok=True)
    rows = np.array([[h * HOUR_MS, close, close, close, close, 1.0, 9.0] for h in hours], dtype=float)
    np.save(d / f"{symbol}.npy", rows)
    inst = tmp_path / "instruments.json"
    inst.write_text('[{"symbol": "%s", "launchTime": "%d"}]' % (symbol, launch or 0))
    return NpyDirSource(str(d), str(inst))


def test_layered_source_first_source_wins_and_earliest_listing(tmp_path):
    store = _store(tmp_path, "AAAUSDT", [1, 2], close=7.0)
    root = str(tmp_path / "pb")
    _v8_shard(f"{root}/historical_data/ohlcvs_bybit/AAA/1970-01-01.npy", minutes(0, 180))
    src = LayeredSource(store, MinuteToHourly(PassivbotCache(root, ["AAAUSDT"])))
    b = src.bars("AAAUSDT")
    assert list(b[:, 0]) == [0, HOUR_MS, 2 * HOUR_MS]
    assert list(b[:, 4]) == [159.0, 7.0, 7.0]
    assert src.instruments() == [{"symbol": "AAAUSDT", "listed_ms": 0}]


def test_missing_hours_ranges():
    have = np.array([0, 1, 4, 5]) * HOUR_MS
    assert missing_hours(have, 0, 8 * HOUR_MS) == [(2 * HOUR_MS, 4 * HOUR_MS), (6 * HOUR_MS, 8 * HOUR_MS)]
    assert missing_hours(have, 0, 2 * HOUR_MS) == []
    assert missing_hours(np.array([]), HOUR_MS + 1, 3 * HOUR_MS) == [(2 * HOUR_MS, 3 * HOUR_MS)]


def test_fill_missing_downloads_only_what_no_source_has(tmp_path):
    store = _store(tmp_path, "AAAUSDT", [0, 1])
    root = str(tmp_path / "pb")
    # passivbot holds hours 3 and 4.
    _v8_shard(f"{root}/historical_data/ohlcvs_bybit/AAA/1970-01-01.npy", minutes(3 * HOUR_MS, 120))
    have = LayeredSource(store, MinuteToHourly(PassivbotCache(root, ["AAAUSDT"])))
    asked = []

    def fetch(symbol, lo, hi):
        asked.append((lo // HOUR_MS, hi // HOUR_MS))
        return np.array([[h * HOUR_MS, 2.0, 2.0, 2.0, 2.0, 1.0, 9.0] for h in range(lo // HOUR_MS, hi // HOUR_MS)])

    assert fill_missing(store, have, "AAAUSDT", 0, 7 * HOUR_MS, fetch=fetch, now_ms=DAY) == 3
    assert asked == [(2, 3), (5, 7)]
    assert list(store.bars("AAAUSDT")[:, 0] // HOUR_MS) == [0, 1, 2, 5, 6]
    assert not [n for n in os.listdir(store.directory) if not n.endswith(".npy")]
    asked.clear()
    assert fill_missing(store, have, "AAAUSDT", 0, 7 * HOUR_MS, fetch=fetch, now_ms=DAY) == 0
    assert asked == []


def test_passivbot_v8_dirs_map_only_to_known_symbols(tmp_path):
    root = str(tmp_path)
    v8 = f"{root}/historical_data/ohlcvs_bybit"
    _v8_shard(f"{v8}/PEPE/1970-01-01.npy", minutes(0, 60, base=5.0))
    _v8_shard(f"{v8}/SHIB/1970-01-01.npy", minutes(0, 60, base=6.0))
    _v8_shard(f"{v8}/BTCUSDT/1970-01-01.npy", minutes(0, 60, base=7.0))
    _v8_shard(f"{v8}/ORPHAN/1970-01-01.npy", minutes(0, 60))
    assert passivbot_coin("1000PEPEUSDT") == "PEPE" and passivbot_coin("10000SATSUSDT") == "SATS"
    # SHIB is ambiguous: both SHIBUSDT and 1000SHIBUSDT exist.
    c = PassivbotCache(root, ["1000PEPEUSDT", "SHIBUSDT", "1000SHIBUSDT", "BTCUSDT"])
    assert c.symbols() == ["1000PEPEUSDT", "BTCUSDT"]
    assert c.minutes("1000PEPEUSDT")[0, 1] == 5.0
    assert c.minutes("BTCUSDT")[0, 1] == 7.0
    assert c.first_ts("BTCUSDT") == 0 and c.first_ts("SHIBUSDT") is None


def test_fill_missing_never_fetches_the_open_hour(tmp_path):
    store = _store(tmp_path, "AAAUSDT", [0])
    asked = []

    def fetch(symbol, lo, hi):
        asked.append((lo // HOUR_MS, hi // HOUR_MS))
        return np.array([[h * HOUR_MS, 2.0, 2.0, 2.0, 2.0, 1.0, 9.0] for h in range(lo // HOUR_MS, hi // HOUR_MS)])

    # 03:37 now: hour 3 is still open even though end is later.
    now = 3 * HOUR_MS + 37 * MIN
    assert fill_missing(store, store, "AAAUSDT", 0, 10 * HOUR_MS, fetch=fetch, now_ms=now) == 2
    assert asked == [(1, 3)]
