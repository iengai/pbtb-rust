# First-passage scoring: definitions and file formats (fp1)

This file is the contract for every simulator, for the report command (`pbtb-bt report`) and for the
scorer. Sections 5 to 8 are implemented once, in `engine-core/src/usecase/first_passage.rs`; a
simulator outside this repo writes the files of section 4 and uses the same report. A change to a
definition is decided by the methodology reviewer (Fable) before it lands here.

It carries mechanism only. No tuned strategy value belongs here or in the repo.

## 1. What is scored

One **run** is one simulated account for one (strategy config, start, seed). The account starts flat with
`capital` (100 USDT unless stated) on a Monday at 00:00:00 UTC and runs for `horizon_max_days` (180 unless
stated). It is never stopped at a profit. A run ends only by liquidation, at the horizon, or at the end of
the data.

A simulator records **facts** per run: event times, equity on fixed days, counters. It never records an
outcome class. Classes, shares, intervals and comparisons are derived from the records by one
implementation (sections 5 to 8), so two tables can differ only through their records.

A simulator that follows section 3 is **conforming**. One that deviates declares the deviation in its meta
file (4.2). Its numbers are footnoted and are never pooled with conforming ones.

## 2. Clock and prices

- All times are UTC, in milliseconds since the epoch. A 1m bar is identified by its open time.
  "Day N" is `start_ms + N * 86_400_000`.
- Prices are Bybit linear last-trade prices from 1m bars. Mark price is not used (section 11).
- The 1m bars are built from the exchange's public trade records. A trade belongs to the minute that
  contains its timestamp, which is not rounded, and a traded minute opens at its first trade. The
  exchange's own klines open at the previous close instead and include it in their range.
- A minute in which a symbol did not trade is a bar at the last trade price before it, with no range and no
  volume, as in the exchange's own klines. It is never filled from a later trade. It is a bar like any
  other: an order that was already passed when it was placed fills in it (3.6), and a time limit can end
  in it.

## 3. Simulation rules

3.1 **Equity.** Equity at the close of minute m = wallet balance (realised PnL, fees and funding booked so
far) plus the unrealised PnL of every open position at its 1m close of minute m. It is measured after the
fills and the liquidation test of that minute and before any order that executes at the close. A symbol
without a bar in m is valued at its last known close.

3.2 **Multiples.** `t_150`, `t_200`, `t_300` = open time of the first minute whose close equity is at least
1.5, 2 and 3 times `capital`. Intrabar highs are not used.

3.3 **Ruin time.** `t_ruin` = open time of the first minute whose close equity is below 0.25 x `capital`.
It is recorded whether or not the account doubled before.

3.4 **Liquidation.** Cross margin over the whole account. In each minute, after the adverse-path fills of
3.5, every open position is valued at that minute's adverse extreme (the high for a short, the low for a
long). If balance plus unrealised PnL is at or below the sum of the positions' maintenance margins, the
account is liquidated: `t_liq` is the open time of that minute, equity is 0 from then on, and the run ends.

- Maintenance margin of a position = `max(0, notional * rate - deduction)`, with the notional at the same
  adverse extreme. The tier comes from the instrument's Bybit risk-limit table: the first tier whose limit
  is at least the notional, else the last tier. The table is the one in force when the data were pulled.
  Its hash is stored with the results.
- A symbol without a tier table uses a flat rate of 0.02. The meta file lists these symbols.
- A flat rate for every symbol is non-conforming and is declared.

3.5 **Order inside a minute.**

1. Fills on each position's adverse path: the entries, adds and stops that the bar reaches on the way to
   the adverse extreme. A stop closes its position here.
2. The liquidation test of 3.4.
3. Fills on the favourable path (take-profits). A symbol with an adverse fill in this minute takes no profit
   in it. An add that the margin check refuses (3.7) is not a fill. The parts of a scale-out that follow a
   take-profit of this step in the same bar (3.6) are booked in this step.
4. Timed market entries due in this minute (section 9). The minute's extreme may predate such a fill, so
   the new position takes no part in step 2 of its entry minute. It enters equity at this minute's close
   and the liquidation test from the next minute.
5. Close equity (3.1) and the tests of 3.2 and 3.3.
6. Orders that execute at the close (time-limit exits, entries decided at the close). Their fees enter the
   next minute's equity.

A take-profit never rescues a minute that liquidates.

Within a step the symbols are taken in the order of their names. A fill is booked at once, so a later symbol
of the same minute sees the wallet and the positions as the earlier fills left them.

3.6 **Costs and fills.**

- Fees: maker 0.0002 and taker 0.00055 of the fill's notional. A resting limit order fills at its limit
  price as maker, also when the bar opens through it. It fills as soon as the bar's extreme is at or beyond
  its price: a touch is a fill. Stops, market entries, time-limit exits and stale closes are taker fills.
- A stop fills at its trigger price, or at the bar's open when the bar opens beyond the trigger.
- Orders are decided at the start of every hour, and again when their symbol has a fill, when an add is
  refused (3.7) and when a timed exit moves. An order is placed at the price of the moment that made it:
  - after a fill of its symbol: that fill's price, before slippage and jitter. A scale-out's next part is
    decided at once and is matched against the rest of the same bar: it fills at its own level as maker
    when the bar's favourable extreme reaches it, and the part after it follows in the same way, until a
    part is not reached or the position is closed. Every other order decided after a fill, and a part the
    bar does not reach, rests from the next bar;
  - at the close of a bar in which an add was refused or at which a timed exit moves: that close, also
    when the symbol had a fill in the bar;
  - at the start of an hour: the previous hour's close. A symbol whose orders have not met a bar since a
    fill keeps that fill's price.

  An add, a stop or a take-profit whose level its placement price is strictly beyond fills at that price
  as taker, in the first bar the order meets, also when that bar is a minute without trades: such an order
  trades against the book the moment it is placed. For a scale-out's next part the first bar is the bar of
  the fill.
