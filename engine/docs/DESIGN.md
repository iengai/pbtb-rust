# Engine design

Plan, specs and the reasoning behind them: the "跟单策略规格与自研引擎方案"
doc (https://claude.ai/artifact/Ug5xepdsB4i2PwRzajXgrb).

## Layers

| Crate / package | Holds | Depends on |
|---|---|---|
| `engine-core` | market types; streaming indicators behind `Indicator`; the strategy config (`StrategyConfig`: universe, score, entry, ladder, exit, risk); `Account`; `decide()`; ports `MarketData`, `Broker` | serde only |
| `engine-backtest` | hour-by-hour simulator (a `Broker` in all but name), report | `engine-core` |
| `engine-py` | Python module `pbtb_engine_rs`: `run_backtest`, `validate_config` | the two above |
| `python/pbtb_engine` | data sources behind `HourlySource`/`MinuteSource` (own 1h store, passivbot's 1m caches, layered by priority; `fill_missing` downloads only gaps), `run_backtest` wrapper, CLI | `pbtb_engine_rs`, numpy, pandas |

Boundaries carry data, not types: configs and reports are JSON, bars are f64
rows (`[ts, open, high, low, close, turnover]`, numpy `tobytes()`). Replacing a
Python part with Rust, or a data source or exchange, means a new
implementation of one interface.

## Decision step

`decide(cfg, input) -> Plan` runs once per completed 1h bar (live: also right
after market fills). For each held position it either forces an exit (max
hold, per-symbol loss cap, trailing retrace) or emits the resting take-profit,
stop and next ladder leg. Then it ranks eligible symbols by the weighted sum
of cross-sectional percentiles of the score features, takes the top N, keeps
those passing every entry condition, and opens them by market order within the
position, daily and exposure limits. `Plan.resting` is the full desired set of
working orders.

## Backtester

Each hour `t`: decide on bars closed by `t`; market orders fill at bar `t`'s
open (taker fee, slippage); re-decide on the new account for resting orders;
match resting orders against bar `t`'s range; feed bar `t` to the indicators.
Inside a bar the adverse path comes first: adds and stops fill before a
take-profit, and a symbol that filled an adverse order does not also take
profit in that bar. A gap through a level fills at the open. Intrabar equity
with every position at its bar's adverse extreme drives the worst drawdown and
liquidation (equity <= 0 ends the run). A held symbol with no bar for
`stale_close_hours` is closed at its last price.

## Known limits

- 1h bars only: a ladder leg reached after a fill in the same bar waits for
  the next hour, and trailing exits act at hourly resolution.
- Funding payments are not modeled.
- Exchange quantity steps and minimum order sizes are not applied beyond
  `min_notional`.
