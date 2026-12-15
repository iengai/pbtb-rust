# Factor lab tools (`pbtb-lab`)

`crates/engine-lab` holds Rust tools for the factor research program. The
methodology doc, specs and results live in the factor lab
(`factor_lab/` in the project files, `strategy_lab/research/factor_lab/`
on the owner PC). Nothing here trades or feeds `decide()`.

## `pbtb-lab labels`

Writes the TM-lite label panel. The spec is `factor_lab/specs/tm_lite_v1.md`.

- **TM-lite.** A single-coin, long-only approximation of passivbot v9's
  `trailing_martingale` on 1h bars, using a frozen config's `bot.long`
  (4101).
  - Orders come from the state at the close of bar k and fill in bar k+1.
    A limit fills when the bar trades 5 bp through it.
  - Adverse first: an entry fill blocks a close in the same bar.
  - The trailing bundle is upstream's, and it resets on a fill bar.
  - `lr1m` is approximated as kappa × the short-span 1h log range.
  - HSL closes at the next open.
- **Gaps.** Hours missing from the store become flat bars at the previous
  close with no turnover, so 168 bars are always 7 days.
- **Coverage.** One row per (day, coin) where the bar at 00:00 UTC exists
  with at least 720 bars of history.
- **Labels.** The labels of a row use the 168 bars from that day
  (`--horizon-bars` sets another horizon, e.g. 672 = 28 days; the default
  `--end` leaves a full horizon after the last start day). There are
  two variants:
  - gated: the first entry rests at the EMA band;
  - `_f`: the first entry is forced at the open.

  The label columns are `L1_stuck`, `L1_sev`, `L2_pnl`, `L3_tip`, `L4_mae`,
  entry/close counts, `r_max`, `r_end` and `hsl_hit`.
- **Pool, bear flag and split.**
  - `in_pool`: top 200 by 30-day turnover among coins listed for at least
    30 days.
  - `bear`: BTC below its 200-day SMA and down over 90 days, in runs of at
    least 30 days. The flag looks ahead, so it is an evaluation stratum only.
  - `split`: discovery, confirm, quasi-vault or vault, with a purge one label
    horizon long (7 days by default; `purge_days` in `meta.json`) before
    each boundary.
- **Validity.** A window that runs past the end of the data is `valid =
  false`. A window that runs past a delisting is closed at the last bar and
  flagged `truncated`.
- **Output.** `year=YYYY.parquet` files plus `meta.json`.

```
pbtb-lab labels --store <1h store> --instruments <instruments.json> \
    --config <passivbot v9 config> --btc-warmup <date,close csv> \
    --code-sha $(git rev-parse --short HEAD) --out <dir>
```

The labels count as research labels only once they pass the calibration
against a 1m passivbot reference in the spec (rank correlation, stuck
agreement).

## `pbtb-lab factors`

Writes the batch-1 coin factors F01..F37 of the factor lab's
`prereg/batch1.md` (F38..F40 are lagged labels and are joined from the label
panel in the analysis).

- `T` is the bar closing at `t` 00:00 UTC; nothing after it is read.
- Only bars the store holds count. `r_k` exists only when bars `k` and
  `k-1` both do. A window with fewer than 95% of its items is NaN, and so is
  any division by zero or log of a non-positive number. NaN is never imputed.
- One row per (day, coin) whose dense series has at least 720 bars up to
  `T`; pool, validity and split come from the label panel by join. Factors
  that need `c_T` are NaN when bar `T` is not stored.
- BETA factors regress on BTCUSDT from the same store and are NaN for
  BTCUSDT itself. `ema_gap` uses the labeler's entry EMAs of `--config`.
- Output: `year=YYYY.parquet` (date, symbol, one f64 column per factor) and
  `meta.json`.

```
pbtb-lab factors --store <1h store> --instruments <instruments.json> \
    --config <passivbot v9 config> --code-sha $(git rev-parse --short HEAD) --out <dir>
```

### `--set batch3`

Writes the 40 Alpha158 features of `prereg/batch3.md` (Qlib definitions) on
daily bars. The daily bar of UTC day `j` needs at least 22 stored hours:
O = open of the first stored hour, H/L = max/min, C = close of the last
stored hour, V = summed base volume. The value for day `t` uses days up to
`t - 1`; a factor is NaN when any daily bar of its window (plus the day
before, for the C1/V1 terms) is missing or the result is not finite. IMAX /
IMIN are `(d - a) / d` with `a` the first position (oldest = 0) of the
extreme. One row per (day, coin) whose day `t - 1` lies in the coin's daily
range; `--config` is not needed.

```
pbtb-lab factors --set batch3 --store <1h store> --instruments <instruments.json> \
    --code-sha $(git rev-parse --short HEAD) --out <dir>
```

### `--set batch4`

Writes the 18 derivatives-state columns of `prereg/batch4.md` from Binance
USDT-M public files plus the coin's own past label. `--binance <dir>` holds
one tidy parquet per (dataset, Binance symbol) under
`{premium,klines,funding,metrics}/<SYMBOL>.parquet`; `--binance-map` is a
JSON object Bybit symbol -> Binance symbol; `--labels` is the label panel.

- A row belongs to the UTC day of its own timestamp; duplicate timestamps
  keep the last row. Day `t` reads rows stamped before `t` 00:00 only.
- A premium or klines day needs >= 22 hourly bars (flow also needs positive
  quote volume and trade count); a funding day needs >= 2 settlements; a
  metrics day needs >= 144 finite positive 5-minute rows and uses their
  median. Windows of 3/7/30/90 days need 3/6/26/78 valid days.
- Identity guard: when |ln(C_binance / C_bybit)| of day `t - 1` exceeds
  0.03 the coin's Binance columns are NaN that day. Unmapped coins are NaN
  in every Binance column.
- `ownl2_84` is the mean valid L2 over start days `t - 90 ..= t - 7` with at
  least 42 of them.
- `meta.json` records the map's sha256.
- Batch 4 and batch 5 stop with an error when the label panel's
  `horizon_bars` exceeds 168: the own-label columns read start days up to
  `t - 7`, so a longer label would end after `t`.

```
pbtb-lab factors --set batch4 --store <1h store> --instruments <instruments.json> \
    --binance <dir> --binance-map <map.json> --labels <label panel> \
    --code-sha $(git rev-parse --short HEAD) --out <dir>
```

### `--set batch5`

Writes the coin's own past stuck rate of `prereg/batch5.md` on the batch-4
row set (every day whose day `t - 1` lies in the coin's daily range).
`--labels` is the 7-day label panel; rows with `valid` count whatever their
pool status.

- `own_stuck_28`: mean `L1_stuck` over start days `t - 34 ..= t - 7`, at
  least 14 of them, else NaN.
- `own_stuck_84`: the same over `t - 90 ..= t - 7`, at least 42.

```
pbtb-lab factors --set batch5 --store <1h store> --instruments <instruments.json> \
    --labels <label panel> --code-sha $(git rev-parse --short HEAD) --out <dir>
```