- Time limit: a position is closed at the first decision at or after its opening fill time plus
  `max_hold_hours`. The opening fill time of a timed entry is its `due_ts`, and an add does not move it. For
  a symbol that has its minutes in that hour, the decision is the close of the first minute that ends at or
  after that instant, and the position is closed at that close. For a symbol on its hour bar (3.8) it is
  the start of the first hour at or after that instant: the position is closed at that hour's open (at its
  last close when the hour has no bar), and the hour bar in which the limit falls is matched whole before.
- Slippage: one rate applied to every taker fill. The fp1 default is 0. It is declared in the meta file.
- Funding: Bybit's funding history, booked at each settlement time on the positions held at that instant,
  on the notional at the last price. A position that goes more than 8 hours without a funding record for
  its symbol adds 1 to `no_funding_positions`, once.
- No minimum order notional is modelled. The instrument's minimum quantity is: an opening order below it
  is skipped and counted in `skipped_min_qty`. Quantities are rounded to the quantity step. Prices are not
  rounded to the tick size: a level is compared with the bar's extreme as the decision code computes it,
  in double precision and without a tolerance (limit 8).

3.7 **Leverage and margin.** The account leverage `L` is a required input and is recorded per run. An
order that opens or adds to a position is refused when the open notional at current prices plus the
order's notional exceeds equity times `L`. The check is made when the order would fill. Current prices are
each symbol's latest close at that step: the closes of the previous minute for a fill on the adverse path,
the closes of its own minute for a timed entry, and the previous hour's close for a symbol on its hour bar
(3.8). The order's own symbol is taken at the order's fill price, and equity is valued at the same prices.
A position that an earlier fill of the same minute changed is valued at its symbol's previous close like
the others. No price of the minute in which an adverse fill is tested takes part in its check.
A refused order is not resized and is not a fill (step 3 of 3.5). It may be tried again later, and
`refused_margin` counts refused attempts. An order is tried once in a bar: one that was refused as a taker
fill at its placement price is not tried again at its level in that bar. It is decided again at the bar's
close (3.6). A simulator may add the taker fee to the requirement.

3.8 **Bars.** Positions are simulated on 1m bars. An hour of a held symbol is complete when it has all 60
1m bars. In an incomplete hour the symbol is resolved on its 1h bar:

- its fills are matched on the hour bar, with the position and the orders it had at the hour's start (a
  scale-out's further parts are decided and matched on the same bar, 3.6). They
  are booked after the hour's minutes of the other symbols, in the order of 3.5: adverse fills, the
  liquidation test below, take-profits. A slot or margin that such a fill frees is free from the next hour;
- the liquidation test is made once, with every held symbol at its adverse extreme of the hour, and a
  liquidation is stamped with the hour's open time (pessimistic on purpose). It is made in every hour in
  which a symbol held at the hour's start is on its hour bar. Symbols that have their minutes are still
  walked and tested minute by minute before it, with a symbol on its hour bar valued at its previous close;
- the symbol keeps its previous close during the hour, and its close of the hour enters the equity of the
  hour's last minute;
- a timed entry due in an hour in which its symbol has no 1m bars is executed after the hour's minutes, and
  its orders rest from the next hour.

Counters, in (symbol, hour) pairs with an open position: `held_hours` counts all of them, `hourly_hours`
those resolved on the 1h bar, `gap_hours` those with no bar at all in a symbol that has later bars or that
is not treated as stopped (3.10: a store that ends within `stale_close_hours` of the end of the data). The
hour of a symbol's first bar and the hour of its last bar (listing, delisting) are not counted in
`hourly_hours`, because their missing minutes never existed.

`provisional = 1` when `hourly_hours > 0`, `gap_hours > 0` or `dropped_triggers > 0`.

3.9 **Jitter seeds.** Seed 0 is the unperturbed run. For seed s >= 1 the fill price of the first leg of
every position is multiplied by `1 + e`:

    u = int.from_bytes(blake2b(f"{s}|{SYMBOL}|{key_ms}".encode(), digest_size=8).digest(), "big") / 2**64
    e = (2 * u - 1) * 5e-4

`key_ms` is the trigger time `ts` for an entry that comes from a trigger file, otherwise the open time of
the 1m bar whose price fills the first leg. Only that fill price changes. The average price and the exit
levels follow from it. Adds, exits and stops are not perturbed directly. The quantity may be sized at the
unperturbed or at the perturbed price (the difference is at most 5 bp of the quantity).

3.10 **Symbols that stop trading.** A symbol whose last 1h bar ends more than `stale_close_hours` (24)
before the end of the data has stopped trading, and the exchange settles open positions when it delists a
contract. A position in such a symbol is closed at the close of that bar, at the start of the first hour
after it, with the taker fee and the slippage of 3.6. Bars of another resolution that lie after that bar are
not used. A symbol whose last 1h bar ends within `stale_close_hours` of the end of the data is not treated
as stopped: its store may only lag. A held symbol that has later bars but has had no bar for
`stale_close_hours` is closed in the same way at its last close: the time is counted from the end of its
last 1h bar and checked at the start of each hour, so that close can come up to an hour later than the
setting says. Both are counted in `stale_closes`.

