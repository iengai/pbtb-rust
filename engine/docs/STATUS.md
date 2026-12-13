# Status

Newest entry first: what changed, what was verified, next action.

## 2026-12-13 -- layered data sources, passivbot cache reuse

**Changed.** `python/pbtb_engine/data.py`: `MinuteSource`, `PassivbotCache`
(reads a passivbot checkout's v9 `caches/ohlcv/<ex>/1m` and v8
`historical_data/ohlcvs_<ex>` shards), `resample_hourly`, `MinuteToHourly`,
`LayeredSource` (first source per hour wins), `missing_hours`.
`fetch.py`: `fill_missing` downloads only the hours no source has;
`bybit_hourly`. CLI: `fill` subcommand, `--passivbot-root` on both commands.

**Verified.** 5 new Python tests. On the lab machine, passivbot's AAVE 1m
shards (2026-07-01..09, 216 h) resampled vs Bybit's own 1h klines: OHLC
within 4.3e-8 (float32), turnover ratio median 1.00006 (p5..p95
0.9997..1.0005). Lab 1h store: `strategy_lab/caches/ohlcv_1h_bybit`, 1173
USDT perps incl. 326 delisted, 2021-11-01..2026-12-13. passivbot holds 1m
for only ~20 pool coins, so the universe-wide 1h store is not a duplicate.

**Next.** 1m intrabar matching for traded symbols (from passivbot where it
has them), measured against 1h matching; long-window Passive-Income runs.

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
