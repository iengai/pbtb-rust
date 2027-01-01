# Engine design

The reasoning behind the engine's layers, matching and limits.

## Layers

The platform's layers: domain, usecase and ports (the interfaces) inside
`engine-core`; infra and interface as crates around it; the rules and their automatic checks are in
`AGENTS.md`.

| Crate / package | Holds | Depends on |
|---|---|---|
| `engine-core` | `domain/` (market types; streaming indicators behind `Indicator`; `StrategyConfig`: universe, score, entry, ladder, exit, risk; `Account`; orders and `Plan`), `usecase/` (`decide()`; `match_bar()`, the one matching model for every candle size), `ports` (`MarketData`, `Broker`, `HourlySource`, `MinuteSource`, `IntrabarSource`, `PortError`) | serde, serde_json, thiserror |
| `engine-backtest` | hour-by-hour simulator (a `Broker` in all but name), report; with an `IntrabarSource`, held symbols are matched minute by minute | `engine-core` |
| `engine-data` | historical bars behind `HourlySource`/`MinuteSource`: the engine's own 1h store (`NpyDir`), passivbot's 1m caches (`PassivbotCache`, v9 and v8 layouts, mapped from the exchange's instrument list), `Layered` (first source per hour wins), `fill_missing` (downloads only hours no source has, never the open hour); `MinuteStore` (1m blocks of the symbol-hours a backtest needed) and `fill_minutes` (passivbot first, then Bybit); `load_bars` and `parse_time` for the binaries | `engine-core`, ureq |
| `engine-cli` | binary `pbtb-bt`: `backtest` (several balances in parallel; writes summary.json, equity.csv (hourly close, balance and adverse extreme), fills.csv, missing_1m.csv), `fill` and `fill-1m` | all of the above |
| `engine-bc` | binary `pbtb-bc`: `serve` (resident JSONL scorer of trade-by-trade overlap with a leader, stage by stage, over replayed backtests; `docs/BC_SCORER.md`) and `segments` (the leader's strategy breakpoints) | all of the above |
| `engine-recorder` | binary `pbtb-rec`: records live-only market data (Bybit liquidations, tickers, instruments and order book depth; Hyperliquid asset contexts, leaderboard and its top accounts' positions) as gzip JSON lines in S3; one ECS service task (`terraform/envs/dev/market-recorder.tf`) | no engine crate |

Boundaries carry data, not types: configs are JSON, results are JSON and
CSV. Replacing a data source or an exchange means a new implementation of
one interface.

## Language

Rust by default, chosen by overall efficiency (owner, 2026-12-13): the live
core, the simulator, data loading and downloading, and the command line are
Rust. Python is used only where it alone does the job well, such as ad-hoc
pandas analysis of `pbtb-bt` outputs, and lives outside this workspace.

## Decision step

`decide(cfg, input) -> Plan` runs once per completed 1h bar (live: also right
after market fills); with `--minutes` and in paper also at every 1m close,
where held symbols take their exits and, with `entry.every_minute`, the
`universe.include` symbols may open. A symbol with an entry pullback opens
when the minute crosses the pullback level from the range's extreme, at that
level, like a trailing entry resting on the exchange (`pullback_trigger`); a
minute that set the extreme itself or opened past the level opens only at its
close, if the close is past the level.

Rules on `intraday.bar_minutes` bars read completed bars, whose closes and
highs the account keeps from the 1m candles already walked
(`Account.observe_bar`); a rule with a bar missing has no value, and paper
loads the missing bars before it matches. They need `entry.every_minute`:

- `entry.band`: a flat symbol opens where the minute reaches a level at a
  fraction from an average, as a limit resting there would: maker at the
  level, or at the market when the candle opened past it. The level in force
  during a minute reads the bars completed when the minute opened. A
  position closed inside the minute reopens only by its close. When more
  symbols reach their band than there are slots, the score ranks them.
- `entry.cadence_minutes`: positions open only at minutes divisible by it.
- `exit.timed`: the closing limit by the age since the last opening or add
  fill and by the number of fills: another take-profit, or an average's
  level. Ages are read at multiples of `exit.timed_step_minutes`, and the
  resting orders of the symbol are replaced there and at each intraday bar.
- `entry.signals` (per symbol `entry_signals`): a flat symbol opens at the
  market at the close of a bar on which every signal is within its bounds:
  a return, a z-score (Bollinger), Wilder's RSI, or the distance from a
  recent high (`domain/signals.rs`). RSI reads a fixed run of bars, so its
  value does not depend on when the run started.
- `entry.min_gap_minutes`: one position opens at a time, on any symbol, and
  the next that long after it. `entry.sell_off_pause`: none opens for a
  while after every included symbol fell together.
- `exit.signal`: a market close at the close of a bar on which its signals
  hold and that close is at its minimum profit or better.
- `symbols.<SYM>.leg_distances`: one distance per add, not on a `first_fill`
  grid.

`exit.trailing` is checked at every 1m close, or with `step_minutes` and
`offset_minutes` only at those minutes, and closes at `min_profit` or better.
`threshold_on_close` reads the threshold on the best 1m close since the last
opening or add fill, not on the best price, and `recent_high` lets the exit
close only while one of the last intraday bars since that fill reached a given
run above the average (`Trailing` in `domain/strategy.rs`).

Paper's hourly step may run minutes after its hour, so in paper and backtest
alike symbols with a band, a cadence or entry signals open only in the minute
step.

`symbols.<SYM>.initial` replaces `ladder.initial` for that symbol, in the
same form; its adds scale from that first fill. `balance_fraction` sizes a
first fill from the realised balance, without open profit or loss.

`entry.spike` opens no position at a scan. The trader takes a
snapshot of every listed USDT perpetual's last price every `check_seconds`
(`SpikeWatch`, `domain/spike.rs`); a symbol whose price stands `rise` above
its window's low over the last `window_seconds` (its snapshots, plus
completed one-minute bars under `minute_lows_above`) jumps, once until a
snapshot below that level. A jump on a flat symbol that passes the spike's
rules (24h change from the ticker; distance below the all-time high, the
higher of the bot's `symbol_table.json` and the highest snapshot seen; the
table's circulating ratio, `circ_ratio` or `circ_fd` by `circulating`; with
`copy_trading_only` copy trading open both ways, with `crypto_only` a crypto
asset; with `min_turnover_14d` a median daily turnover over 14 days of at
least that many USDT in the turnover table; with `max_runup` a price under `limit` above the symbol's low over
the `days` before the trigger's minute, from hour bars read at the start
plus the snapshots and minute bars since (`RunupLows`); with
`squeeze_guard` a price not `max_index_discount` or more under the index
price its `index` names (`before_minute`, the default: last seen before the
trigger's minute; `snapshot`: of the trigger's own snapshot) while, with `min_oi_rise_30m`,
the open interest at the trigger's 5-minute boundary rose that much over
30 minutes (`SqueezeMarks`, from the same tickers; an open-interest
boundary the bot did not see is read from the exchange's 5-minute history
before the trigger comes due, and the guard judges the trigger again
then, on the discount read at the trigger; a value still missing passes); with
`max_oi_rise_240m` an open interest at that boundary less than that fraction
above the one 240 minutes before it (judged after every other rule and
refused as `oi_buildup`; a boundary the bot did not see is read and the
trigger judged again in the same way, and a rise still missing passes); any
other missing fact fails) and is not within `loss_cooldown_hours` of a
losing close on that symbol (`Account.last_loss_exit_ms`)
opens at the market at the first snapshot `delay_seconds` after its
`check_seconds` mark (a snapshot answers some ms past it; on a real
account, after the pass that saw it), at that
snapshot's price as taker (on paper; a real account sends a market order;
`spike_entries`, within the position and exposure
limits), and its resting orders are placed at once. Each jump is written
to `engine_spikes/` with its prices, 24h change, the symbol table's `ath` and
circulating ratios, the coin's turnover and the turnover table's day (also without
`min_turnover_14d`), the index discounts and open-interest rises (also
without `squeeze_guard`; with one, also its verdict in `squeeze_flagged` and
its `index` in `squeeze_index`; `oi_rise_5m_now`, from the bot's own snapshots about
5 minutes apart, is only logged), and why it was refused; each jump that came due, with
whether it opened; and, on paper, once per position per run, the first snapshot at which a
held symbol reached its resting stop (`stop`, with the trigger) or its
`max_hold_hours` (`time_limit`). All carry the ticker's best bid and ask.

The backtest has no snapshots: its jumps come from a trigger file
(`BacktestData::triggers`, `pbtb-bt fp-run --triggers`,
`docs/FIRST_PASSAGE.md` section 9). Each row is judged at the start of its
minute with the same `refusal`, the row's price standing for the highest
snapshot and the run-up low taken from the backtest's own 1h bars and the
trigger hour's 1m candles; a held or pending symbol is skipped. A config
with `squeeze_guard`, `max_oi_rise_240m` or `min_turnover_14d` is refused: a
trigger file has no index prices, open interest or turnover. A row that
passes opens in the minute of its `due_ts`, after that minute's
liquidation test and take-profits, through `spike_entries` at the row's
`due_price` as taker with slippage and the first-leg jitter keyed by the
trigger's time; its resting orders are placed at its `due_price` and rest
from the next minute. The
run-up is not judged again at the due time, since the backtest's bars are
complete when the trigger is judged. In an hour without a minute walk the
hour's triggers are judged with the account at the hour's start; there,
and for a symbol without the hour's 1m candles, entries open after the
hour's liquidation test, with resting orders from the next hour.

`exit.scale_out` closes a position in `parts` equal limits at `step`,
`2 x step`, ... in favour of the average, each for its share of what is held
then, the last for the rest; with `readd`, a limit at `readd` against the
average re-opens everything those parts closed, and that add restarts the
parts from the new average (`Position.reductions`, `Position.reduced_qty`).
One part rests at a time; with `rest_all` every part still to come does, each
sized as if the ones before it had filled, so a fill leaves the later ones as
they rest and a re-add replaces them all. Backtest and paper fill the same
either way; live, the choice is between a fill in a dip shorter than a pass
(`rest_all`) and a better price in a fall that goes on past the levels.

For each held position it either forces an exit (max
hold, per-symbol loss cap, trailing retrace, signal exit) or emits the resting take-profit
(or the scale-out part or parts and the re-add), stop and next ladder leg. Then it ranks eligible symbols by the weighted sum
of cross-sectional percentiles of the score features (with no score terms, in
the order of `universe.include`), takes the top N, keeps
those passing every entry condition, and opens them (by market order, or at the
band level already reached) within the
position, daily and exposure limits. `Plan.resting` is the full desired set of
working orders.

New entries also wait while any `entry.market_gates` condition fails: a
feature of one reference symbol (for example BTCUSDT's daily EMA deviation)
within bounds, or the share of priced symbols with a feature above a level
(breadth) within bounds. Held positions keep their exits and adds.

Entries, and adds in `add_mode: scan`, happen only in scan hours: hours in
`entry.hours_utc` (all when empty) that are also drawn sessions when
`entry.sessions` is set. A session is a per-hour draw from a hash of the seed
and the hour, so backtest and paper agree for one seed and a Monte Carlo over
seeds (`pbtb-bt backtest --seeds`) shows how much a result depends on when
the scans happened. A scan add is a market order when price is at or past
the leg's trigger; a resting add is a limit at the trigger. Adds stop once
the position's cost reaches `ladder.max_cost_to_add` or price is more than
`ladder.max_add_distance` against the average, and every
`ladder.add_conditions` entry must hold on the symbol.

## Backtester

Each hour `t`: settle every funding rate due by `t` on the positions held
then, at the latest close (a positive rate moves `qty * price * rate` from
longs to shorts); decide on bars closed by `t`; market orders fill at bar `t`'s
open (taker fee, slippage); re-decide on the new account for resting orders;
match resting orders against bar `t`'s range with `match_bar` (fees and
slippage by its maker/taker tag); feed bar `t` to the indicators.
Inside a bar the adverse path comes first: adds and stops fill before a
take-profit, and a symbol that filled an adverse order does not also take
profit in that bar. A resting limit fills at its own price as maker, also
when the bar opens past it (the price moved through it between bars); an
add, stop or take-profit already past the price it was placed at fills at
that price as taker, on the first bar after placement; otherwise a stop the
bar opens past fills at the open. Orders re-planned after a fill are placed
at that fill's price before slippage (a timed entry's: its due price), and
at the bar's close after a refused add or when a timed exit moves; a
placement that has not met a bar is kept over the hour's start. A
scale-out part that fills is followed in the same bar by the next part,
placed at the part's fill price: past its level it fills there as taker,
otherwise at its level as maker if the bar reaches it. Intrabar equity
with every position at its bar's adverse extreme drives the worst drawdown and
liquidation: the run ends when that equity falls to the maintenance margin
of the positions at those prices (each instrument's risk-limit tiers, or
`maintenance_margin_rate` of the notional, default 1%, without them). The
order inside a bar is: adverse fills (adds, stops), the liquidation test,
take-profits, replay fills, close equity, then what executes at the close; a
take-profit never rescues a bar that liquidates. In a minute, every walked
symbol's adverse fills come before any symbol's close is taken, so their
margin checks see the other symbols at the previous minute's close. A symbol
on its hour bar keeps its start-of-hour position through the minute walk;
its fills follow the walk. An
hour with symbols on 1m candles is checked at every minute, so a position
built and closed inside it can liquidate too; an hour holding a symbol without
them, at its 1h extremes, stamped with the hour's open. Each minute's close
equity (an hour not walked by the minute: the hour's close, stamped with its
last minute) gives `t_150`, `t_200`, `t_300`, `t_ruin` and `min_eq_pre200`;
a liquidation names the position losing most at the extreme (`killer`). The
report also counts `adds`, `stops`, `time_exits`, `skipped_min_qty` (opening
orders below `min_qty` when they would have filled), `held_hours`,
`hourly_hours`, `gap_hours` and `no_funding_positions`, as
`docs/FIRST_PASSAGE.md` defines them. With `warmup_ms` the indicators warm
up only on the bars of that window before the start; `jitter_seed` k >= 1
moves the fill price of every position's first leg by the 3.9 jitter of
(k, symbol, open time of the filling 1m bar). `pbtb-bt fp-run` runs one
config from many starts and seeds this way, each clipped at the end of the
data, and writes the fp1 `runs.csv` and `meta.json`. With `max_leverage`, an opening fill or add that would take
the total notional past that multiple of equity is rejected and counted in
`margin_rejects`; without it nothing bounds the notional. A rejected add is
not a fill: when every adverse fill of a bar is rejected, the bar's
take-profits match without those adds (`take_profits_after_refused_adds`). A held symbol whose last 1h bar
ends more than `stale_close_hours` before the data does has stopped trading
and is closed at that bar's close at the next hour, as the exchange settles a
delisted contract; one that has later bars but no bar for `stale_close_hours`
is closed at its last price. Both pay the taker fee and the slippage, with
fills of `Reason::StaleClose`, and `meta.json` lists the stopped symbols
(`ended_symbols`).