The end of the data is the end of the latest 1h bar of any loaded symbol. The meta file lists every symbol
treated as stopped with the open time of its last 1h bar (`ended_symbols`). The data build confirms each of
them against the exchange's public archive (no trade file after the day of that bar): a symbol that still
trades there has a broken store, not a delisting, and the build fails.

3.11 **Warm-up.** Indicators are warmed up on a fixed number of days of bars before the start
(`warmup_days`, declared). A run's result does not depend on older bars, on other runs, or on the order in
which runs are executed.

## 4. Files

### 4.1 `runs.csv` (may be gzip-compressed)

UTF-8, comma-separated, one header row, one row per run. An empty cell means "did not happen" or "not
available".

| column | type | meaning |
|---|---|---|
| `schema` | str | `fp1` |
| `variant` | str | human label of the configuration |
| `config_id` | str | identifier chosen by the producer: equal for equal (strategy config, simulation parameters), different otherwise. It never encodes the coin, the start, the end or the seed |
| `coins` | str | the symbol for a single-coin run, otherwise a universe name |
| `sample` | str | name of the start set |
| `leverage` | float | 3.7 |
| `start_ms` | int | |
| `seed` | int | |
| `end_ms` | int | open time of the last simulated minute |
| `end_reason` | str | `liquidated`, `horizon` or `data_end` |
| `t_150_ms`, `t_200_ms`, `t_300_ms` | int | 3.2 |
| `t_ruin_ms` | int | 3.3 |
| `t_liq_ms` | int | 3.4 |
| `eq_d30`, `eq_d60`, `eq_d90`, `eq_d180` | float | close equity of the last minute before day N; 0 after liquidation; empty if the data ended first. `eq_d365` too when `horizon_max_days >= 365` |
| `min_eq_pre200` | float | lowest minute-close equity before `t_200`, or over the whole run if it never doubled |
| `entries` | int | positions opened (first legs) |
| `adds` | int | fills that add to a position |
| `closes` | int | positions fully closed, for any reason |
| `stops`, `time_exits`, `stale_closes` | int | closes by stop, by time limit, by 3.10 |
| `refused_margin` | int | 3.7 |
| `skipped_min_qty` | int | 3.6 |
| `fees_paid` | float | USDT, positive |
| `funding_paid` | float | USDT, positive = paid, negative = received |
| `killer` | str | at liquidation, the symbol with the largest unrealised loss at the liquidating extreme |
| `killer_entry_ms` | int | first-leg time of that position |
| `killer_loss` | float | that loss in USDT, positive |
| `held_hours`, `hourly_hours`, `gap_hours` | int | 3.8 |
| `no_funding_positions` | int | 3.6 |
| `dropped_triggers` | int | section 9 |
| `provisional` | 0 or 1 | 3.8 |

A run is identified by (`config_id`, `coins`, `start_ms`, `seed`). A file does not hold two rows with the
same four values. Required in every row: `schema`, `config_id`, `coins`, `start_ms`, `seed` and
`provisional` (0 or 1; any other value is an error). An optional column `data_end_ms` gives the end of the
data for that run and replaces `data.end_ms` of the meta file, for files whose coins or segments end at
different times.

A column that is absent from the header counts as named under `missing_columns`. The report refuses a file
with a row whose number of cells differs from the header's, with an empty `config_id` or `coins`, with a
number that is not finite (`nan`, `inf`), or with a header that names a column twice. A required column
cannot be named under `missing_columns`.

A converter for an older table leaves a column empty when the source lacks it and names the column under
`missing_columns` in the meta file. A converter that cannot tell whether a run used hourly bars sets
`provisional = 1`.

### 4.2 `meta.json` (one per runs file)

```json
{
  "schema": "fp1",
  "engine": {"name": "pbtb-bt", "version": "0.2.x"},
  "capital": 100,
  "horizon_max_days": 180,
  "checks": {
    "equity": "1m_close",
    "liquidation": "1m_extreme",
    "intrabar": "adverse_first",
    "timed_entry": "after_test"
  },
  "maintenance_margin": {"kind": "tiers", "file_sha256": "...", "fallback_rate": 0.02, "fallback_symbols": []},
  "fees": {"maker": 0.0002, "taker": 0.00055},
  "funding": "history",
  "slippage": 0,
  "margin_refusal": "notional_cap",
  "stale_close_hours": 24,
  "warmup_days": 45,
  "jitter": {"kind": "first_leg_price", "half_width": 0.0005, "hash": "blake2b-8"},
  "data": {"source": "bybit-linear", "end_ms": 0, "hash": "..."},
  "ended_symbols": [["SYMBOL", 0]],
  "triggers": {"file_sha256": "...", "runup_checks_without_minutes": 0},
  "missing_columns": [],
  "notes": []
}
```

`capital` and `horizon_max_days` are required. `data.end_ms` is the time up to which the simulator had
data. `triggers` is present only when a trigger file was used. `ended_symbols` holds one pair per symbol
that 3.10 treats as stopped: the symbol and the open time of its last 1h bar. `missing_columns` names the runs.csv columns that the producer could not fill. The report
prints n/a, never 0, for every value that depends on one of them (for example `dipped` without
`t_ruin_ms`, or `ev` without `eq_dH`). It is a list of column names of 4.1. Any other form, or a name that
4.1 does not have, is an error. A listed column is missing even where some of its cells hold values.

Values that mark a file as non-conforming:

