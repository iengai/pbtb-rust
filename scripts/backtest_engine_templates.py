#!/usr/bin/env python3
"""Backtest the self-built engine's templates and upload the results for the console.

It runs the ``pbtb<major>`` templates, which passivbot cannot, and writes the
artifact shape of ``backtest_templates.py``. The site is public and these
templates are not, so nothing goes under ``site/``: the artifacts are uploaded to ``backtests/`` in the
bot-configs bucket, which the API serves to the accounts offered each template
(``GET /api/v1/backtests``), next to the ``index.json`` of their headline rows.

Usage::

    python scripts/backtest_engine_templates.py --instruments FILE --store DIR
        --minutes DIR --funding DIR [--risk-limits FILE] [--passivbot-root DIR]
        [--only ID ...] [--start-date DATE] [--end-date DATE|now] [--force]
        [--no-sync] [--no-fill] [--no-upload] [--pbtb-bt BIN] [--profile NAME]

The stores are ``pbtb-bt``'s own (``engine/AGENTS.md`` has the commands). The
script tops them up from Bybit as each template needs, ``--passivbot-root``
backing the 1h and 1m ones, and repeats a run until every hour it matched was on
1m candles and every coin it traded had its funding fetched for the window. The
hour a coin was listed in, or delisted in without a trade, never has all 60
candles and runs on its 1h bar. A template that does not get there fails and keeps the artifact it had.
``--no-fill`` runs on what the stores hold.

A template runs from ``--start-date`` (its own ``backtest.start_date`` without
the flag, else ``DEFAULT_START``) at its ``backtest.starting_balance``, else its
``pbtb.capital_usdt``, else ``DEFAULT_BALANCE``, with the fees and the warm-up of
its ``paper`` block and at most the leverage of its ``live.real_money``, else
``DEFAULT_MAX_LEVERAGE``. It runs to ``--end-date``, else to the end its artifact was
last run to, else to ``now``, two days back. It is skipped when its artifact
carries the same strategy, engine version, window and balance. ``--force``
reruns it.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import re
import statistics
import struct
import subprocess
import sys
import time
from datetime import datetime, timezone
from functools import cached_property
from pathlib import Path

import backtest_templates as bt

ENGINE_DIR = bt.REPO_ROOT / "engine"
S3_BACKTESTS = "s3://scalable-cluster-dev-bot-configs/backtests/"
DEFAULT_CACHE_DIR = bt.REPO_ROOT / ".cache" / "backtest_engine_templates"
DEFAULT_START = "2026-01-01"
# What a paper account without a stated balance starts from, and the warm-up of a
# config without one (engine-live's envelope.rs).
DEFAULT_BALANCE = 1000.0
DEFAULT_WARMUP_HOURS = 2000
# The traders these templates copy run 20x to 25x. Without a limit a ladder can book fills in a
# crash that no exchange would have margined.
DEFAULT_MAX_LEVERAGE = 25
# The `paper` settings the backtester takes under the same name.
SIM_KEYS = ("maker_fee", "taker_fee", "slippage", "min_notional", "stale_close_hours", "maintenance_margin_rate")
# Each pass fetches the hours the one before lacked; a refined run can then hold
# through hours the coarser one did not.
MAX_PASSES = 12
# What an artifact repeats of the template's `pbtb` block.
LABELS = ("title", "title_zh", "style", "generation", "profile", "audience")
DAY_S = 86400
HOUR_MS = 3_600_000
# Trading opens within this long after an instrument's `launchTime` (GRAMUSDT: 37
# minutes), so the hour it opens in, never whole on 1m candles, is one of these.
LISTING_MS = 2 * HOUR_MS
# A row of the 1h store's arrays: ts, open, high, low, close, volume, turnover.
BAR = struct.Struct("<7d")


def engine_version() -> str:
    text = (ENGINE_DIR / "Cargo.toml").read_text(encoding="utf-8")
    return re.search(r'^version = "([^"]+)"', text, re.M).group(1)


def seconds(date: str) -> int:
    return int(datetime.fromisoformat(date).replace(tzinfo=timezone.utc).timestamp())


class Job:
    """One template and the window and balance its run uses."""

    def __init__(self, template: bt.Template, artifact: dict | None, start: str | None, end: str | None):
        config = template.config
        self.template = template
        self.name = template.name
        self.artifact = artifact
        self.strategy = config["strategy"]
        self.paper = config.get("paper") or {}
        self.start = start or template.backtest.get("start_date") or DEFAULT_START
        self.end = end or (artifact or {}).get("end") or bt.resolve_end_date("now")
        self.balance = float(
            template.backtest.get("starting_balance") or template.pbtb.get("capital_usdt") or DEFAULT_BALANCE
        )
        self.warmup_days = self.paper.get("warmup_hours", DEFAULT_WARMUP_HOURS) / 24

    @property
    def symbols(self) -> list[str]:
        """The symbols the strategy names; empty for one that trades the whole market."""
        return list((self.strategy.get("universe") or {}).get("include") or [])

    @property
    def params(self) -> dict:
        real_money = (self.template.config.get("live") or {}).get("real_money") or {}
        limit = {"max_leverage": real_money.get("leverage") or DEFAULT_MAX_LEVERAGE}
        return limit | {key: self.paper[key] for key in SIM_KEYS if key in self.paper}

    def is_current(self, version: str) -> bool:
        ran = self.artifact or {}
        wants = {
            "trading_sha": self.template.trading_sha, "engine_version": version,
            "start": self.start, "end": self.end, "starting_balance": self.balance,
        }
        return all(ran.get(key) == value for key, value in wants.items())


class Backtester:
    """``pbtb-bt`` over one set of stores."""

    def __init__(self, args: argparse.Namespace, run=subprocess.run):
        self.args, self.run = args, run
        self.market = ["--store", str(args.store), "--instruments", str(args.instruments)]
        self.passivbot = ["--passivbot-root", str(args.passivbot_root)] if args.passivbot_root else []

    @cached_property
    def launches(self) -> dict[str, int]:
        rows = json.loads(Path(self.args.instruments).read_text(encoding="utf-8"))
        rows = rows.values() if isinstance(rows, dict) else rows
        return {row["symbol"]: int(row.get("launchTime") or 0) for row in rows if "symbol" in row}

    def listing_hours(self, missing: list[dict]) -> set[tuple[str, int]]:
        """Of the hours a run lacked, each coin's first one if the coin was listed in it."""
        first: dict[str, int] = {}
        for row in missing:
            hour = int(row["hour_ms"])
            if -HOUR_MS < hour - self.launches.get(row["symbol"], 0) <= LISTING_MS:
                first[row["symbol"]] = min(hour, first.get(row["symbol"], hour))
        return set(first.items())

    def delisting_hours(self, missing: list[dict], end_ms: int) -> set[tuple[str, int]]:
        """Of the hours a run lacked, those a coin's 1h history ends on without a trade,
        a day or more before the run does."""
        found = set()
        for row in missing:
            path, hour = Path(self.args.store) / f"{row['symbol']}.npy", int(row["hour_ms"])
            if hour > end_ms - DAY_S * 1000 or not path.exists():
                continue
            ts, *_, volume, _ = BAR.unpack(path.read_bytes()[-BAR.size:])
            if int(ts) == hour and volume == 0:
                found.add((row["symbol"], hour))
        return found

    def call(self, *cmd: str, check: bool = True) -> None:
        proc = self.run([str(self.args.pbtb_bt), *cmd], capture_output=True, text=True, encoding="utf-8")
        if check and proc.returncode != 0:
            raise RuntimeError(f"pbtb-bt {cmd[0]} exited {proc.returncode}: {(proc.stderr or proc.stdout).strip()[-500:]}")

    def fill_hours(self, job: Job) -> None:
        start = datetime.fromtimestamp(seconds(job.start) - (int(job.warmup_days) + 1) * DAY_S, timezone.utc)
        only = ["--symbols", ",".join(job.symbols)] if job.symbols else []
        self.call("fill", *self.market, *self.passivbot, *only, "--start", start.date().isoformat(), "--end", job.end)

    def fill_funding(self, job: Job, symbols: set[str]) -> None:
        self.call(
            "fill-funding", "--funding", str(self.args.funding), "--instruments", str(self.args.instruments),
            "--symbols", ",".join(sorted(symbols)), "--start", job.start, "--end", job.end,
        )

    def backtest(self, job: Job, out: Path) -> tuple[Path, dict]:
        out.mkdir(parents=True, exist_ok=True)
        config = out / "strategy.json"
        config.write_text(json.dumps(job.strategy), encoding="utf-8")
        only = ["--symbols", ",".join(job.symbols)] if job.symbols else []
        risk = ["--risk-limits", str(self.args.risk_limits)] if self.args.risk_limits else []
        self.call(
            "backtest", "--config", str(config), *self.market, *self.passivbot, *only, *risk,
            "--minutes", str(self.args.minutes), "--funding", str(self.args.funding),
            "--start", job.start, "--end", job.end, "--balance", f"{job.balance:g}",
            "--warmup-days", f"{job.warmup_days:g}", "--params", json.dumps(job.params), "--out", str(out),
        )
        result = out / f"{job.balance:g}"
        return result, json.loads((result / "summary.json").read_text(encoding="utf-8"))

    def refined(self, job: Job, out: Path) -> tuple[Path, dict]:
        """The run once it matched on 1m candles and paid every coin's funding.

        A coin's listing or delisting hour is let through on its 1h bar once a download was
        tried, since a store that is only behind can lack that hour too.

        ``missing_funding`` names only the coins without any rate, so each traded
        coin is topped up over the whole window whatever it says."""
        funded = set(job.symbols)
        if self.args.fill:
            self.fill_hours(job)
            if funded:
                self.fill_funding(job, funded)
        tried = not self.args.fill
        for _ in range(MAX_PASSES):
            result, summary = self.backtest(job, out)
            missing = read_rows(result / "missing_1m.csv")
            partial = self.listing_hours(missing) | self.delisting_hours(missing, seconds(job.end) * 1000)
            lacking = len(missing) - (len(partial) if tried else 0)
            lacks = f"{lacking} hour(s) of 1m candles, funding of {summary['missing_funding']}"
            unfunded = {f["symbol"] for f in read_rows(result / "fills.csv")} - funded if self.args.fill else set()
            if not lacking and not summary["missing_funding"] and not unfunded:
                return result, summary
            if not self.args.fill:
                break
            if lacking:
                # A symbol-hour that fails to download shows in the next pass's lacks.
                self.call(
                    "fill-1m", "--minutes", str(self.args.minutes), "--instruments", str(self.args.instruments),
                    *self.passivbot, "--need", str(result / "missing_1m.csv"), check=False,
                )
                tried = True
            if unfunded:
                self.fill_funding(job, unfunded)
                funded |= unfunded
        raise RuntimeError(f"the stores lack {lacks}")


