# Status

Newest entry first: what changed, what was verified, next action.

## 2026-12-13 -- engine core, backtester, Python bindings

**Changed.** `engine-core` (indicators, config schema, account, `decide`,
ports), `engine-backtest` (1h simulator), `engine-py` (`pbtb_engine_rs`),
`python/pbtb_engine` (data source, runner, CLI), `configs/passive_income.json`.

**Verified.** 21 Rust tests and 2 Python tests. Passive-Income spec on the
lab's 1h cache (881 Bybit perps, 2026-07-15..12-13; backtest 08-16..12-13,
$3000): 4.5 s per run. Base spec churns (5143 positions vs the leader's 413,
0.55x); with a 24 h re-entry cooldown and 8 entries/day: 952 positions,
1.04x, max drawdown 0.13. Same coin within +-24 h of the leader's entry: 46%
(+-6 h: 7%), so entry timing does not match yet.

**Next.** Download Bybit 1h bars for every USDT perp from 2021-11 on the lab
machine; fit entry timing against the leader's entries; long-window runs at
$300/$500/$1000; GridHopper cross-check against passivbot v8.