| key | value | meaning |
|---|---|---|
| `checks.equity` | `1h_close` | 2x and ruin are looked for on hourly closes |
| `checks.liquidation` | `1h_extreme`, `1m_close` | |
| `checks.intrabar` | `fills_first` | take-profits are applied before the liquidation test |
| `checks.intrabar` | `independent` | doubling and liquidation are counted without regard to order |
| `checks.timed_entry` | `extreme` | a timed entry is tested against the whole bar of its entry minute |
| `maintenance_margin.kind` | `flat` (with `rate`) | |
| `maintenance_margin.kind` | `single_tier` (with `rates`, one per symbol) | one rate per symbol (its lowest tier), no higher tiers |
| `funding` | `none` | |
| `margin_refusal` | `none` | |
| `jitter.kind` | anything else, for seeds >= 1 | |

`checks.timed_entry` is `n/a` for a strategy without timed entries, and `jitter.kind` is `none` in a file
that holds only seed 0. Neither is a deviation and neither prints a footnote. When files are grouped into
tables (section 7), `n/a` counts as `after_test` and `none` as the jitter of 3.9, so that such a file sits
with the conforming ones and the grouping does not depend on the order in which the files are given.
Whatever jitter a seed-0 file declares plays no part in the grouping. In a file that holds seeds >= 1,
`none` is a deviation like any other kind: the file keeps its footnote and is not grouped with conforming
files.
Meta values are compared as numbers where they are numbers (100 equals 100.0). `null` is the same as an
absent key. A key that one file has and another lacks counts as a difference. A top-level key of the
pooling guard that a file lacks is printed as a footnote (for example "slippage not declared").

### 4.3 `regime_labels.csv`

Columns: `start_ms, date, btc_close_prev, sma200_prev, ratio, label`.

- `btc_close_prev` = close of the last completed UTC daily bar before the start (for a Monday start,
  Sunday's bar). Source: Bybit BTCUSDT linear, from the 1h store and, for days before the store begins,
  from Bybit's public kline files (`pbtb-bt regime-labels` reads the 1h store only; the earlier rows are
  merged in from those files by hand, not yet implemented).
- `sma200_prev` = mean of the closes of the 200 consecutive UTC days that end with that bar. If one of
  them is missing, the start gets no row.
- `ratio = btc_close_prev / sma200_prev`. `label` is `bear` if `ratio < 1`, else `bull`.

One file serves the whole project. Simulators do not compute regimes. The report joins on `start_ms`. A
start without a row has no label and appears only under `all`.

## 5. Completeness

A run is **complete for horizon H** when `data.end_ms >= start_ms + H days` (the run's own `data_end_ms`
where that column exists). An incomplete run is left out of H whatever happened in it, and is counted as
incomplete.

A horizon longer than a file's `horizon_max_days` is not reported for that file. Its runs were not
simulated that far, so events after their last day are unknown, not absent: the cells print n/a for every
value and say why. This also holds for a snapshot day beyond `horizon_max_days` (`eq_d365` in a 180-day
file is not a missing column).

## 6. Classes (report side)

For a complete run and a horizon H that is one of the snapshot days, with `T = start_ms + H days`:

- `doubled`: `t_200 < T`, and `t_liq` is empty or `t_200 < t_liq`.
- `liquidated`: `t_liq < T` and not doubled. A tie `t_200 == t_liq` is liquidated.
- `ruined`: neither, and `eq_dH < 0.25 * capital`.
- `open`: the rest.

The four are exclusive and exhaustive. Further values per run:

- `dead_H` (the account is never cashed out): `t_liq < T`, or `eq_dH < 0.25 * capital`.
- `ev_H` (the account is cashed out at 2x): 2 if doubled, 0 if liquidated, else `eq_dH / capital`.
- `dipped_H`: `t_ruin < T`, and `t_200` is empty or `t_ruin < t_200`. The account fell below a quarter of
  its capital before any doubling.

Every share is over all complete runs of the cell, never over the settled ones only. A complete run that
was not liquidated before T needs `eq_dH`. Without it, a run that has not doubled is **unsettled** (its
class is unknown), and a run that has doubled has an unknown `dead`. A cell with unsettled runs prints n/a
for ruined, open, dead and ev and says how many runs are unsettled. A cell whose runs without `eq_dH` have
all doubled prints n/a for dead alone and says how many such runs it holds. Doubled and liquidated depend
on event times only and are still printed.

## 7. Standard report

A cell is (config_id, coins, regime label or `all`, H). The standard horizons are 30, 90 and 180 days. Per
cell the report prints:

- complete starts, incomplete starts, the share of provisional runs, and the mean of
  `hourly_hours / held_hours`. A cell that contains provisional runs is marked provisional;
- for doubled, liquidated, ruined, open, dead, dipped and ev: the seed-0 value, then the mean and the
  minimum to maximum over seeds >= 1;
- a 90% interval for doubled, dead and ev, with `W` and the number of independent blocks behind it (8.2);
- the number of distinct UTC dates of `t_liq` among the runs classed liquidated, for seed 0 and over all
  seeds;
- the coin scope, the sample name and every footnote from the meta file.

Seeds: a cell uses the seeds that every one of its complete starts has, and names the seeds it leaves out.
A cell without seed 0 prints n/a for the seed-0 values. A cell without complete starts, or without a seed
common to them, prints n/a for every value. Neither prints 0.

For the high-risk tier, cells whose label equals the label of the latest start in the labels file are
printed first. The other label is reference only and is never a reason to reject.

Killer list: per (config_id, killer, UTC date of `t_liq`), over every run with a `t_liq` (all seeds,
complete or not): runs, distinct starts, runs in which the liquidation came before any doubling (n/a when
`t_200_ms` is missing), and a mark if the symbol is on the fallback margin rate. When `t_liq_ms` is
missing, a note stands in place of the list.