def coin_of(symbol: str) -> str:
    return symbol.removesuffix("USDT")


def read_rows(path: Path) -> list[dict]:
    with path.open(newline="", encoding="utf-8") as handle:
        return list(csv.DictReader(handle))


def curve_rows(equity: list[dict], start: int, balance: float) -> list[tuple]:
    """``(ts, balance, equity)`` rows of a run's equity.csv, the opening balance first.

    Each hour gives two: its lowest equity, at the half hour, and its close. The
    metrics' drawdown is read off these rows, so the drawn curve shows it."""
    rows = [(start, balance, balance)]
    for row in equity:
        end, held = int(row["ts"]) // 1000, float(row["balance"])
        rows.append((end - 1800, held, max(float(row["low"]), 0.0)))
        rows.append((end, held, float(row["equity"])))
    return rows


def daily_ratios(equity: list[dict], balance: float) -> tuple[float | None, float | None]:
    """Sharpe and Sortino of the daily returns, per day as the catalogue's other lines report them."""
    closes = [balance] + [float(r["equity"]) for r in equity if int(r["ts"]) // 1000 % DAY_S == 0]
    if equity and int(equity[-1]["ts"]) // 1000 % DAY_S:
        closes.append(float(equity[-1]["equity"]))
    returns = [b / a - 1 for a, b in zip(closes, closes[1:]) if a > 0]
    if len(returns) < 2:
        return None, None
    mean, deviation = statistics.fmean(returns), statistics.pstdev(returns)
    downside = statistics.fmean([min(r, 0.0) ** 2 for r in returns]) ** 0.5
    return (mean / deviation if deviation else None), (mean / downside if downside else None)


def position_stats(fills: list[dict]) -> tuple[list[float], float, float]:
    """The hours each closed position was held, and the profits and the losses its fills realized."""
    held, profit, loss = [], 0.0, 0.0
    book: dict[str, tuple[float, float, int]] = {}
    for fill in fills:
        qty, price, ts = float(fill["qty"]), float(fill["price"]), int(fill["ts"])
        size, average, opened = book.get(fill["symbol"], (0.0, 0.0, ts))
        if fill["order_side"] == ("buy" if fill["side"] == "long" else "sell"):
            book[fill["symbol"]] = (size + qty, (size * average + qty * price) / (size + qty), opened)
            continue
        pnl = (price - average) * qty * (1 if fill["side"] == "long" else -1)
        profit, loss = profit + max(pnl, 0.0), loss - min(pnl, 0.0)
        if size - qty > size * 1e-9:
            book[fill["symbol"]] = (size - qty, average, opened)
        else:
            held.append((ts - opened) / 3_600_000)
            book.pop(fill["symbol"], None)
    return held, profit, loss


def worst_drawdown(rows: list[tuple]) -> float:
    peak, worst = 0.0, 0.0
    for _, _, equity in rows:
        peak = max(peak, equity)
        worst = max(worst, 1 - equity / peak)
    return worst


def metrics(job: Job, summary: dict, equity: list[dict], fills: list[dict], curve: list[tuple]) -> dict:
    start, end = seconds(job.start), seconds(job.end)
    days = (end - start) / DAY_S
    sharpe, sortino = daily_ratios(equity, job.balance)
    held, profit, loss = position_stats(fills)
    liquidated = summary["liquidated_at"]
    gain = summary["multiple"]
    values = {
        "gain": gain,
        "adg": gain ** (1 / days) - 1 if gain > 0 else None,
        "drawdown_worst": worst_drawdown(curve),
        "sharpe_ratio": sharpe,
        "sortino_ratio": sortino,
        "loss_profit_ratio": loss / profit if profit else None,
        "positions_held_per_day": summary["positions_opened"] / days,
        "position_held_hours_mean": statistics.fmean(held) if held else None,
        "backtest_completion_ratio": (liquidated / 1000 - start) / (end - start) if liquidated else 1.0,
    }
    return {key: value for key, value in values.items() if value is not None}


def position_class(job: Job) -> str | None:
    """``single`` or ``multi``, by the rule of ``backtest_templates.position_class``."""
    limit = (job.strategy.get("risk") or {}).get("max_positions")
    counts = [n for n in (limit, len(job.symbols)) if n]
    return ("multi" if min(counts) >= 2 else "single") if counts else None


def build_artifact(job: Job, result: Path, summary: dict, version: str) -> dict:
    equity, fills = read_rows(result / "equity.csv"), read_rows(result / "fills.csv")
    curve = curve_rows(equity, seconds(job.start), job.balance)
    traded = bt.coin_shares([coin_of(fill["symbol"]) for fill in fills])
    # As on the public artifacts, no description and no strategy parameter.
    return {
        "name": job.name,
        **{key: job.template.pbtb.get(key) for key in LABELS},
        "positions": position_class(job),
        "engine": job.template.engine,
        "engine_version": version,
        "exchange": job.template.exchange or "bybit",
        # A strategy over the whole market names no coins; the page lists those it traded.
        "coins": [coin_of(s) for s in job.symbols] or sorted(row["coin"] for row in traded),
        "start": job.start,
        "end": job.end,
        "starting_balance": job.balance,
        "candle_minutes": 1,
        "strategies": job.template.strategies or [],
        "metrics": metrics(job, summary, equity, fills, curve),
        "traded": traded,
        "points": bt.index_points(curve),
        "source_sha": job.template.source_sha,
        "trading_sha": job.template.trading_sha,
        "params_sha": bt.params_sha(job.template.config),
        "generated_at": int(time.time()),
    }


def refresh_labels(artifact: dict, template: bt.Template) -> dict:
    """The artifact under the template's current titles and tags, which take no rerun."""
    return artifact | {key: template.pbtb.get(key) for key in LABELS}


def read_artifact(path: Path) -> dict | None:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def s3_sync(source: str, target: str, profile: str | None, run=subprocess.run) -> None:
    env = dict(os.environ, AWS_PROFILE=profile) if profile else None
    print(f"syncing {source} -> {target}")
    run(["aws", "s3", "sync", source, target, "--exclude", "*", "--include", "*.json"], check=True, env=env)


def parse_args(argv=None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--only", nargs="+", metavar="ID", help="template ids to process")
    parser.add_argument("--start-date", metavar="DATE", help="run every template from this date")
    parser.add_argument("--end-date", metavar="DATE", help="run every template to this date (YYYY-MM-DD, or `now`)")
    parser.add_argument("--force", action="store_true", help="rerun templates whose artifact is current")
    parser.add_argument("--no-sync", dest="sync", action="store_false", help="use the cached templates and artifacts as-is")
    parser.add_argument("--no-fill", dest="fill", action="store_false", help="download nothing: run on what the stores hold")
    parser.add_argument("--no-upload", dest="upload", action="store_false", help="leave the artifacts in the cache directory")
    parser.add_argument("--store", type=Path, required=True, help="the engine's 1h store")
    parser.add_argument("--minutes", type=Path, required=True, help="the engine's 1m store")
    parser.add_argument("--funding", type=Path, required=True, help="the engine's funding store")
    parser.add_argument("--instruments", type=Path, required=True, help="Bybit instruments-info rows")
    parser.add_argument("--risk-limits", type=Path, help="Bybit risk-limit rows; 1%% maintenance margin without them")
    parser.add_argument("--passivbot-root", type=Path, help="a passivbot checkout whose caches back the stores")
    parser.add_argument("--pbtb-bt", type=Path, help="the pbtb-bt binary (default: engine/target/release)")
    parser.add_argument("--profile", default=os.environ.get("AWS_PROFILE", "dev"), help="AWS profile for S3")
    parser.add_argument("--cache-dir", type=Path, default=DEFAULT_CACHE_DIR, help="templates, runs and artifacts")
    args = parser.parse_args(argv)
    if args.pbtb_bt is None:
        args.pbtb_bt = ENGINE_DIR / "target" / "release" / ("pbtb-bt.exe" if os.name == "nt" else "pbtb-bt")
    return args


def main(argv=None) -> int:
    args = parse_args(argv)
    cache_dir: Path = args.cache_dir.resolve()
    templates_dir, artifacts_dir = cache_dir / "templates", cache_dir / "artifacts"
    artifacts_dir.mkdir(parents=True, exist_ok=True)
    if args.sync:
        bt.sync_templates(templates_dir, args.profile)
        s3_sync(S3_BACKTESTS, str(artifacts_dir), args.profile)

    templates = [t for t in bt.load_templates(templates_dir) if (t.engine or "").startswith("pbtb")]
    if args.only:
        unknown = set(args.only) - {t.name for t in templates}
        if unknown:
            print(f"no self-built engine template: {', '.join(sorted(unknown))}", file=sys.stderr)
            return 2
        templates = [t for t in templates if t.name in args.only]

    version = engine_version()
    backtester = Backtester(args)
    end = bt.resolve_end_date(args.end_date)
    failed = 0
    for template in templates:
        path = artifacts_dir / f"{template.name}.json"
        job = Job(template, read_artifact(path), args.start_date, end)
        if not args.force and job.is_current(version):
            bt.write_json(path, refresh_labels(job.artifact, template))
            print(f"[skip] {job.name} artifact is current")
            continue
        started = time.time()
        try:
            result, summary = backtester.refined(job, cache_dir / "runs" / job.name)
            artifact = build_artifact(job, result, summary, version)
            bt.write_json(path, artifact)
            m = artifact["metrics"]
            status = f"{job.start}..{job.end} from {job.balance:g}: x{m['gain']:.3f}, drawdown {m['drawdown_worst']:.1%}"
        except Exception as exc:  # a failed template must not abort the run
            failed += 1
            status = f"failed: {exc}"
        print(f"[{'FAIL' if status.startswith('failed') else 'ok'}] {job.name} {time.time() - started:.0f}s {status}", flush=True)

    bt.write_index(artifacts_dir)
    if args.upload:
        s3_sync(str(artifacts_dir), S3_BACKTESTS, args.profile)
    else:
        print(f"not uploaded; artifacts in {artifacts_dir}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
