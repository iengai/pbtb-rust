"""``python -m pbtb_engine backtest --config C --npy-dir D [--instruments J] --start S --end E --balance B --out O``"""

from __future__ import annotations

import argparse
import json
import os

from .backtest import run_backtest
from .data import NpyDirSource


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
    a = ap.parse_args(argv)
    src = NpyDirSource(a.npy_dir, a.instruments)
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


if __name__ == "__main__":
    raise SystemExit(main())