With `replay`, recorded opening fills of another trader are applied at
their own time and price (taker fee, no slippage, no `min_qty`) and the
strategy's entries, or entries and adds, are dropped; its remaining rules
run on the trader's positions. A fill that does not fit the strategy's
position (an add after its exit, an entry while one is open, the other
side) is skipped and counted.

## Real accounts

`engine-live` trades a real key when the config sets `live.real_money:
{"leverage": N}`; without it a real key exits 24. `LiveTrader` shares
`decide()` and `Account` with the backtest and paper; only fills differ:

- Every pass (3 s) reads executions, positions, balance and open orders.
  Executions go through `Account::apply_fill`, parts of one order as one leg
  or one partial close; the rest of a scale-out part filled in part stays at
  its price, parts resting after it (`rest_all`) stay too, and the closes are
  brought in line once it is filled or gone, also after a restart with other
  `scale_out` steps (a re-add that fills between two executions of a part
  waits for that too). The
  balance is the exchange's (equity less unrealised PnL), so funding and fees
  are in it.
- Open orders are read before executions, and those before positions, so an
  order that fills between two reads is still listed, or its symbol's position
  differs: it is never placed again. A symbol whose position differs, or whose
  order vanished without an execution, gets no orders, and no symbol opens an
  entry; after 30 s the exchange is taken as it is (a liquidation is not a
  trade execution). A position that grew that way takes no more adds until it
  closes: its ladder leg is unknown.
