"""CLI.

``python -m pbtb_engine backtest --config C --npy-dir D [--instruments J] [--passivbot-root R] --start S --end E --balance B --out O``
``python -m pbtb_engine fill --npy-dir D --instruments J [--passivbot-root R] [--symbols A,B] --start S --end E``

``--passivbot-root`` layers a passivbot checkout's 1m caches under the engine's
own 1h store: hours the store lacks are read from passivbot, and ``fill``
downloads only hours neither has.
"""

from __future__ import annotations

import argparse
import json
import os

from .backtest import _ms, run_backtest
from .data import LayeredSource, MinuteToHourly, NpyDirSource, PassivbotCache
from .fetch import fill_missing


def _source(a) -> tuple[NpyDirSource, LayeredSource | NpyDirSource]:
    store = NpyDirSource(a.npy_dir, a.instruments)
    if not a.passivbot_root:
        return store, store
    return store, LayeredSource(store, MinuteToHourly(PassivbotCache(a.passivbot_root)))


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="pbtb_engine")
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("backtest")
    b.add_argument("--config", required=True)
    b.add_argument("--npy-dir", required=True)
    b.add_argument("--instruments")
    b.add_argument("--start", required=True)
    b.add_argument("--end", required=True)
    b.add_argument("--balance", type=float, default=1000.0)
    b.add_argument("--warmup-days", type=float, default=45.0)
    b.add_argument("--slippage", type=float, default=0.0)
    b.add_argument("--min-notional", type=float, default=0.0)
    b.add_argument("--out")
    b.add_argument("--passivbot-root")
    f = sub.add_parser("fill")
    f.add_argument("--npy-dir", required=True)
    f.add_argument("--instruments", required=True)
    f.add_argument("--passivbot-root")
    f.add_argument("--symbols", help="comma-separated; default: every USDT linear perp in --instruments")
    f.add_argument("--start", required=True)
    f.add_argument("--end", required=True)
    a = ap.parse_args(argv)
    if a.cmd == "fill":
        return _fill(a)
    _, src = _source(a)
    r = run_backtest(
        a.config, src, a.start, a.end, a.balance, warmup_days=a.warmup_days, slippage=a.slippage, min_notional=a.min_notional
    )
    print(json.dumps(r.summary, indent=2))
    if a.out:
        os.makedirs(a.out, exist_ok=True)
        with open(os.path.join(a.out, "summary.json"), "w", encoding="utf-8") as f:
            json.dump(r.summary, f, indent=2)
        r.equity.to_csv(os.path.join(a.out, "equity.csv"))
        r.fills.to_csv(os.path.join(a.out, "fills.csv"), index=False)
    return 0


def _fill(a) -> int:
    store, have = _source(a)
    with open(a.instruments, encoding="utf-8") as fh:
        meta = json.load(fh)
    rows = meta if isinstance(meta, list) else list(meta.values())
    launch = {m["symbol"]: int(m.get("launchTime") or 0) for m in rows}
    if a.symbols:
        symbols = a.symbols.split(",")
    else:
        symbols = sorted(
            m["symbol"] for m in rows if m.get("contractType") == "LinearPerpetual" and m.get("quoteCoin") == "USDT"
        )
    start, end = _ms(a.start), _ms(a.end)
    for s in symbols:
        n = fill_missing(store, have, s, start, end, listed_ms=launch.get(s, 0))
        print(f"{s}: +{n}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
