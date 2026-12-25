"""The self-built engine's runs, turned into the artifacts the console draws.

    python -m unittest scripts/ops/tests/test_engine_backtests.py
"""
from __future__ import annotations

import csv
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import backtest_engine_templates as bet  # noqa: E402

HOUR_MS = 3_600_000
START_MS = bet.seconds("2026-01-01") * 1000


def job(config: dict | None = None, pbtb: dict | None = None, artifact: dict | None = None, end: str = "2026-01-03") -> bet.Job:
    template = SimpleNamespace(
        name="tpl-x", config={"strategy": {"universe": {"include": ["AUSDT"]}}} | (config or {}), backtest={},
        pbtb=pbtb or {}, engine="pbtb1", exchange=None, strategies=None, source_sha="s", trading_sha="t",
    )
    return bet.Job(template, artifact, None, end)


def fill(hour: int, order_side: str, qty: float, price: float, symbol: str = "AUSDT", side: str = "long") -> dict:
    return {"ts": START_MS + hour * HOUR_MS, "symbol": symbol, "side": side, "order_side": order_side, "qty": qty, "price": price}


class FakeEngine:
    """Stands in for pbtb-bt: each backtest writes the next summary, a store command is only recorded."""

    def __init__(self, summaries: list[dict], fills: list[dict]):
        self.summaries, self.fills, self.calls = list(summaries), fills, []

    def __call__(self, cmd, **_):
        self.calls.append(cmd[1:])
        if cmd[1] == "backtest":
            out = Path(cmd[cmd.index("--out") + 1]) / cmd[cmd.index("--balance") + 1]
            out.mkdir(parents=True, exist_ok=True)
            summary = self.summaries.pop(0)
            (out / "summary.json").write_text(json.dumps(summary), encoding="utf-8")
            with (out / "fills.csv").open("w", newline="", encoding="utf-8") as handle:
                writer = csv.DictWriter(handle, list(fill(0, "buy", 1, 1)))
                writer.writeheader()
                writer.writerows(self.fills)
            hours = [f"AUSDT,{START_MS + i * HOUR_MS}" for i in range(summary["missing_minutes"])]
            (out / "missing_1m.csv").write_text("\n".join(["symbol,hour_ms", *hours]), encoding="utf-8")
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    def named(self, name: str) -> list[list[str]]:
        return [c for c in self.calls if c[0] == name]


def backtester(engine: FakeEngine, fill_stores: bool = True) -> bet.Backtester:
    args = SimpleNamespace(
        store="h1", minutes="m1", funding="f", instruments="i", risk_limits=None, passivbot_root=None,
        pbtb_bt="pbtb-bt", fill=fill_stores,
    )
    return bet.Backtester(args, run=engine)


COMPLETE = {"missing_minutes": 0, "missing_funding": []}


class Refining(unittest.TestCase):
    def refine(self, engine: FakeEngine, a_job: bet.Job, fill_stores: bool = True, launched: int = 0, store: str = "h1"):
        with tempfile.TemporaryDirectory() as out:
            runner = backtester(engine, fill_stores)
            runner.args.store = store
            runner.args.instruments = Path(out) / "instruments.json"
            runner.args.instruments.write_text(
                json.dumps([{"symbol": "AUSDT", "launchTime": str(launched)}]), encoding="utf-8")
            return runner.refined(a_job, Path(out))

    def test_a_listing_hour_is_let_through_after_one_download(self):
        engine = FakeEngine([COMPLETE | {"missing_minutes": n} for n in (3, 1)], [fill(0, "buy", 1, 1)])
        self.refine(engine, job(), launched=START_MS - 14 * 60_000)
        self.assertEqual((len(engine.named("backtest")), len(engine.named("fill-1m"))), (2, 1))

    def test_a_delisting_hour_is_let_through_after_one_download(self):
        engine = FakeEngine([COMPLETE | {"missing_minutes": 1}] * 2, [fill(0, "buy", 1, 1)])
        with tempfile.TemporaryDirectory() as store:
            (Path(store) / "AUSDT.npy").write_bytes(b"header" + bet.BAR.pack(START_MS, 1, 1, 1, 1, 0, 0))
            self.refine(engine, job(), store=store)
        self.assertEqual((len(engine.named("backtest")), len(engine.named("fill-1m"))), (2, 1))

    def test_only_the_first_hour_after_a_listing_is_let_through(self):
        engine = FakeEngine([COMPLETE | {"missing_minutes": 2}], [])
        with self.assertRaisesRegex(RuntimeError, "lack 1 hour"):
            self.refine(engine, job(), fill_stores=False, launched=START_MS - 14 * 60_000)

    def test_it_repeats_until_every_hour_was_on_1m_candles(self):
        engine = FakeEngine([COMPLETE | {"missing_minutes": 5}, COMPLETE], [fill(0, "buy", 1, 1)])
        self.refine(engine, job())
        self.assertEqual((len(engine.named("backtest")), len(engine.named("fill-1m"))), (2, 1))

    def test_a_named_coins_funding_is_topped_up_before_the_run(self):
        engine = FakeEngine([COMPLETE], [fill(0, "buy", 1, 1)])
        self.refine(engine, job())
        self.assertEqual([c[0] for c in engine.calls], ["fill", "fill-funding", "backtest"])

    def test_a_whole_market_run_repeats_with_the_funding_of_what_it_traded(self):
        engine = FakeEngine([COMPLETE, COMPLETE], [fill(0, "buy", 1, 1, "ZUSDT")])
        self.refine(engine, job({"strategy": {}}))
        self.assertIn("ZUSDT", engine.named("fill-funding")[0])
        self.assertEqual(len(engine.named("backtest")), 2)

    def test_stores_left_as_they_are_fail_the_run_they_cannot_serve(self):
        engine = FakeEngine([COMPLETE | {"missing_minutes": 5}], [])
        with self.assertRaisesRegex(RuntimeError, "5 hour"):
            self.refine(engine, job(), fill_stores=False)
        self.assertEqual([c[0] for c in engine.calls], ["backtest"])


