"""End-to-end through the Rust module on synthetic bars."""

import json
import os
import sys

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))

from pbtb_engine import HourlySource, run_backtest  # noqa: E402

H = 3_600_000


class Synthetic(HourlySource):
    def __init__(self, paths):
        self.paths = paths

    def instruments(self):
        return [{"symbol": s, "listed_ms": 0} for s in self.paths]

    def bars(self, symbol):
        rows = [[h * H, 100.0, 100.0, 100.0, 100.0, 1.0] for h in range(3)]
        for i, (o, hi, lo, c) in enumerate(self.paths[symbol]):
            rows.append([(3 + i) * H, o, hi, lo, c, 1.0])
        return np.array(rows, dtype=np.float64)


CONFIG = {
    "version": 1, "name": "t", "side": "short",
    "features": {"rise": {"kind": "rise_from_low", "hours": 2}},
    "universe": {},
    "score": {"terms": [{"feature": "rise", "weight": 1.0}]},
    "entry": {"top_n": 1},
    "ladder": {"initial": {"quote": 100.0}, "legs": [{"distance": 0.1, "from": "avg_price", "qty_mult": 1.0}], "max_legs": 2},
    "exit": {"take_profit": 0.05},
    "risk": {"max_positions": 1},
}


def test_round_trip_matches_rust_scenario():
    src = Synthetic({"A": [(100.0, 112.0, 95.0, 108.0), (108.0, 108.0, 99.0, 100.0)]})
    r = run_backtest(CONFIG, src, 3 * H, 5 * H, 1000.0, warmup_days=1, maker_fee=0.0, taker_fee=0.0)
    assert list(r.fills.reason) == ["entry", "add", "take_profit"]
    assert abs(r.summary["final_equity"] - 1010.5) < 1e-9
    assert len(r.equity) == 2


def test_invalid_config_is_rejected():
    import pbtb_engine_rs

    bad = dict(CONFIG, version=99)
    try:
        pbtb_engine_rs.validate_config(json.dumps(bad))
    except ValueError as e:
        assert "version" in str(e)
    else:
        raise AssertionError("expected ValueError")