- Each closed minute is decided once: forced exits (orders cancelled first,
  retried while due) and, within 30 s of the close, entries at the market.
  Resting orders are compared every pass, with or without new candles, and
  only the difference is sent; an add refused with an 11xxx code waits 5
  minutes, a take-profit is sent again at the next pass.
- A new bot needs a flat account, and a held position must fit the config it
  restarts with. What the exchange does not say (ladder leg, partial closes,
  the orders behind both, opening time, best price and close) is in
  `engine_live_state.json`.
- `exit.stop_loss` rests on the exchange as a conditional market order
  (reduce-only, close on trigger, last price) for each held position's whole
  size at the decided trigger, replaced when the size or average moves. If
  the price stays past the trigger for 5 s and the position is still held,
  the bot closes it at the market itself.
- `entry.spike` watches the whole market as paper does (the same snapshot
  reads, run-up and minute-bar reads, and `engine_spikes/` lines) and opens
  due symbols at the market from that pass's prices; leverage and cross
  margin are set on a symbol when it first opens.
  The start's bar reads take minutes, so a pass does about 3 s of them and
  the account and its orders are followed in between; no spike opens until
  they are done.
- Refused at start: `ladder.add_mode: scan`, an entry band or pullback, a
  strategy that names no symbols and has no `entry.spike`.