Pooling guard: runs files appear in one table only if their meta agree on `capital`, `checks`,
`maintenance_margin` (kind and rates), `fees`, `funding`, `slippage`, `margin_refusal` and `jitter`.
Otherwise the report prints separate tables, each with its footnotes.

The report prints text tables and, on request, the same content as JSON. An `all` block that holds the
same runs as a label block is not printed again.

Pooling over coins happens only on request (`--pool-coins`). The report then pools the `coins` values of one `config_id`
into one cell, states how many coins it pools and names them, and prints the number of runs beside the
number of distinct starts. A share is taken over runs. A pooled cell:

- names only the coins that have a complete run in it, and prints incomplete runs beside incomplete starts;
- uses the seeds that every one of its complete (coin, start) pairs has;
- numbers its weeks from the first start of any pooled coin;
- counts liquidation dates as distinct UTC dates, whatever the coin.

The value `pooled` is reserved and cannot be a run's `coins`.

The report refuses a selection (a configuration, a coin, a comparison) that matches no run. Its output does
not depend on the order of the rows in a file or of the files it is given.

## 8. Uncertainty

8.1 **Seeds.** The minimum to maximum over seeds >= 1 shows the sensitivity to a 5 bp perturbation of first
fills. A single run is one draw.

8.2 **Start sampling.** Weekly starts with 90 to 180 day windows overlap, so starts are far from
independent. The interval is a circular block bootstrap over the calendar:

- the value of a start is its mean over seeds >= 1 (seed 0 if there are none);
- weeks are numbered from the first start of the cell's (config_id, coins) in the table, whatever its
  label: `week = floor((start_ms - first_start_ms) / 7 days)`. `W` is the number of weeks from there through
  the last start that is complete for H, whatever its label;
- a block is `L = ceil(H / 7)` consecutive weeks, wrapping around at `W`;
- one resample draws `ceil(W / L)` block origins uniformly from the `W` weeks and takes the cell's
  complete starts that fall in each block (a start counts once per block that covers it). A resample
  without starts is drawn again;
- 20,000 resamples, 5th and 95th percentiles of the resample means (the value at sorted position
  `round(p * (n - 1))`, counted from 0);
- the block origins come from an RNG seeded from a base seed (1 unless the caller sets another; the report
  prints it), H, `W` and the `start_ms` of the cell's complete starts, and from nothing else: no name, no
  label, no metric. Cells over the same starts therefore draw the same origins whatever the configuration
  or the coin, so that their intervals differ only through their values; the three metrics of a cell come
  from the same resamples; and a cell's interval does not depend on what else is reported;
- in a cell pooled over coins the value of a start is the pair (sum over its runs, number of its runs), and
  a resample's statistic is the ratio of the two sums.

The cell's number of independent blocks is the number of distinct `floor(week / L)` among its starts. With
fewer than 3 the interval is printed as n/a.

8.3 **Comparing two configurations.** Paired by (start, seed) on the starts complete in both and on the
seeds that every such start has in both, seeds >= 1 where there are any, else seed 0. The comparison names
the seeds it leaves out. For single-coin runs the two are compared on the same `coins`. It prints a 4 x 4
table of class in A against class in B (with a fifth row and column `unsettled` when a pair holds an
unsettled run), the number of starts where any of those seeds differs, and the difference of doubled, dead
and ev with the interval of 8.2 applied to per-start differences, with `W` and the number of blocks behind
it. For that interval, weeks are numbered from the first start that both configurations have, whatever its
label, and `W` runs through the last start complete in both, whatever its label. Swapping A and B changes
only the signs. Two unpaired percentages are not a comparison.

Under pooling, runs are paired by (coin, start, seed) on the coins that both configurations have. The
comparison names those coins, and "a start that both have" means a start that both have on the same coin.
A comparison without any pair prints n/a for every count and value, never 0, and leaves out the class
table.

## 9. Entries from a trigger file

`entry.spike` reacts to second-level snapshots that the backtest does not have. Its entry events therefore
come from a trigger file, and the backtest applies the shared filter and entry code to them.

`triggers.csv` (may be gzip-compressed) holds one row per trigger of the generator's watch, including
triggers that a given config would refuse, sorted by (`ts`, `symbol`). `triggers.meta.json` beside it
states the generator, its source data, the watch parameters (`rise`, `window_seconds`, `check_seconds`,
`delay_seconds`), how snapshots are formed, the re-arm rule, the source rule of each fact column, the time
range and the symbols covered. A fact column follows the definition that the live symbol table uses for
the same fact, so that a backtest and a live bot judge a trigger by the same number.