class Delisting(unittest.TestCase):
    def found(self, volume: float, last_hour: int, end_hour: int) -> int:
        with tempfile.TemporaryDirectory() as out:
            runner = backtester(FakeEngine([], []))
            runner.args.store = Path(out)
            bars = [(START_MS, 1, 1, 1, 1, 9, 9), (START_MS + last_hour * HOUR_MS, 1, 1, 1, 1, volume, 0)]
            (Path(out) / "AUSDT.npy").write_bytes(b"header" + b"".join(bet.BAR.pack(*bar) for bar in bars))
            missing = [{"symbol": s, "hour_ms": str(START_MS + 5 * HOUR_MS)} for s in ("AUSDT", "UNSTOREDUSDT")]
            return len(runner.delisting_hours(missing, START_MS + end_hour * HOUR_MS))

    def test_the_hour_a_coins_history_ends_on_untraded_is_its_delisting(self):
        self.assertEqual(self.found(volume=0, last_hour=5, end_hour=100), 1)

    def test_a_traded_an_inner_or_a_recent_hour_is_not(self):
        self.assertEqual(self.found(volume=3, last_hour=5, end_hour=100), 0)
        self.assertEqual(self.found(volume=0, last_hour=9, end_hour=100), 0)
        self.assertEqual(self.found(volume=0, last_hour=5, end_hour=6), 0)


class Jobs(unittest.TestCase):
    def test_the_balance_is_the_templates_capital(self):
        self.assertEqual((job(pbtb={"capital_usdt": 455}).balance, job().balance), (455.0, bet.DEFAULT_BALANCE))

    def test_leverage_is_limited_to_the_real_accounts_or_the_default(self):
        self.assertEqual(job({"live": {"real_money": {"leverage": 20}}}).params["max_leverage"], 20)
        self.assertEqual(job().params["max_leverage"], bet.DEFAULT_MAX_LEVERAGE)

    def test_a_current_artifact_is_one_of_the_same_run(self):
        ran = {"trading_sha": "t", "engine_version": "1", "start": bet.DEFAULT_START, "end": "2026-01-03", "starting_balance": 1000.0}
        self.assertTrue(job(artifact=ran).is_current("1"))
        self.assertFalse(job(artifact=ran).is_current("2"))
        self.assertFalse(job(artifact=ran | {"trading_sha": "u"}).is_current("1"))


class Artifacts(unittest.TestCase):
    EQUITY = [
        {"ts": START_MS + HOUR_MS, "equity": "1100", "balance": "1000", "low": "990"},
        {"ts": START_MS + 2 * HOUR_MS, "equity": "1200", "balance": "1200", "low": "550"},
    ]

    def test_the_stated_drawdown_is_the_drawn_one(self):
        rows = bet.curve_rows(self.EQUITY, START_MS // 1000, 1000.0)
        self.assertEqual([r[2] for r in rows], [1000.0, 990.0, 1100.0, 550.0, 1200.0])
        self.assertEqual([r[0] for r in rows], sorted(r[0] for r in rows))
        self.assertAlmostEqual(bet.worst_drawdown(rows), 0.5)

    def test_a_liquidated_run_states_it(self):
        equity = self.EQUITY[:1] + [{"ts": START_MS + 24 * HOUR_MS, "equity": "0", "balance": "0", "low": "0"}]
        summary = {"liquidated_at": START_MS + 24 * HOUR_MS, "multiple": 0.0, "positions_opened": 1}
        m = bet.metrics(job(), summary, equity, [], bet.curve_rows(equity, START_MS // 1000, 1000.0))
        self.assertEqual((m["gain"], m["drawdown_worst"], m["backtest_completion_ratio"]), (0.0, 1.0, 0.5))
        self.assertNotIn("adg", m)

    def test_a_wipe_out_inside_a_day_is_a_return_of_that_day(self):
        equity = [
            {"ts": START_MS + hour * HOUR_MS, "equity": value}
            for hour, value in ((24, "1100"), (48, "1200"), (53, "0"))
        ]
        sharpe, sortino = bet.daily_ratios(equity, 1000.0)
        self.assertLess(sharpe, 0)
        self.assertLess(sortino, 0)

    def test_a_renamed_template_renames_its_artifact(self):
        renamed = bet.refresh_labels({"title": "Old", "metrics": {}}, job(pbtb={"title": "New"}).template)
        self.assertEqual((renamed["title"], renamed["metrics"]), ("New", {}))

    def test_positions_are_measured_from_open_to_flat(self):
        held, profit, loss = bet.position_stats([
            fill(0, "buy", 1, 100), fill(1, "buy", 1, 90), fill(3, "sell", 1, 100), fill(5, "sell", 1, 90),
            fill(6, "sell", 1, 100, side="short"), fill(7, "buy", 1, 90, side="short"),
        ])
        self.assertEqual(held, [5.0, 1.0])
        self.assertEqual((profit, loss), (15.0, 5.0))


if __name__ == "__main__":
    unittest.main()