Differences from paper: a take-profit moves up to about 3 s after an add
fills; between a full take-profit and the next pass the remaining adds still
rest; market orders pay the real spread; the whole ladder rests at once and
locks notional / leverage as margin, so a leverage too low for the ladder gets
its last adds refused. A spike bot takes its snapshot once a pass (about 3 s,
plus the bar reads) rather than on `check_seconds` marks, so a trigger or its
delay can fall a snapshot apart from paper's.

## Behaviour overlap

`usecase::overlap` scores how closely one trader's positions reproduce
another's, stage by stage, for cloning a copy-trade leader. Entries match
one-to-one in time per symbol and side (most pairs within the tolerance,
then the smallest total |dt|); adds match by leg index inside paired
positions; an exit is the position's last closing fill at the
quantity-weighted closing price; a leader position still open is
censored, and a leader exit ours has not matched by the end of the data is
a miss unless its tolerance reaches past the end. Each stage reports precision, recall, F1, |dt| quantiles and
median |ln price ratio|; `skill` rescales a metric against a time-shifted
placebo. `usecase::segments` splits per-position feature rows into
segments of constant mean (exact optimal partitioning with a per-segment
penalty), the candidate strategy versions to fit separately.

Replication runs in two layers, for every leader. First,
alignment with the leader's real fills is the gate and the only success
measure: a candidate passes on validation data when each stage clears its
floor and sits within the noise band of the best. Second, the aligned
candidates (at most 10) are run alone (`pbtb-bc` stage `perf`) on history
outside his record and a buffer before it: liquidation or a drawdown above
the cap in any window rejects one, and the rest rank on bear windows only.
A good backtest never replaces a rule that does not align; the floors,
band and reducer are in `docs/BC_SCORER.md` (Two-layer method).