| column | meaning |
|---|---|
| `ts` | time the watch triggered, ms |
| `symbol` | |
| `price` | last trade price at `ts` |
| `change_24h` | `price` / last trade price 24 h before `ts` - 1 |
| `ath` | all-time high known at `ts`, by the source rule of the live symbol table (for the historical tables: the external all-time high when it is dated before `ts`, else the highest exchange price before `ts`). Empty if unknown |
| `circ_ratio` | circulating / total supply, from the latest snapshot dated before the UTC day of `ts`. Empty if unknown |
| `circ_fd` | circulating / max(total, maximum supply), same snapshot |
| `crypto` | 1 if the instrument is a crypto asset, 0 if a stock, ETF, commodity or currency |
| `copy_trading` | 1 if the symbol was open to copy trading at `ts` |
| `due_ts` | time of the entry decision: `ts` plus the watch's delay |
| `due_price` | last trade price at `due_ts` |
| `due_source` | `trades` (computed from trade data) or `log` (taken from a live bot's log) |

Rules:

1. A row holds facts as known at `ts`. No column uses information after `ts`, except `due_ts` and
   `due_price`. A static symbol table does not supply time-varying facts for historical rows.
2. A fact column may be absent. The backtest refuses to start when the config turns on a rule whose column
   is absent, and when it sets `entry.spike.squeeze_guard`, `entry.spike.max_oi_rise_240m` or
   `entry.spike.min_turnover_14d`, whose inputs no column carries.
3. The run-up low is never read from the file. The backtest computes it from its own bars by the live
   definition: completed 1h bars and 1m bars before the trigger minute, within the configured number of
   days. Where the trigger hour has no 1m bars, the current hour is left out and the check is counted in
   `runup_checks_without_minutes`.
4. The config's watch parameters must equal those in the file's meta (`watch.rise`,
   `watch.window_seconds`, `watch.check_seconds`, `watch.delay_seconds`, and `watch.minute_lows_above`,
   absent on both sides when not used). The backtest refuses otherwise, and
   a search does not vary them.
5. A trigger is judged at the start of the minute that contains `ts`, with the account as it stands after
   the previous minute. It is skipped if its symbol is held or already pending. Otherwise the shared
   filter decides, with the file's facts and the run-up low, and a trigger that passes is accepted. A
   symbol is already pending when an earlier trigger of it was accepted and that trigger's `due_ts` is not
   earlier than this trigger's `ts`. An accepted trigger is thus pending from its `ts` through its
   `due_ts`, as on the live desk, whatever becomes of its entry. Free slots play no part in this judgement.
6. A pending entry is executed in the minute that contains `due_ts`, at step 4 of 3.5. Pending entries are
   taken in the order (`due_ts`, `ts`, `symbol`), except that an entry on a symbol without the hour's 1m
   candles opens after the hour, with the account at the hour's end. The run-up is not checked again at the
   due time: the backtest's bars are complete when the trigger is judged, so the live desk's second check
   would read the same window. Then the shared entry function decides (flat check, slots, gates, cooldown,
   caps, sizing). Entries that fall due at the same instant are decided together, as the live desk releases
   them: they are sized on the same equity, and a slot given to one that margin or the minimum quantity then
   refuses is not passed on. An entry that is not taken then is dropped. It is not tried again.
7. The entry fills at `due_price` with the taker fee, the slippage of 3.6 and the jitter factor of 3.9.
   Its exits are placed at `due_price` and start with the next minute.
8. A trigger whose symbol has no bar in the hour of `due_ts` is dropped and counted in `dropped_triggers`.
9. From live bots' logs: rows come from the `trigger` records, with `ath` as the larger of the logged
   `ath` and `high`. `due_ts` and `due_price` come from the matching `due` record when there is one, else
   from trade data at `ts` plus the delay. Facts that the log does not carry come from the symbol table in
   force at that time.

## 10. Scorer

`pbtb-bt fp-serve --spec <spec.json>` is a resident mode that speaks the JSONL protocol of `pbtb-bc serve`.

- Its own spec file fixes: data paths, base config, trigger file, labels file, capital, horizon, leverage,
  slippage, the start ranges of the splits `fit`, `val` and `test`, the seed list of each split, threads,
  and a directory for run records. As JSON:

  ```
  {"store", "instruments", "passivbot_root"?, "symbols"?, "minutes", "funding"?, "risk_limits"?,
   "triggers"?, "labels", "base_config", "capital", "horizon_days", "warmup_days"? (45),
   "max_leverage", "slippage", "sim"? (further SimParams fields, such as fees), "coins",
   "sample"? ("mondays"), "variant"? (the config's name),
   "splits": {"fit": {"starts": "2024-07-01..2025-06-30", "seeds": "0-9"}, "val": {...}, "test": {...}},
   "threads"?, "records", "bootstrap_seed"? (1)}
  ```

  `starts` and `seeds` are written as `fp-run --starts` and `--seeds`; `horizon_days` becomes the records'
  `horizon_max_days`. Unknown fields are refused. Without `threads` a scorer runs on every core, so a
  `pbtb-opt` study sets it so that `workers` times `threads` stays under the PC's CPU limit.
- The last start of a split plus `horizon_max_days` is not later than the first start of the next split.
  The scorer refuses a spec that violates this.
- Request: `trial_id`, `params`, `split`, and optionally `stage`, `fidelity` and `seed`, which are accepted
  and ignored. `params` maps JSON pointers into the base config to values, as in `pbtb-bc`. Every trial
  runs the spec's seed list. Parameters that the trigger file fixes (rule 4 of section 9), and rules whose
  column the file lacks (rule 2), are refused, and so is a pointer under `/universe`: the spec's `coins`
  labels the records.
- Reply: `trial_id`, `split`, `objectives`, `n_events`, `provisional_runs`, `wall_ms`, `data_hash`,
  `code_version`; or `trial_id` and `error`. The reply carries no liquidation veto: liquidations are in the
  objectives.
- `objectives` is a nested object, `{"fp": {"<label>": {"d<H>": {"<metric>": number}}}}`, so that a study
  addresses a value as `fp.bear.d90.doubled`. Labels: `bear`, `bull`, `all`. H: 30, 90, 180.
  Metrics: `doubled`, `liquidated`, `ruined`, `open`, `dead`, `dipped`, `ev` (mean over seeds >= 1 of the
  per-seed value; seed 0 if it is the only seed), `doubled_min`, `doubled_max`, `dead_min`, `dead_max`
  (range over seeds >= 1), `doubled_lo`, `doubled_hi`, `dead_lo`, `dead_hi`, `ev_lo`, `ev_hi` (the interval
  of 8.2), `blocks`, and `n` (complete starts). A cell without complete starts, or with a horizon beyond
  `horizon_max_days`, is left out. A value the records cannot tell is `null`. Coins are pooled (section 7).
  `all` is always given, also when one label holds every start of the split and the report would leave it
  out as a repeat.
- `n_events` = first-leg entries summed over the trial's runs. `provisional_runs` = runs with
  `provisional = 1`. To count only trials with complete 1m matching, a study sets `pbtb-opt`'s
  `"require": {"provisional_runs": 0}`.
- Run records go to the records directory, one runs file per trial named `<split>_<config_id>_<trial_id>.csv`,
  with its meta beside it (`.meta.json`), since the meta's `triggers` block counts that trial's run-up
  checks. `pbtb-bt report --runs` reads them. They are not part of the reply.
- `data_hash` covers the end of the 1h data, the symbols, the risk-limit, trigger and labels files and
  whether funding is booked.
- Objective values are computed by the code of sections 5 to 8.

## 11. Known limits

1. Last price, not mark price, drives liquidation. This is pessimistic on wicks.
2. Every position is valued at its own adverse extreme of the minute, as if all extremes were reached
   together.
3. Liquidation takes the whole account. Bybit's partial liquidation is not modelled.
4. Risk-limit tiers and instrument rules are today's tables applied to all history. Symbols without a
   table use a flat 2%.
5. One account leverage applies to all symbols. Margin is checked when an order fills, not when it is
   placed.
6. A timed entry is not tested in its entry minute. This hides at most one minute of adverse move on a new
   position.
7. Market entries fill at the last trade price. The spread is modelled only through `slippage`.
8. Prices are not rounded to the tick size. A live bot rounds a limit price to the nearest tick. Here the
   unrounded level is compared, so an order whose tick price the bar only just reaches can stay unfilled:
   the level lies a fraction of a tick beyond that price, or equals it up to the last binary digit of the
   multiplication. In the six acceptance sets this was the first difference from the reference engine,
   which fills within 1e-7 of a level, at 6 events (4 of them exact touches). The order filled 1 to 10
   minutes later at the same price every time.
9. Hours without 1m data are resolved on 1h bars. Such runs are provisional. In such an hour a symbol's
   orders are decided once, its fills are booked after the other symbols' minutes, and the extra
   liquidation test puts every position at its extreme of the whole hour, so a liquidation comes earlier
   than a test minute by minute would find it, and often where there is none: in 13 such hours checked on
   the acceptance sets, 48 of the 59 runs that this test ended survived the hour once the real minutes of
   the held symbols were put in, and 25 of them changed their class at day 180. The opposite rule, which
   leaves a symbol on its hour bar at its last close until the hour ends (the reference engine's), did not
   see the liquidation of the other 11 in that hour and never saw it in 9 of them. Results on hour bars
   are therefore not used for conclusions: the minutes of every held symbol are fetched first.
10. A funding gap shorter than 8 hours is not detected.
11. Trigger detection is outside the backtest. A backtest is only as good as the trigger file's match with
    the live watch. The backtest's run-up low uses full 1m lows, the live desk uses snapshots and the 1m
    lows it has read, so the backtest refuses slightly more often near the limit.
12. passivbot-family ladders are not run by the engine. Their simulators write fp1 records and use the
    same report.
13. A fill is known at once here. A live bot learns of it and places the next orders within seconds. After a
    fill a scale-out's next part can fill in the same bar, and every other order decided after it rests from
    the next bar, placed at the fill's price (3.6). Three things differ from a live account. A re-add, or
    the first part of a new cycle, that the price reaches inside the bar of the fill is filled one bar later
    at the same price if that bar still reaches it, and not at all if it does not. A price that passes two
    levels within the seconds a live bot needs gives a maker fill at the second level here. A live bot with
    `exit.scale_out.rest_all` set to true rests every part at once and gets the same fill, so for it only
    the first and the third thing differ. A live bot without it places the second part only after those
    seconds: if the price is still beyond its level it fills at the market, at a better price than the
    level, and if the price has come back, as in a wick, it rests unfilled. The exits of a timed entry start
    with the next minute (9.7). The first and the third leave a fill out or book it later. For a live bot
    without it the second books the level in both of its cases, which is a worse price than that account's
    in a fast move and a fill that account does not get in a wick. On the exchange's trades in the
    acceptance record, of the parts booked here in the bar of the part before them about seven of ten fill
    at their level in the sequence of such a bot, more than one in five at a better price and about one in
    twenty not within the hour; followed over whole positions the sequence booked here ends below that one,
    by a few percent of equity over 90 to 180 days. None of the three books a price better than the level.
    Up to 0.2.33 an order decided after a fill was placed at the bar's close and a scale-out took one part
    per bar, which booked fills at closes beyond their level; the sizes are in the acceptance record. A
    search does not vary the step or the number of parts of a scale-out until the comparison of real and
    paper fills has measured what remains.
14. Inside a minute, events follow the order of 3.5 and not their true times. A timed entry can take a slot or
    margin that a take-profit of the same minute freed, even when the entry was due first, and a trigger is
    judged with the account of the minute's start. A time-limit exit is booked at the minute's close, after a
    timed entry of the same minute, so that entry cannot use the slot the exit frees. The live loop has the
    same order: it decides a time limit on closed minutes, so its exit goes out a few seconds after the close
    of the minute in which the limit falls. An add is tested before the take-profits and the time exits of its
    minute, so it cannot use the margin they free and fills a bar later. Symbols are taken in the order of
    their names, which has no meaning on the exchange: when two adds of one minute compete for the last
    margin, the name decides. In the six acceptance sets these were the first difference from the reference
    engine at 4, 5 and 1 events. A symbol with an adverse fill takes no profit in the same minute (3.5),
    although the price may have gone to the add first and to the new take-profit level afterwards. The
    exchange's trades in the acceptance record show the level touched after the add in three of ten such
    minutes and only before it in the rest, so the rule is right more often than a model that fills both, and
    it books the others a minute later or not at all.
15. A resting order fills as soon as the price touches its level. The queue at that price is not modelled,
    so a take-profit can fill here on a touch that would not have filled it on the exchange. For the same
    reason a resting order whose level equals the price of a minute without trades fills in that minute.
16. A delisted contract is settled at the close of its last 1h bar in the store. The exchange settles at
    the average index price of the last 30 minutes before the delisting and charges the trading fee, and
    the store may lack the last, partial hour. The contract can be entered here until its last bar,
    although the exchange may stop new positions earlier. In the acceptance sets the archive's last trade
    lies at most 1.1 hours before such a close (2 minutes at the median), and where it has trades after
    the store's last bar (4 symbols) the last one is within 0.22% of that bar's close.

## 12. Differences from the reference engine

Acceptance set A compares this backtest with an independent minute simulator (the reference engine) on 204
weekly starts. The reference engine differs from these rules in eleven places. Each was aligned on the
reference side, one at a time (the attribution ladder), and the closing run compares the backtest with the
reference engine at its last step.

| # | rule | reference engine | this backtest | aligned by |
|---|---|---|---|---|
| 1 | a symbol's data stops | closed at its last minute, taker | closed at the start of the first hour after its last bar, taker (3.10) | the close of 3.10 |
| 2 | scale-out parts | every part rests; one minute can fill all of them | up to 0.2.33 one part per bar; since 0.2.34 every part the bar reaches after a part fills (3.6), and none in a minute with an adverse fill (3.5) | up to 0.2.33 one fill per position and minute; since 0.2.34 no take-profit in a minute with a re-add |
| 3 | a level already passed when placed | fills at its own level as maker | the placement price as taker (3.6). Up to 0.2.33 an order was placed at the close of a bar that filled; since 0.2.34 an order that follows a fill is placed at the fill's price | up to 0.2.33 placement at the close of a bar that filled and at every hour's start; since 0.2.34 placement at the close after a refused add, and at an hour's start for orders that have met a bar |
| 4 | order inside a minute | by candle colour | adverse path first (3.5) | adverse path first |
| 5 | `held` | judged after the minute's fills | at the start of the trigger minute (9.5) | judged at the start of the minute |
| 6 | entry minute | the trigger's minute | the minute of `due_ts` (9.6) | entry at `due_ts` |
| 7 | margin | resting adds count as used notional, plus the fee; a refused add is dropped | open notional only; a refused add is not a fill and may be tried again (3.7) | the rule of 3.7 |
| 8 | hours on 1h bars | the hour bar is walked as the hour's last minute | one test at the hour's extremes, fills booked after the other symbols' minutes (3.8) | not aligned; an approximation of the hour test is used for the liquidation times only |
| 9 | data end | later | earlier | complete runs only (5) |
| 10 | already pending | no such rule | pending by times, whatever the slots (9.5) | the rule of 9.5 |
| 11 | a resting level touched | fills only beyond it; passed when placed at or beyond it | a touch fills; passed only when strictly beyond (3.6) | the rules of 3.6 |

Effect of each step inside the reference engine (equity at day 90 of runs alive in both, against the step
before; class changes at day 90 and day 180):

| rows | eq90 ratio, median | higher / lower / equal | class changes |
|---|---|---|---|
| 2 | 0.9932 | 42 / 88 / 10 | 7, 11 |
| 3 (fill at the open, an earlier approximation) | 1.0110 | 139 / 1 / 0 | 0, 4 |
| 4 | 1.0000 | 10 / 33 / 97 | 0, 1 |
| 5 and 6 | 1.0000 | 54 / 44 / 42 | 1, 4 |
| 7 | 1.0000 | 2 / 1 / 137 | 0, 0 |
| 8 (approximation) | 1.0000 | 0 / 0 / 140 | 0, 1 |

Closing run, at engine 0.2.29: six acceptance sets of 204 weekly starts each (acceptance set A and five more configurations),
every held coin-day on 1m bars built from the exchange's trade records, the backtest against the reference
engine with rows 1 to 7, 10 and 11 aligned and its minutes taken from the backtest's bars:

- same class in 1,164 of 1,164 comparisons at day 90 and in 1,086 of 1,086 at day 180;
- 226 of the 1,224 starts differ somewhere in their fills, and they begin at 16 distinct events, each in a
  class declared before the run: a level within 1e-7 of the bar's extreme (6, limit 8), a time-limit exit
  and an entry in the same minute (4, limit 14), an exit that frees margin for an add of the same minute
  (5, limit 14), two adds for the last margin taken in name order (1, limit 14). No other cause;
- equity at day 90 of the runs whose fills differ: the largest median ratio by event is 1.00006;
- the runs whose fills are identical book the same funding to within 0.0002% and the same entries, and the
  runs identical over the first 90 days have the same equity at day 90 to within 1e-4;
- of the liquidations in both, all fall in the same minute in five sets and 59 of 61 in the sixth (two
  entries of one instant sized apart);
- `hourly_hours`, `gap_hours`, `dropped_triggers` and `provisional` are 0 in every run.

The runs use the reference engine's flat 2% maintenance margin; they are acceptance runs, not results.
