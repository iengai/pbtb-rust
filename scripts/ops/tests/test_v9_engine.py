"""A v9 template runs on the v9 checkout and yields the artifact a v8 one does.

    python -m unittest scripts/ops/tests/test_v9_engine.py
"""
from __future__ import annotations

import gzip
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import backtest_templates as bt  # noqa: E402

COINS = ["BTC", "ETH", "XRP"]


def v9_config(**long_risk) -> dict:
    risk = {"max_positions": 3, "total_wallet_exposure_limit_ratio": 1.0, **long_risk}
    return {
        "config_version": "v9.0.0",
        "pbtb": {"title": "Nine", "exchange": "bybit"},
        "lab": {"generation": 1},
        "backtest": {"start_date": "2024-03-15", "end_date": "now", "exchanges": ["bybit"], "starting_balance": 1000},
        "bot": {
            "long": {"enabled": True, "risk": risk, "universe": {"approved_coins": COINS}},
            "short": {"enabled": False, "risk": {"max_positions": 5, "total_wallet_exposure_limit_ratio": 0.0},
                      "universe": {"approved_coins": COINS}},
        },
        "live": {},
    }


def write_run(path: Path, analysis: dict, equities: list[float]) -> Path:
    (path / "analysis.json").write_text(json.dumps(analysis), encoding="utf-8")
    # v9's layout: the curve under reports/, its first minute before the wallet is sampled.
    (path / "reports").mkdir()
    with gzip.open(path / "reports" / "balance_and_equity.csv.gz", "wt", encoding="utf-8") as fh:
        fh.write("timestamp,usd_total_balance,usd_total_equity\n")
        fh.write(f"2024-03-14 23:59:00,,{equities[0]}\n")
        for i, equity in enumerate(equities):
            fh.write(f"2024-03-{15 + i:02d} 00:00:00,{equity},{equity}\n")
    return path


class V9Template(unittest.TestCase):
    def test_the_coins_and_the_position_class_come_from_the_v9_universe_and_risk(self):
        config = v9_config()
        self.assertEqual(bt.universe_coins(config), {"long": COINS, "short": COINS})
        self.assertEqual(bt.position_class(config), "multi")
        self.assertEqual(bt.position_class(v9_config(max_positions=1)), "single")
        self.assertIsNone(bt.position_class(v9_config(total_wallet_exposure_limit_ratio=0.0)))
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "tpl-nine.json"
            path.write_text(json.dumps(config), encoding="utf-8")
            template = bt.Template(path)
        self.assertEqual(template.engine, "v9")
        self.assertEqual(template.coins, COINS)

    def test_a_side_inherits_from_bot_global_and_is_off_unless_enabled(self):
        # The layout of passivbot v9.0.0's own examples: the shared values under bot.global.
        config = {
            "config_version": "v9.0.0",
            "bot": {
                "global": {"risk": {"max_positions": 10, "total_wallet_exposure_limit_ratio": 1.5},
                           "universe": {"approved_coins": COINS}},
                "long": {"enabled": True},
                "short": {"risk": {"total_wallet_exposure_limit_ratio": 1.0}},
            },
        }
        self.assertEqual(bt.universe_coins(config), {"long": COINS, "short": COINS})
        self.assertEqual(bt.position_class(config), "multi")
        config["bot"]["long"]["risk"] = {"max_positions": 1}
        self.assertEqual(bt.position_class(config), "single", "a side's own value wins over bot.global's")
        config["bot"]["long"] = {}
        self.assertIsNone(bt.position_class(config), "no side enabled: v9 defaults `enabled` to off")

    def test_a_v9_run_reads_the_v9_metric_names_and_its_gain_off_the_curve(self):
        analysis = {
            "drawdown_max_fraction_strategy_equity": 0.27,
            "sharpe_ratio_strategy_equity": 0.08 * 365.25 ** 0.5,
            "backtest_completion_fraction": 1.0,
        }
        with tempfile.TemporaryDirectory() as root:
            metrics = bt.run_metrics(write_run(Path(root), analysis, [1000.0, 900.0, 2500.0]))
        self.assertEqual(metrics["gain"], 2.5)
        self.assertEqual(metrics["drawdown_worst"], 0.27)
        self.assertAlmostEqual(metrics["sharpe_ratio"], 0.08)
        self.assertEqual(metrics["backtest_completion_ratio"], 1.0)
        self.assertIsNone(metrics["adg"])

    def test_the_curve_starts_at_the_first_row_before_any_fill(self):
        with tempfile.TemporaryDirectory() as root:
            run = write_run(Path(root), {}, [1000.0, 2000.0])
            rows = bt.read_equity_rows(run)
            points = bt.load_points(run)
        self.assertEqual(rows[0][1:], (1000.0, 1000.0), "a blank balance before the first fill is the equity")
        self.assertEqual(points[0]["ts"], rows[0][0])
        self.assertEqual(points[-1]["balance"], 200.0)

    def test_an_engine_that_reports_a_gain_keeps_it(self):
        with tempfile.TemporaryDirectory() as root:
            metrics = bt.run_metrics(write_run(Path(root), {"gain_usd": 3.0}, [1000.0, 2000.0]))
        self.assertEqual(metrics["gain"], 3.0)

    def test_a_v9_run_leaves_our_blocks_out_and_asks_for_the_equity_csv(self):
        seen = {}

        def fake_invoke(python, pb_dir, config_path, log, timeout, engine="v8"):
            seen["config"] = json.loads(config_path.read_text(encoding="utf-8"))
            seen["engine"] = engine
            result = config_path.parent / "bybit" / "2026-12-10T00_00_00"
            result.mkdir(parents=True)
            (result / "analysis.json").write_text("{}", encoding="utf-8")
            return 0

        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            path = root / "tpl-nine.json"
            path.write_text(json.dumps(v9_config()), encoding="utf-8")
            template = bt.Template(path, end_date="2026-12-07")
            pb_dir = root / "pb-v900"
            python = bt.venv_python(pb_dir)
            python.parent.mkdir(parents=True)
            python.write_text("", encoding="utf-8")
            with mock.patch.object(bt, "invoke_backtest", fake_invoke):
                bt.run_backtest(template, pb_dir, root / "cache", 60)
        self.assertEqual(seen["engine"], "v9")
        self.assertNotIn("pbtb", seen["config"])
        self.assertNotIn("lab", seen["config"])
        self.assertEqual(seen["config"]["backtest"]["end_date"], "2026-12-07")

    def test_the_v9_command_has_no_plotting_flag_and_writes_the_equity_csv(self):
        calls = []

        def fake_run(cmd, **kwargs):
            calls.append(cmd)
            return mock.Mock(returncode=0)

        with tempfile.TemporaryDirectory() as root, open(Path(root) / "log", "wb") as log:
            with mock.patch.object(bt.subprocess, "run", fake_run):
                bt.invoke_backtest(Path("py"), Path(root), Path("c.json"), log, 60, "v9")
                bt.invoke_backtest(Path("py"), Path(root), Path("c.json"), log, 60, "v8")
        v9, v8 = calls
        self.assertIn("--equity-csv", v9)
        self.assertEqual(v9[v9.index("--plots") + 1], "none")
        self.assertNotIn("--disable_plotting", v9)
        self.assertIn("--disable_plotting", v8)
        self.assertNotIn("--equity-csv", v8)


if __name__ == "__main__":
    unittest.main()