## Known limits

- A pullback or band entry priced inside the minute is stamped at the minute's
  close, its gates are those at the close, and its take-profit and adds
  match from the next minute, so a move later in that minute is not seen.
- A 1m candle that reaches both an add and a take-profit fills the add and
  holds the take-profit to the next minute (unless the margin rejects the
  add, which then leaves the take-profit to fill). Against Binance aggTrades
  (one long grid account, 2026-09..12) that was right in 10 of 13 such minutes; the 3
  misses (take-profit first, or add then the new take-profit) are not
  visible in OHLC, and only trade data would resolve them.
- Without `--minutes`, resting orders match on 1h bars: a ladder leg
  reached after a fill in the same bar waits for the next hour. With it,
  held symbols match on 1m candles, forced exits and risk checks run at
  every 1m close, and resting orders are replaced after a fill and where a
  timed exit may move; entries
  stay hourly unless `entry.every_minute`. A result counts only
  when its `missing_minutes` is 0. The hour a coin was listed or delisted in
  can never be: it has fewer than 60 candles, so no store holds it and it
  matches on its 1h bar. `scripts/backtest_engine_templates.py` lets those
  hours through, a delisting one only if nothing traded in it.
- A replay fill inside a minute lands after that minute's candle, which
  may include prices from before the fill; without minutes it lands after
  the hour's resting orders matched.
- Funding is paid only where the run has rates (`pbtb-bt backtest
  --funding`), at the latest 1h close instead of the mark price. Paper pays,
  at each hourly step, every held symbol's settlements since the newest one
  it paid (or since the position opened, never before the account's start
  or, for an account saved before paper paid funding, its first resume), at
  the latest price, so a position closed between a settlement and that step
  skips it and a rate published late is paid at the next step. Each
  settlement is a row of `engine_funding/<day>.jsonl`.
- Risk-limit tiers are Bybit's current table applied to the whole history;
  a symbol without tiers (no `--risk-limits`, or delisted since) uses
  `maintenance_margin_rate`. Paper checks liquidation once an hour, with
  `paper.maintenance_margin_rate` (default 1%) and no tiers; a liquidation
  closes every position at a price that leaves nothing (fills with reason
  `liquidation`) and exits 32. It has no leverage limit and no margin check:
  an opening or add that the backtest's `max_leverage` would reject fills on
  paper.
- Paper cannot tell a delisting from a gap: a held symbol whose bars stop is
  closed `stale_close_hours` after its last 1h bar, at the last price it
  saw, while the exchange settles it at the delisting.
- Each instrument's `minOrderQty` applies to opening orders, and `decide`
  rounds quantities to its `qtyStep`. Paper reads both from Bybit;
  `pbtb-bt` and `pbtb-bc` read both from the `--instruments` file
  (`lotSizeFilter`), and a symbol missing there is unrounded (0).
- Paper's hourly plan rests from the minute after it was made, so the
  minutes between the hour and that plan match no resting order; their own
  close decisions (forced exits, minute entries) still run. Paper fetches 1h
  bars only for the symbols a strategy names (`universe.include` and symbol
  gates) when it names them all, which keeps that gap to about a minute;
  a whole-market strategy fetches every symbol and waits longer.
- Paper stamps the hourly step's market fills with the time they were
  priced, the backtest with the whole hour, so a max hold or re-entry
  cooldown measured from such a fill can trail the backtest by one step.
- A `first_fill` grid (evenly spaced) and a `first_fill_absolute` one (each
  add at its own distance) rest every add at once. Any other ladder rests one
  add at a time: a leg reached after another in the same candle waits for the
  next candle.
- `entry.spike` reads the window's low from snapshots of the last price
  taken every `check_seconds`, not from every trade, so a dip between snapshots is not its low and
  a jump can trigger later or not at all. With `minute_lows_above` the
  completed one-minute bars of symbols that far above their low narrow
  this to dips inside the current minute (measured on one spike-short account's signals of
  2026-11-06..12-23: 89% within 60 s of the trade-based trigger with
  snapshots alone, 98% with the bars). Snapshots pause while paper
  matches a minute (a few seconds) and while a snapshot's bars are read
  (at most one check's worth of requests: symbols a jump could open, not
  held and passing the spike's rules, first, then the highest above their
  low), and the watch starts empty after a
  restart, so nothing triggers in its first window unless
  `minute_lows_above` has it read the last window of bars first, for every
  symbol held or passing the table's rules (`static_refusal`), at least 250 ms
  apart because Bybit's limit is per IP and every bot shares the NAT's;
  a jump standing at the start never triggers, and a symbol the table
  refuses watches from snapshots only. `max_runup` likewise reads its span
  of hour bars at the start for the same symbols, so a start under it
  takes about a quarter second per symbol before it watches (longer on a
  real account, which is followed in between); the oldest
  hour of the span counts once wholly inside it. A symbol that starts
  passing the table after the start (it is reloaded hourly) has only the
  snapshots since the start until it triggers: its hour bars are read
  then, and the trigger is judged again when it comes due (not with
  `delay_seconds` 0, where it is due at once). A failed read is retried
  at each snapshot until it comes due. The highest
  snapshot it adds to the all-time high counts from that start. The backtest has no
  snapshots: it takes its jumps from a trigger file (`pbtb-bt fp-run --triggers`).
- `min_turnover_14d` reads `derived/bybit/turnover_14d.json` from the bucket
  that the environment variable `MARKET_BUCKET` names, a table made once a day outside the engine
  (`asof`, `asof_ms` and `symbols.<SYMBOL>.t14` are read, other fields
  ignored). A spike bot whose task sets the variable loads it with the symbol
  table, at the start and each hour, the same way on paper and on a real
  account, given up after 5 seconds or 1 second past the symbol table's read,
  whichever comes first; only the paper line's task definition sets it
  (`terraform/envs/dev/main.tf`). A failed load
  keeps the last table, and one whose `asof_ms` is more than 3 days old is
  traded on with a warning. A coin without a `t14`, or no table at all, fails
  the rule, so a bot with it and no table opens nothing and says so in an
  error at each load; positions held, their re-adds and exits never read it.
  The floor is judged at the trigger, when the jump comes due and at a release, and
  does not change what a start reads.
- `oi_rise_5m_now` compares with one snapshot kept per 15 seconds, so the
  one it takes can lie some seconds further from 5 minutes back than the
  nearest the bot saw, always within 285 to 315 seconds.
- `squeeze_guard`'s values are kept in memory only. After a start the
  discount from the index before the trigger's minute is missing for about
  a minute; the one from the snapshot's own index is there from the first
  snapshot. An open-interest
  boundary the bot did not see (after a start, or a 5-minute bucket
  without a snapshot) is read once per pending trigger from
  `/v5/market/open-interest` (5-minute rows; only a row stamped exactly
  at the boundary counts, a 0 is missing; asked with 5 minutes on each
  side so that the request's bounds never decide it) before the trigger
  comes due; with `delay_seconds` 0, or a read that fails or is slow, it
  stays missing and the rise does not flag. One step's reads stop after
  3 seconds in all; a trigger the round did not reach, or whose read
  it cut short after an earlier read, is read at the next step (the
  first read of a round has all 3 seconds and is then slow). Each
  line logs where its boundaries came from (`oi_source`). The read waits
  behind the ticker pass of the same step and shares the IP's request
  limit with every bot behind the NAT; it is made only for a jump that
  passed every other rule.
- `max_oi_rise_240m` judges `oi_rise_240m` on the same boundaries, read from
  the history in the same way with or without a guard. For 240 minutes after
  a start the boundary 240 minutes back is one the bot did not see, so the
  rule rests on that read: with `delay_seconds` 0, or a read that fails or is
  slow, the rise stays missing and the jump passes. Boundaries are kept for
  245 minutes, so a trigger that comes due 10 minutes or more after its own
  boundary (a `delay_seconds` of minutes) finds the one 240 minutes back
  dropped, and a rise read from the history passes as missing. Each trigger
  is judged alone: a later jump of the same symbol under the limit opens. A
  config that sets it with `squeeze_guard.release` is refused, and `fp-run`
  refuses any config with it.
- `squeeze_guard.release` (paper only: a real key refuses the config at
  start, `fp-run` refuses any guard) defers a flagged jump instead of
  refusing it, one per symbol, saved in `engine_state.json`. Its funding
  history is read a minute and five minutes after each whole hour, whatever
  the symbol's settlement interval (about two requests a read, one after
  another inside the snapshot step; a settlement published later than
  five minutes is seen at the next hour's first read); the
  first settlement after the trigger at or above `min_funding` releases
  it, and it is judged then as an entry made at that moment on every
  rule but the guard (held, pending, listed, the symbol and turnover tables, 24h
  change, all-time high, run-up with the price of the moment; its hour
  bars are read while it waits, as for a pending jump, and without them
  it is dropped as `runup_unknown`) and opens
  at the market without `delay_seconds`, or is dropped; there is no
  second try. Past `max_wait_hours` it expires. A settlement that fell
  before this run's start releases late (`late`) up to 60 minutes after
  it and is dropped as `missed` after. The fills of a released position
  carry `released`.
- A paper `entry.spike` bot refuses a jump on a symbol the exchange has
  scheduled to delist (`refused: delisting` on the `due` or `release`
  line): from the notice a flat account cannot open it. It reads the
  scheduled symbols from the instrument list's `deliveryTime` (0 until a
  perpetual's delisting is scheduled) at each hour and every 5 minutes
  between. A held position keeps its exits. A real account is refused by
  the exchange itself and does not read them.
- `exit.scale_out` without `rest_all` places one part at a time. When a part fills, the next is
  planned at once on the reduced position, placed at the part's fill price,
  and fills in the same candle if the candle's favourable extreme reaches it
  (`matching::part_in_bar`), as a live bot's next part rests seconds after a
  fill; the re-add and stop planned at that moment rest from the next
  candle, placed at the fill's price, so a re-add the candle reached after
  the fill fills a candle later or not at all (FIRST_PASSAGE limit 13). A
  re-add and a part reached in one minute fill the add first (adverse
  first). A spike entry's orders match from the minute after its fill.
- Bybit's 5 USDT minimum notional is not applied to our broker-tagged orders
  (seen live), so `min_notional` defaults to 0.
