# Status

Newest entry first: what changed, what was verified, next action.

## 2027-01-01 -- spike entries can refuse a 4-hour open-interest build-up

**Changed.** Workspace 0.2.42. Optional `entry.spike.max_oi_rise_240m` (a fraction): a trigger whose `oi_rise_240m` (the open interest at its 5-minute boundary over the one 240 minutes before, - 1) is at or above it is refused as `oi_buildup`, after every other rule, `squeeze` included. A missing rise passes at the trigger; the boundaries it lacks are read from the exchange's history as under `squeeze_guard`, with or without a guard, and the trigger is judged again when it comes due (`oi_buildup` on the `due` line; a rise still missing opens). Each trigger is judged alone and nothing is remembered for the symbol. The trigger line carries `oi_source` under the field as under a guard. A config that sets the field with `squeeze_guard.release` is refused; `fp-run` and `fp-serve` refuse any config with it. Without the field no trade decision changes; an engine before 0.2.42 refuses a config with it. Why: a paper test of leaving out jumps that follow a 4-hour build-up of open interest; the limit stays in runtime config.

**Verified.** Unit tests: the config's default, round trip, refusal of 0, a negative and a non-finite limit and of the field beside `release`; a rise above and at the limit refused and one just under it opened; a trigger without its 240-minute boundary asks the history without a guard and is refused when due on a filled rise above the limit, opens on one under it and opens while still missing; a trigger the guard also flags logs `squeeze` and a held symbol `held`; a due jump the guard flags on the filled boundaries logs `squeeze`, one it does not flag `oi_buildup`; a later jump of the same symbol under the limit opens; `fp-run` refuses the field.

**Next.** Image; only the paper bot made for the test sets the field.

## 2026-12-31 -- the squeeze guard can judge the snapshot's own index

**Changed.** Workspace 0.2.41. Optional `entry.spike.squeeze_guard.index`: `before_minute` (the default) judges the trigger's price against the index last seen before its minute (`index_discount`), as up to 0.2.40; `snapshot` judges it against the index of the trigger's own snapshot (`index_discount_now`). A trigger judged again at due keeps the discount of its own snapshot. Lines with `squeeze_flagged` carry `squeeze_index`. The open-interest rule, `release`, the saved state and the refusal name do not change; a `defer` line and the saved deferral hold `index_discount` under either choice. Without the field no trade decision changes; an engine before 0.2.41 refuses a config with it.

**Verified.** Unit tests: each choice judges only its own discount, at and just short of the limit; a snapshot without an index price does not flag; the rise still gates; the config's default, round trip and refusal of an unknown value; a paper trigger that only the snapshot's index flags, under each choice and without a guard; a due jump judged by its trigger's snapshot while the index moves after it; a jump `release` holds back under `snapshot` logs and saves the discount before its minute.

**Next.** Image; the owner decides which bot sets the field.

## 2026-12-30 -- spike entries can require a 14-day turnover

**Changed.** Workspace 0.2.40. Optional `entry.spike.min_turnover_14d` (USDT): a trigger, a due jump and a `release` are refused as `turnover` when the coin's median daily turnover over 14 days is lower or unknown; what a start reads does not depend on it. The figure comes from `derived/bybit/turnover_14d.json` in the bucket `MARKET_BUCKET` names, loaded with the symbol table by a spike bot whose task sets the variable, which only the paper line's does (`docs/DESIGN.md`, Known limits). Every trigger line carries `turnover_14d` and `turnover_asof`, with or without the field. A trigger line also carries `oi_rise_5m_now`, the open interest of its snapshot over that of one about 5 minutes (285 to 315 s) before, - 1, where the bot has a snapshot that old, left out otherwise; it judges nothing and is there for the squeeze-guard work. `fp-run` and `fp-serve` refuse a config with `min_turnover_14d`. Without the field no trade decision changes; an engine before 0.2.40 refuses a config with it. Why: the turnover floor under paper test becomes a config value fed by a table the cloud keeps, so a floor bot differs from its control by that value alone; the threshold stays in runtime config.

**Verified.** Unit tests: the floor at, under and over the value, a coin missing or null in the table, no table; a table reloaded between trigger and due; a release; the same symbols read at a start with and without the floor; a failed reload keeping the last table; the 3-day edge; the config's bounds; the trigger file's refusal; `oi_rise_5m_now` at the edges of its window, without history and with no open interest. Not seen yet: a read of the real object.

**Next.** The paper line's task definition with `MARKET_BUCKET` and the image; check `turnover_asof` on a trigger line before a bot sets the field.

## 2026-12-29 -- a scale-out rests one part or all of them, by config

**Changed.** Workspace 0.2.39. New optional `exit.scale_out.rest_all`, default false: one take-profit part rests at a time, as up to 0.2.37; true is what 0.2.38 did for every config. 0.2.38 ran on no bot. An engine before 0.2.39 refuses a config with the field. Why: the owner, told that the old sequence sometimes earns more in a fast fall, asked for both to be selectable (12-29).

**Verified.** Backtest: 800 runs on random minute and hour bars give the same report byte for byte with the field, without it, and on 0.2.37. The live tests of 0.2.37 pass unchanged without the field; those of 0.2.38 pass with it. Not seen yet on a real account: several closes beside the conditional stop.

**Next.** Image; the owner decides which bot sets it and when. When a real bot changes, record the restart's time here: the 12-30 comparison of real and paper fills is split at it.

## 2026-12-28 -- a scale-out rests every part at once

**Changed.** Workspace 0.2.38. `decide()` emits every `exit.scale_out` part still to come, not only the next, each sized as if the ones before it had filled. A live bot thus has all its take-profits on the book from the entry on: a part's fill leaves the later ones as they rest, a re-add cancels them and places the full set at the new average, and while a part is filled in part none of the closes changes. Why: the owner's request of 12-28; the levels are fixed at the entry, and a dip through two levels that came back within the ~3.4 s a bot needed to place the next part filled only the first. The price of it: in a fall that stays below the later levels those parts now fill at their levels, where the old sequence bought them at the market, lower.

**Verified.** Backtest results do not change: 800 runs on random minute and hour bars (48,869 fills, 9,728 of them a part taken in the bar of the part before) give the same report byte for byte as 0.2.37. Unit tests: part sizes add up to the position and stay the same after a fill, a position too small to split; live, two parts filled between two passes with the second only in part, a re-add that replaces every part, a restart from a single resting part, the stop's fill cancelling what is left. Not seen yet on a real account: several closes beside the conditional stop.

**Next.** Image; the owner restarts the real-money bot; superseded by the entry above.

## 2026-12-28 -- paper spike bots refuse symbols scheduled to delist

**Changed.** Workspace 0.2.37, `engine-live` only. A paper `entry.spike` bot reads which perpetuals the exchange has scheduled to delist (the instrument list's `deliveryTime`, set from the notice on) at each hour and every 5 minutes between, and refuses a due jump or a release on one of them as `delisting`. Why: the owner's rule of 12-28 that a paper bot opens only what the real account can open; Bybit's contract rules (Art. 18.2, 2025-12-01) close a delisting symbol to accounts without a position in it from the notice on. Real accounts are unchanged: the exchange refuses such an order itself.

**Verified.** Unit tests: the instrument parse keeps a perpetual's delisting time and ignores futures; a due jump on a scheduled symbol is refused while another symbol opens, and a release on one is refused. Not verified yet: that `deliveryTime` is set at the moment of the notice. The 12-28 pull had no symbol between notice and delisting; the market recorder's instrument pages (`bybit/instruments`) will show it at the next notice.

## 2026-12-28 -- squeeze guard: one step's open-interest reads stop after 3 seconds

**Changed.** Workspace 0.2.36, `engine-live` only. The open-interest history reads of one step (one per pending guarded trigger that lacks a boundary, one symbol after another) had a 5-second limit each and none in all: ten slow symbols could hold the loop, and with it fills and order updates, for about 50 seconds. A round now stops after 3 seconds; each read gets what is left, at most 5 seconds; a symbol the round did not reach, or whose read the round cut short after an earlier read, is asked at the next step; a round's first read that runs out the round counts as slow. Why: the abot thread's review of 0.2.35.

**Verified.** The paper test of the history fill checks that a symbol marked not asked is asked again; the round's deadline itself has no test (it needs a slow exchange); gate green.

**Next.** Ships with the next engine image; no separate rollout.

## 2026-12-28 -- squeeze guard: open interest from the history after a start; paper `release`

**Changed.** Workspace 0.2.35; nothing changes without `entry.spike.squeeze_guard`, and `decide()` and the backtest do not change. (1) A pending trigger whose open-interest rise lacked a 5-minute boundary (the ~35 minutes after a start, 4 hours for the 240-minute rise) has the missing boundaries read once from `/v5/market/open-interest` (5min) before it comes due; only rows stamped exactly at a boundary count, a 0 is missing, a failed or slow read leaves it missing, and the entry never waits. At due the guard judges it again on the filled rises (`refused` `squeeze` on the `due` line). Lines carry `oi_source`. (2) `squeeze_guard.release` {`min_funding`, `max_wait_hours`}, paper only (a real key refuses it at start): a flagged trigger is deferred, one per symbol, saved in the state; the first published settlement after the trigger at or above `min_funding` releases it, judged on every entry rule but the guard with the values of that moment, opened at the market at once or dropped without a second try; past the wait it expires; a release that fell while the bot was down counts up to 60 minutes late and is `missed` after. Lines `defer`, `release`, `expire`; fills of a released position carry `released`. Why: kk 12-27 (the blind time after a start; the release paper bot); definitions in the squeeze thread's SPEC_engine_guard.md Addenda 2 and 3.

**Verified.** Unit tests: exact-stamp fill, zero and neighbour rows ignored, own boundaries kept, sources; a paper trigger refused at due on a filled boundary and opened without one; the open-interest parse; first qualifying settlement, one at exactly the trigger time not counting, the read schedule, one deferral per symbol, drop without a second try, expiry, a restart with a deferral, a late and a missed release, the real-key refusal and the validation.

**Next.** Image; the release paper bot starts after the 12-30 comparison; abot switches to this build for the blind-time fix.

## 2026-12-27 -- orders after a fill rest from its price; a scale-out takes every part a candle reaches

**Changed.** Workspace 0.2.34; the backtest's and paper's fills change, `decide()` and live do not. An order re-planned because its symbol filled is placed at that fill's price before slippage and jitter (a timed entry's exits: its `due_price`), not at the bar's close; after a refused add or a timed exit move it stays the close. A placement that has not met a bar is carried over the hour's start (backtest `Sim::carry`, paper keeps it through `on_hour`). When a scale-out part fills, the next part is planned at once on the reduced position and matched against the rest of the same candle (`matching::further_parts`): placed at the part's fill price, it fills there as taker when that price is already past its level, else at its level as maker when the candle reaches it; this repeats until a part is not reached or the position is closed. The re-add and stop planned at that moment rest from the next candle. FIRST_PASSAGE 3.5, 3.6, 9.7, limits 13 and 14 and section 12 rows 2 and 3 take the seventh-round text (planning ruling on the matching change). Why: live places the next orders seconds after a fill, so one part per bar and placement at the close booked fills at closes beyond their level, most at small steps (2/4/6%) (A3.15); kk chose to fix the engine before study S1 (12-27).

**Verified.** New backtest tests: a minute through two parts takes both and not the re-add its high passes; an hour bar through every part closes the position; a trigger entry's take-profit rests from its due price; a re-add rests from the part that planned it; a take-profit planned by an add rests from the add; a fill in an hour's last minute places the next hour's orders; a closed position's fill price does not place the next position's orders. The last four of the first six fail on the 0.2.33 code. Paper: an add in an hour's last minute keeps its placement through `on_hour` and the take-profit fills at its level as maker; a spike test takes both parts in the minute that reaches them. `part_in_bar` (maker and taker) and `last_take_profit` unit tests. The refused-add retry and the timed-exit move tests are unchanged. Engine clippy and tests pass.

**Next.** Rerun on the merge commit (six acceptance sets against the reference twin, P4, P5, P7, P2 pairs) for the "Re-acceptance at 0.2.34" paragraph; rerun the console backtest curves of the spike templates.

## 2026-12-27 -- live: a scale-out part filled in several executions is one part

**Changed.** Workspace 0.2.33: `engine-live`, and `Account::extend_close` in `engine-core`, which only it calls. A real order can fill in several executions; each one counted as a whole `exit.scale_out` part, so the next level was skipped, and the rest of a part filled in part was cancelled. `closing_orders` in `engine_live_state.json` (absent in older state) names the orders behind the partial closes since the last opening or add order: a further execution of one adds to `reduced_qty` and not to `reductions`, and while its rest is open it keeps its price and the next part waits. The re-add rests for what has filled so far; when it fills, the rest is cancelled and the parts restart. The stop follows the whole position throughout. Backtest and paper fill a part whole and are unchanged. Why: a real take-profit of 671 filled as 208 + 463 and the second level was never placed.

**Verified.** Tests: two executions in one pass, a rest kept over a pass and a restart, the re-add filling first, a re-add filled in two executions around a partly filled part, a rest cancelled from outside; the first two fail without the change.

**Next.** Image, then the owner restarts the real-money bot; check the first part that fills in several executions.

## 2026-12-27 -- recorder: 1000 levels a minute for the hot symbols

**Changed.** The first `bybit/orderbook` round of each minute asks for 1000 levels a side instead of 200; the other five stay at 200. No request is added. Workspace stays 0.2.31. Why: 200 levels ended 2-14 % from the price on the 15 hottest coins (MOVE 4.8 %), short of the asks a squeeze runs through; 1000 reached 12-90 %.

**Verified.** Unit test: rounds 0 and 6 of twelve are deep. Measured from the PC on those coins: about 2.0 KB per 200-level book and 7.6 KB per 1000-level one after gzip, so about 8 MB a day more per hot symbol; 1000 levels every ten seconds would add about 48 MB.

**Next.** Rebuild the recorder image and redeploy; check the task's memory, CPU and bytes per flush.

## 2026-12-27 -- entry.spike can refuse a jump far under its index while open interest rises

**Changed.** Workspace 0.2.31. Optional `entry.spike.squeeze_guard` (`max_index_discount`, optional `min_oi_rise_30m`) refuses a trigger as `squeeze` when the price is at least that fraction under the index price last seen before the trigger's minute and, when set, the open interest at the trigger's 5-minute boundary rose that much over 30 minutes. A value the bot has not seen yet (after a start) does not refuse. The tickers the live loop already polls now carry `indexPrice` and `openInterest`; `SqueezeMarks` keeps them per symbol. Every trigger line in `engine_spikes/` carries `index_discount`, `index_discount_now`, `oi_rise_30m` and `oi_rise_240m`, with or without the guard. `fp-run` refuses a config with the guard: the trigger files have no index or open interest. Without the block no trade decision changes. Why: Fable's squeeze-guard spec (12-27; thresholds stay in runtime config).

**Verified.** Unit tests on the minute and 5-minute boundaries, missing values and the flag; a paper test refuses a jump 7.7% under its index with the guard and opens it without; the ticker parse; fp-run's refusal. Engine clippy and tests pass.

**Next.** A paper bot with the guard on, beside the Mark S. paper bot it copies; the forward log's flag share against the tested ~6%.

## 2026-12-27 -- recorder: order book depth

**Changed.** `pbtb-rec` keeps order books, which Bybit does not serve afterwards. `bybit/depth`: every perpetual each two minutes, summed into eight distance bands per side. `bybit/orderbook`: the whole 200 levels every ten seconds for at most 20 hot symbols (a move of 3 % in 5 min, 6 % in 1 h or 20 % in 24 h, or funding of 0.3 % either way; kept for an hour after). About 11 requests a second at most on average, against Bybit's 120 per IP; HTTP 403 / 429 or retCode 10006 / 10018 pauses all book requests for 15 minutes and writes a `gaps` row, because the live bots share the IP; ticker silence during that pause does not restart the task. Neither dataset is required by `health`: missing books must not restart the liquidation stream. Workspace stays 0.2.30 (no scorer code). Why: how thin a small coin's book gets in a pump decides how much capital a short can run, and nothing recorded it.

**Verified.** Unit tests: bands, `null` past a cut-off book, each hot trigger, the hold and the cap, the rate-limit error. Against a local stand-in for Bybit (910 symbols, 20 hot, three minutes, no TLS): 1.6 s CPU, 15 MB peak RSS; with 300 ms per answer a sweep still takes 100 s, and a 403 stops both loops within the requests in flight and writes the `gaps` row. One real sweep of 910 books from the PC: no failure, 56 KB of summaries after gzip, about 1.9 KB per whole book.

**Next.** Rebuild the recorder image and redeploy the service; check row counts, the task's CPU and memory, and that no `bybit rate limit` line appears.

## 2026-12-27 -- example configs carry neutral names and made-up values

**Changed.** Fixtures and docs only; workspace stays 0.2.30. `configs/passive_income.json`, `passive_income_scan.json` and `top_trading.json` become `example_short_ladder.json`, `example_short_scan.json` and `example_long_grid.json` with new take-profits and some new distances and multiples. Kept because tests pin them: the long grid's 0.6 USDT first order and 60 legs, its DOGE/ONDO/HYPE symbols, the short ladder's first-leg multiple 1.0 and 9 legs; the tests that load them and the configs README follow, DESIGN.md, the BC scorer's leader id, root test literals (`botconfig.rs`, `add_bot.rs`, `mcp_tools.rs`) and a `terraform.tfvars` comment name no account. Why: tuned or copied values stay out of the repo; these files are format examples and test fixtures.

**Verified.** Engine tests pass; engine gate green.

**Next.** Older STATUS entries keep their names as history.

## 2026-12-27 -- fp1 invariant tests: longer horizons and repeated runs

**Changed.** Tests only; workspace stays 0.2.30 and no non-test code changes, so records made at 1f8ed70 keep their `code_version`. A first-passage test draws 2,000 runs with random first-event times (ties included) and checks that a run doubled or liquidated by 30, 60 or 90 days is so at every later horizon, in the same class. An fp-run test writes the same plan four times (default threads twice, 1 and 3 threads) and requires byte-identical `runs.csv`, `meta.json` and fills. The fp-run fixture moves into two helpers that both tests use. Why: two of the plan's six invariants had no test (gate 3, before the first study's final list).

**Verified.** Both tests pass; engine gate green.

**Next.** Remove the leader names and copied values that current docs, configs and test fixtures still carry.

## 2026-12-26 -- fp1 sixth round: gap hours after a lagging store's end

**Changed.** Workspace 0.2.30. A held hour with no bar counts in `gap_hours` also after the last bar of a symbol that is not in `ended_symbols` (a store that may only lag), so such a run is provisional (`docs/FIRST_PASSAGE.md` 3.8). FIRST_PASSAGE sections 2 (1m bars from trade records), 3.6 (a level is compared as computed), 3.8 and limits 8, 14 and 16 take the sixth round, section 12 the closing run on complete minutes. Three spike-entry test fixtures carry made-up values, and older entries below no longer name the copied spike-short program or the two band and cadence long programs. Why: the gate-2 closing ruling.

**Verified.** Sim tests: hours after a lagging symbol's last bar are gaps, none after a stopped one's; a last bar that ends exactly `stale_close_hours` before the data end is not stopped, one an hour earlier is. fp-run test: `ended_symbols` lists a symbol that stopped before the starts. Engine gate green.

**Next.** Rebuild the acceptance minutes with the fixed builder, rerun the six sets, then the design of the first study (gate 3).

## 2026-12-26 -- fp1 fifth round: delisting tolerance, slippage, dropped triggers

**Changed.** Workspace 0.2.29. A symbol counts as stopped (`docs/FIRST_PASSAGE.md` 3.10) only when its last 1h bar ends more than `stale_close_hours` before the data does, so a store that only lags is not closed; `meta.json` lists the stopped symbols with the open time of their last 1h bar (`ended_symbols`), for the data build to confirm against the public archive. Stale and delisting closes pay the slippage of 3.6, and their fills carry the new `Reason::StaleClose`. A trigger whose symbol has no bars at all is counted, as one without a 1h bar in its due hour already was, in `dropped_triggers`. FIRST_PASSAGE sections 2, 3, 4.2, 8, 9 and 11 take the fifth round of the rules, section 12 the closing run after the 3.10 close. Why: the gate-2 ruling on the acceptance sets.

**Verified.** Sim tests: a delisting close at the next hour with slippage and its reason, none when the data ends within `stale_close_hours`; a trigger at or before an earlier one's due time is pending, one a millisecond later is not. a trigger on a symbol without bars is counted in `dropped_triggers`. fp-run test checks `ended_symbols`. Engine gate green.

**Next.** 1m bars for every held coin-day of the six acceptance sets from the public trade archive, the reference side's step E, and a rerun of the six sets for the gate.

## 2026-12-26 -- paper funding and liquidation leave a record

**Changed.** Workspace 0.2.28. Each funding settlement a paper bot pays is a row of `engine_funding/<day>.jsonl` (time, side, quantity, price, rate, paid), so the console can list it and the return curve counts it; what is paid, and when, is unchanged. A paper liquidation closes the positions at prices that leave nothing, with fills of the new `Reason::Liquidation`, and exits 32, not the restart limit's 30. A real account is unchanged. Why: kk wants both visible in the trade history (12-26).

**Verified.** Unit tests: a row per settlement that sums to the balance change; a two-position liquidation whose fills take the balance to zero.

**Next.** Rows for settlements paid before this version are written once from the task logs.

## 2026-12-26 -- a real account is followed during the start's reads

**Changed.** Workspace 0.2.27. Under `entry.spike` a real account's start reads the run-up hours and the last window of minutes in parts of about 3 s, one per pass, so fills are taken into the account and take-profits, re-adds and stops follow them meanwhile; each pass takes the held symbols' prices from a snapshot, without which a new position gets no stop. The reads were one block of 5 to 6 minutes inside the first pass. Entries still wait for the end of the reads, which take somewhat longer in all. Paper reads in one block as before: it matches the minutes closed meanwhile afterwards. Why: at a restart with positions on 12-26 a take-profit filled at once, and its re-add stayed on the exchange for 5 minutes, where a fill would have reopened the position without a stop.

**Verified.** A pass over a fake account and a local market server: the first pass leaves reads to do, a position filled at the start gets its stop in the second pass, before the reads go on, and the reads end with every symbol read and no entry sent before.

**Next.** Image, a paper restart on it, then the real account at a restart its owner chooses; time its start and look for a fill handled during the reads.

## 2026-12-26 -- fp1 corrections from acceptance set A

**Changed.** Workspace 0.2.26. A trigger is pending only while an earlier accepted trigger of its symbol is not yet due (`due_ts >= ts`), whatever the slots (`docs/FIRST_PASSAGE.md` 9.5). A held symbol whose bars end before the data does is closed at its last close at the start of the next hour (3.10), as the exchange settles a delisted contract; `stale_close_hours` covers gaps only. A bar whose adverse fills are all margin-rejected openings is matched again without them, so its take-profits fill (3.5, 3.7), in the minute walk and on hour bars. `pbtb-bt fp-run --fills <dir>` writes every run's fills. `FIRST_PASSAGE.md` gains the fourth-round rules and section 12 (differences from the reference engine).

**Verified.** Three new sim tests and the fp-run test; engine gate green. Acceptance set A closing run (204 Mondays) against the aligned reference engine: same class 192/194 at day 90 and 181/181 at day 180; no bar of set A took a profit after a rejected add. The acceptance closed later, at 0.2.29 on complete minutes (`FIRST_PASSAGE.md` 12).

**Next.** The other acceptance sets at the same step.

## 2026-12-26 -- resident first-passage scorer for pbtb-opt

**Changed.** Workspace 0.2.25. `pbtb-bt fp-serve --spec <spec.json>` (`docs/FIRST_PASSAGE.md` section 10) loads the data once and answers JSONL trials as `pbtb-bc serve` does: `params` (JSON pointers into the base config) run over the split's starts and seeds through the same code as `fp-run`, the records go to the spec's directory, and the reply carries `objectives.fp.<label>.d<H>.<metric>` from the report code (`build_report`, coins pooled), `n_events` (first-leg entries), `provisional_runs`, `wall_ms`, `data_hash` and `code_version`. The spec is refused when a split's last start plus the horizon passes the next split's first start; a trial is refused when it changes a watch parameter of the trigger file or turns on a rule whose column the file lacks. `set_pointer` moved to `engine-core` (`domain::strategy`) so both scorers patch configs the same way; `fp-run`'s parameter and data loading are shared with the scorer.

**Verified.** Unit tests: a trial over two starts and two seeds answers `fp.bear.d30` and `fp.all.d30` (doubled 1, n 2), leaves out the 90-day cell the data cannot complete, counts entries and provisional runs, and writes its runs file and meta; an unknown split and a bad pointer are errors; overlapping splits and an unknown split name are refused.

**Next.** The copied short leader's data (tiers, funding, trigger file) on the PC and the acceptance runs against the old simulators; differences a declared definition does not explain go to Fable.

## 2026-12-26 -- spike entries from a trigger file in the backtest

**Changed.** Workspace 0.2.24. The backtest takes `entry.spike` jumps from a trigger file (`docs/FIRST_PASSAGE.md` section 9): `pbtb-bt fp-run --triggers <triggers.csv>` with `triggers.meta.json` beside it. A row is judged at the start of its minute by the shared `refusal` (held or pending symbols skipped; run-up low from the backtest's own 1h bars and the trigger hour's 1m candles, counted in `runup_checks_without_minutes` when the hour has none) and opens in its due minute after the liquidation test, through `spike_entries` at `due_price` (taker, slippage, jitter keyed by the trigger's time); exits rest from that minute's close. A trigger whose due hour has no 1h bar is dropped and counted (`dropped_triggers`, which makes the record provisional). fp-run refuses a file whose `watch` parameters differ from the config's, or that lacks a column a turned-on rule needs; the meta gets `triggers` (sha256, run-up checks without minutes) and `checks.timed_entry = after_test`. `pbtb-bt backtest` still refuses spike configs. Paper and live are unchanged.

**Verified.** Unit tests: an entry at its due price whose take-profit waits for the next minute although the due minute's candle reached it; a pending symbol skips a second trigger; jitter keyed by the trigger time; `min_change_24h` with a known and an unknown change; `max_runup` refusing and passing; a run-up check without minutes counted; a due hour without a bar dropped; an entry due on a symbol without the hour's minutes opening after the hour, not valued at the previous close during the walk; a meta whose `rise` or `minute_lows_above` differs refused; triggers refused without `entry.spike`; the file parser's facts, flags, empty cells and refused columns.

**Next.** The resident scorer for pbtb-opt (section 10), then the acceptance runs against the old simulators.

## 2026-12-26 -- fp1 runner: many starts and seeds into runs.csv

**Changed.** Workspace 0.2.23. `pbtb-bt fp-run` runs one config from every Monday of a range (or a list of starts) and every jitter seed, in parallel, and writes `runs.csv` + `meta.json` in fp1 form (`docs/FIRST_PASSAGE.md` 4.1, 4.2), which `pbtb-bt report` reads. Each run warms up on a fixed `--warmup-days` window (`SimParams::warmup_ms`) and ends at the horizon or the end of the data (`end_reason`). Seeds >= 1 move each first leg's fill price by the 3.9 jitter (`SimParams::jitter_seed`, BLAKE2b-8, identical to the Python reference). Symbols without a tier table use 0.02 and are listed in the meta. `max_leverage` is required. `config_id` hashes the config, every simulation parameter but start, end and seed, the tier file and whether funding is booked; repeated starts and seeds run once, and listed starts must be Mondays 00:00 UTC; bars load to the end of the store, so a run's counts do not depend on the other starts. Spike entries still need the trigger-file path (next PR).

**Verified.** Unit tests: jitter equals Python's `blake2b(digest_size=8)` values; a fixed warm-up ignores older bars (and without it they matter); a record's event times, snapshots, end and provisional flag; written files parse with the report's reader; config id independent of key order.

**Next.** Spike entries from a trigger file (section 9).

## 2026-12-26 -- backtest: liquidation before take-profits, first-passage events

**Changed.** Workspace 0.2.22. Inside a bar (1m or 1h) the backtest now fills the adverse path, tests liquidation, then takes profits and applies replay fills: a take-profit in the bar that liquidates no longer rescues the run (`docs/FIRST_PASSAGE.md` 3.5). The report gains the first-passage events at close equity (`t_150`, `t_200`, `t_300`, `t_ruin`, `min_eq_pre200`), the `killer` of a liquidation, and the counters `adds`, `stops`, `time_exits`, `skipped_min_qty`, `held_hours`, `hourly_hours`, `gap_hours`, `no_funding_positions`. `decide()`, the matcher, paper and live are unchanged. Why: step 2 of the doubling-vs-liquidation scorer (kk 12-25).

**Verified.** Unit tests: a take-profit and a liquidating extreme in one bar liquidate on 1h and 1m; multiples and ruin stamped at the closing minute, intrabar extremes ignored; killer; hour counters with a gap and a last bar; resting adds below `min_qty` counted when reached; funding gaps counted once. All earlier backtest tests pass unchanged.

**Next.** The multi-start runner writing fp1 records (fixed warm-up, data-end clip, jitter, 2% fallback rate in meta).

## 2026-12-26 -- fp1 report: pooling over coins, second-round rules

**Changed.** Workspace 0.2.21. `pbtb-bt report --pool-coins` pools the coins of one config id into one cell (shares over runs, ratio-of-sums interval, coins named). The second round of `docs/FIRST_PASSAGE.md` rules: header columns that are absent count as missing; malformed rows, `nan`/`inf` and a malformed `missing_columns` are refused; cells without seed 0 or without complete starts print n/a; the interval RNG depends only on the base seed, H, W and the starts, so A - B and B - A give exactly opposite bounds; pairs count weeks from the first common start and use the seeds every paired start has; W and blocks are printed for cells and pairs; jitter `none` groups as the standard jitter and grouping no longer depends on file order. Third round: a horizon beyond a file's `horizon_max_days` prints n/a with the reason (`capital` and `horizon_max_days` are required in the meta); a seeded file with jitter `none` gets a table of its own; required columns cannot be listed as missing and a repeated header column is refused; `t_liq_ms` missing replaces the killer list with a note and missing hour columns print hourly n/a; pooled cells name only coins with complete runs and print incomplete runs; pooled pairs pair on (coin, start, seed) and name the coins compared; a comparison without pairs prints n/a; `--config`, `--coins` and `--pair` names that match no run are refused; sums run in key order and tables sort by their key, so row and file order cannot change the output. The sample report's numbers do not change except the interval bounds (new RNG key).

**Next.** Step 2 (minute events in the backtest core).

## 2026-12-25 -- one report for doubling-before-liquidation

**Changed.** Workspace 0.2.20. `docs/FIRST_PASSAGE.md` (fp1) fixes the definitions and files every first-passage simulator writes: per-run facts in `runs.csv` + `meta.json`, no outcome classes. `engine-core::usecase::first_passage` is the only implementation of the classes (doubled / liquidated / ruined / open, tie = liquidated), dead / dipped / ev, seed ranges, the circular block bootstrap, paired comparisons and the killer list. `pbtb-bt report` reads any simulator's files and never pools files whose definitions differ; `pbtb-bt regime-labels` writes the shared bull/bear file from BTCUSDT daily closes of the day before each start. The backtest itself is unchanged. Why: five simulators had counted the same thing five ways (plan approved by kk 12-25, both steps).

**Verified.** Unit tests for the classes, completeness, intervals, labels and pairing. Old tables of two programs, converted outside the repo, reproduce their published counts.

**Next.** Step 2: the backtest writes fp1 records itself (minute events, entry-minute rule, fixed warm-up, jitter), the multi-start runner, spike entries from a trigger file, the resident scorer.

## 2026-12-25 -- spike delay counts from the snapshot mark

**Changed.** Workspace 0.2.19. On paper a trigger is due `delay_seconds` after the `check_seconds` mark its snapshot was taken for, not after the millisecond the snapshot answered; a real account, whose passes are off the marks, keeps counting from the pass. Why: day-1 reconciliation (extraction thread) found that with the answer's own time, a check two marks on came due only if it answered later than the trigger did, so about half the entries waited a third mark (TRUST 8.97 s, INIT 6.05 s). The replay and the live paper then drift apart by a snapshot.

**Verified.** Unit test: a trigger answered 91 ms past its mark is due two marks on. Compat backtest of an existing long ladder identical.

## 2026-12-25 -- real accounts take spike entries and exchange-side stops

**Changed.** Workspace 0.2.18. `engine-live` on a real key no longer refuses `entry.spike`, `exit.scale_out` or `exit.stop_loss`. Spike signals run through `SpikeDesk`, shared with paper, so both judge the same snapshots alike. The stop rests on Bybit as a conditional market order per held position; a price past it for 5 s with the position still held closes it at the market. `pb-exchange-bybit` gains `create_stops` / `fetch_stops` (defaults refuse). Still refused live: `add_mode: scan`, band / pullback, no symbols without spike. Why: a candidate spike rule has to be able to run on a real account; whether it gets real money is decided after a paper comparison.

**Verified.** Fake-exchange tests: a spike opens at the market, its first part and stop are placed, the stop follows the held size, a triggered stop flattens and cancels the rest, a stop that did not fire is backed by a market close, nothing opens while the exchange differs. Compat backtest of an existing long ladder identical.

**Next.** Paper first; no bot has `live.real_money` with these rules.

## 2026-12-24 -- run-up rule reads a late symbol's hour bars at its trigger

**Changed.** Workspace 0.2.17. Under `max_runup`, a trigger on a symbol without hour bars (it passed the table only after the start) has them read right after the snapshot, and the rule is judged again at `due` (refused `runup` there). Trigger lines carry `runup_hours`. Why: otherwise such a symbol's low stands too high for 14 days after each restart, so signals the rule should skip get in (extraction thread).

**Verified.** Unit test: a trigger passed on snapshots alone is refused at due once the hour bars arrive.

## 2026-12-24 -- spike entry can skip coins that already ran up

**Changed.** Workspace 0.2.16. `entry.spike.max_runup` {days, limit} (default off): a jump is refused (`runup`) when the trigger price stands `limit` or more above the symbol's low over the `days` before the trigger's minute. A start reads that span of hour bars (one request each, 250 ms apart) for symbols held or passing the table; snapshots and minute bars extend it, folded per hour. Trigger lines carry `runup_low`. Why: a bear-start test of a stop variant had fewer 90-day liquidations with such a rule; the threshold was found on the same history, so a paper twin tests it forward.

**Verified.** Unit tests for the lows (hour/minute fold, span, trigger minute excluded) and a refused jump in paper.

## 2026-12-24 -- spike log records stop touches and time limits

**Changed.** Workspace 0.2.15. A spike paper bot also writes to `engine_spikes/`, once per position per run, the first snapshot at which a held symbol reached its resting stop (`kind` `stop`, the trigger in `stop`) or its `max_hold_hours` (`time_limit`), with the best bid and ask. Why: paper fills these on 1m bars; whether the stop variant can take real money depends on what a real close would have met (extraction thread).

**Verified.** Unit test for one stop touch and one time limit per position.

## 2026-12-24 -- spike start reads fewer bars, slower

**Changed.** Workspace 0.2.14. A spike bot's start reads the minute bars only of symbols held or passing the table's rules (`static_refusal`: circulating ratio, copy trading, crypto), at least 250 ms apart. Why: a spike paper bot's restart at 15:00 UTC read 841 symbols at the client pace and drew 13 `Too many visits` answers from Bybit, whose public limit is per IP and shared with the live bots behind the NAT (other bots were restarting then too).

**Verified.** Engine tests, `static_refusal` unit test.

## 2026-12-24 -- spike bar reads put openable symbols first

**Changed.** Workspace 0.2.13. When a tick's minute-bar reads exceed one check, symbols not held whose spike rules pass are read first, and the tick logs `spike minute bars deferred`; with room every candidate is still read, so held and refused jumps keep triggering (and latching) as the replay's do. Why: in a market-wide move (2026-12-05 10:37 UTC) 437 symbols stood 3% over their low at once, 257 of them passing the rules (extraction thread, `t13_gate.csv`). Paper still has no margin test on spike entries and re-adds; the replay refuses them when margin runs out.

**Verified.** Engine tests; the threshold 0.03 loses 1 of 1,283 replay triggers against no threshold (`t13_gate.csv`).

## 2026-12-24 -- spike window lows from minute bars

**Changed.** Workspace 0.2.12. `entry.spike.minute_lows_above` (default off): symbols at least that far above their snapshot low get the completed one-minute bars of the window, read once a minute each, and their lows count in the window's low; a start reads the last window of bars of every listed symbol, so the watch triggers from its second snapshot, never on a jump already standing. Why: the extraction thread measured that snapshots alone find 89% of the replay's triggers within 60 s, snapshots plus minute lows 98%.

**Verified.** Unit tests for the bar low and the seeded start.

## 2026-12-24 -- backtest: liquidation inside the hour, leverage limit, balance curve

**Changed.** Workspace 0.2.11. `pbtb-bt` checks liquidation and the intrabar drawdown each minute while every held symbol has 1m candles, and takes an optional `max_leverage` in `--params` (`docs/DESIGN.md`, Execution). `equity.csv` has two more columns, `balance` and `low` (the hour's lowest equity). A run can therefore end in a liquidation, or show a deeper drawdown, that an hourly check missed; the decision step, paper and real accounts are unchanged. Why: a ladder that filled about 200 times its equity in a two-minute crash and closed on the rebound was booked as a large win. `scripts/backtest_engine_templates.py` builds the web console's backtest curves from these runs.

Backtest numbers from before this entry are void when their window holds such a crash (2026-08-22 05:10 UTC on ONDO is one).

**Verified.** Unit tests for both rules and the curve. An existing long-ladder config on 1m candles over six weeks: fills and hourly equity identical to the version before.

**Next.** Paper has no leverage limit and checks liquidation hourly: decide whether it follows.

## 2026-12-24 -- spike symbol table, cooldown and log

**Changed.** Workspace 0.2.10. `symbol_table.json` takes the extraction thread's format (`circ_ratio`, `circ_fd`, `ath`, `copy_trading` as `both`/…, `crypto`); `entry.spike` gains `circulating`, `crypto_only` and `loss_cooldown_hours`, and its all-time high is the higher of the table's and the highest snapshot seen. `Account.last_loss_exit_ms` is new in the saved account (default empty). `min_below_ath` and `copy_trading_only` change meaning under config v1; no shipped config uses `entry.spike` yet, so v1 stays. Paper writes every jump and its outcome, with the best bid and ask, to `engine_spikes/`. Why: the copied short leader's replica and its stop variant need these, and the spread at trigger and fill calibrates the replay's slippage.

**Verified.** Unit tests per rule, the cooldown and the log.

**Next.** Build the image, start the two spike paper bots, compare with the daily replay.

## 2026-12-24 -- spike entries and scale-out exits

**Changed.** Workspace 0.2.9, new optional fields (no existing config changes): `entry.spike`, `exit.scale_out`, the sizing `balance_fraction` (`docs/DESIGN.md`, Decision step), and a bot's `symbol_table.json`. `Position.reductions` and `Position.reduced_qty` are new in the saved account and default to 0. `entry.spike` and `exit.scale_out` run on paper only, and `pbtb-bt` and `pbtb-bc` refuse `entry.spike`; a real account refuses them. Why: a short-only rule replicated from a copy-trade leader shorts a perpetual that jumps sharply over its recent low within seconds, and closes in parts with a re-add; the hourly engine could not express that.

**Verified.** Unit tests for the watch, the rules, sizing, the parts and the re-add, and a paper test from snapshots to the fill and its first part.

**Next.** Build the engine image, measure the paper bot's CPU and memory with the whole-market snapshots, start a spike paper bot, compare its fills with the reference replay of the same days.

## 2026-12-23 -- trailing exit on closes and a recent high

**Changed.** Workspace 0.2.8, `exit.trailing.threshold_on_close` and `exit.trailing.recent_high` (`docs/DESIGN.md`, Decision step); no existing config changes. `Position.best_close` is new in the saved account and defaults to 0, so a position held across the update counts closes from then on. Why: Iron Edge closes at the market only on such a run; the rule without them closed 23 of 166 real cycles early.

**Verified.** Unit tests per option, and a live test that the exit is given up a minute after it was last due. Backtest on Bybit 1m candles against Iron Edge's own fills, F1 for entry / add / exit within 10 minutes, last 40% of the history: .71/.52/.57, against .73/.54/.54 without the options.

**Next.** Build the engine image, update ironedge-paper's config, compare with new fills about 12-30.

## 2026-12-23 -- real accounts

**Changed.** Workspace 0.2.7. `engine-live` trades a real Bybit account (`docs/DESIGN.md`, Real accounts) through `runner/crates/exchange-bybit`, the client the rs bots trade with. Off unless the bot has a real key and the config sets `live.real_money`. `Account::extend_fill` counts the parts of one order as one leg. Both engine images now build with `runner/` as a second context. Why: the owner wants a small high-risk tier of copied strategies on real money, and all but one run on this engine.

**Verified.** Unit tests against an exchange in memory: ladder, partial fills, refused and lost orders, forced exits, liquidation, restart. Not verified against Bybit: that needs an account.

**Next.** Build the image; the first real start is the owner's, on a small account.

## 2026-12-23 -- signals on intraday bars

**Changed.** Workspace 0.2.6, new optional strategy fields (none changes an existing config): `entry.signals` and per symbol `entry_signals`, `entry.min_gap_minutes`, `entry.sell_off_pause`, `exit.signal`, a minute step, offset and minimum profit on `exit.trailing`, the ladder anchor `first_fill_absolute`, and an empty `score.terms`, which ranks by the order of `universe.include` (`docs/DESIGN.md`, Decision step). `Account.last_opened_ms` is new in the saved account and defaults to 0; `Account.highs` is rebuilt, not saved. Paper now runs the close decisions of the minutes between an hour and its late plan, which it dropped before: a rule tied to one minute was lost there every hour. Why: three copied Bybit leaders (Father Investcoin, Eco lifestyle, Iron Edge) open on 1m or 5m indicators. Their fitted values stay in the bots' runtime configs.

**Verified.** Unit tests per rule. Backtests on Bybit 1m candles against the leaders' own fills, F1 for entry / add / exit within 10 minutes and 0.5%, last 40% of their history: Father .99/.98/.93; Iron Edge .74/.58/.57; Eco, whose symbol order changed five times, .82/.78/.78 over 12-03..12-15 with that period's order.

**Next.** Build the engine image, start a paper bot for each, compare with the leaders' new fills about 12-30.

## 2026-12-23 -- per-symbol first order

**Changed.** Workspace 0.2.5, optional `symbols.<SYM>.initial` (same form as `ladder.initial`, validated > 0); no existing config changes. Why: Top_Trading sizes each coin's first order differently (about 0.31% / 0.74% / 0.62% of equity on DOGE / HYPE / ONDO), and toptrading-paper must run his own ratios.

**Verified.** Unit test: an overridden symbol enters at its own size, the other at the strategy-wide one.

**Next.** Rebuild the engine image; reset toptrading-paper to his ratios (values in its runtime config).

## 2026-12-23 -- moving-average bands, timed exits, entry cadence

**Changed.** Workspace 0.2.4, new optional strategy fields (none changes an existing config): `intraday.bar_minutes`, `entry.band`, `entry.cadence_minutes`, `exit.timed` with `exit.timed_step_minutes`, and per symbol `leg_distances`, `entry_band`, `timed_exits` (`docs/DESIGN.md`, Decision step). `Position.last_fill_ms` and `Account.closes` are new in the saved account and default when absent. Why: two copied Bybit leaders need them. One rests entries at a fraction under a 15m average, takes a smaller profit as the position ages and finally closes at another 15m average; the other reopens at 5-minute marks. Their fitted values stay in the bots' runtime configs.

**Verified.** Unit tests in core, backtest and paper. Backtest on Binance 1m against the two leaders' own fills (same symbol, within 30 min and 0.5%, F1 of entry / add / exit), parameters fitted on the earlier part of their trades and scored on the rest.

**Next.** Rebuild the engine image, start one paper bot per leader, and recount the overlap on fills made after 12-23.

## 2026-12-19 -- pullback entries trigger inside the minute

**Changed.** `decide::pullback_trigger`: a flat symbol with an entry pullback whose 1m candle reaches the level (range extreme x (1 -/+ pullback)) enters at that level; a candle that opened past it keeps the close rule, since the price was there before the gates were checked. The backtest's and paper's `every_minute` entry step price that symbol there instead of at the close. A candle that set the extreme itself keeps the close rule, since the order of its high and low is unknown. `configs/top_trading.json` HYPE pullback 1.1% -> 1%. Why: Top_Trading's HYPE re-entries came 1.03-1.24% under the high since the last close (cycles 1093-1097, 12-16..12-19). A close-only check entered late or missed (cycle 1095: he 19:21, paper 21:02 JST).

**Verified.** Unit tests: trigger at the level, none on a gapped open, not reached, not on the candle that set the high, none without a pullback; backtest and paper enter at the level.

**Next.** Rebuild the engine image and restart toptrading-paper (account kept); recount HYPE re-entry overlap after a few days.

## 2026-12-17 -- recorder: two connections per liquidation group, reconnected one by one

**Changed.** `pbtb-rec` subscribes each group of 300 `allLiquidation` topics on two connections; a message both deliver is recorded once (key = topic + data, without the push time; last 20 000 kept). A dropped connection reconnects on its own with backoff and writes a `gaps` row with its `group` and `replica` (a resubscribe after an instrument-list change writes one with `"error":"resubscribe"`), where a drop used to tear down and reconnect every connection. Why: the first two days in the cloud had 5 server-side resets (12-16 17:12-20:43Z), each blanking all 910 symbols for 1-22 s, and liquidations cannot be fetched afterwards.

**Verified.** Unit tests: the message key ignores the push time; repeats are dropped until they age out.

**Next.** Rebuild the recorder image (recorder-image workflow) and redeploy the service; check the log for `replicas=2` with no `bybit ws request refused`, and that `bybit/liquidation` row counts per day stay level.

## 2026-12-16 -- gapped limits fill at their price; orders marketable when placed are taker

**Changed.** `match_bar` takes `placed_at`, the price the orders were placed at when the candle is the first they meet. A limit already past that price fills there as taker; the same holds for a stop already past its trigger at placement (it waited for the candle before). Any other limit the candle reaches fills at its own price as maker, also when the candle opens past it; any other stop fills at its trigger, or the open when the candle opens past it, as before. The backtest passes the plan's prices on the hour's first candle and a re-plan's closes on the next minute; paper keeps `PaperState.placed_at` per symbol until that symbol's next 1m bar. Why: the NautilusTrader cross-check found a gap filled at the open as maker, so two marketable take-profits paid maker fees and minute-to-minute crosses took the open instead of the limit; on perpetuals a resting limit fills at its price and a marketable one takes the book. Workspace version 0.2.2, so `pbtb-bc`'s `code_version` separates the two fill models.

**Verified.** Unit tests: gapped add and take-profit fill at their price as maker, a gapped stop at the open; marketable take-profit, add and stop fill at the placement price as taker; paper fills a take-profit marketable when placed as taker. The backtest's gap test now expects the add at its level.

**Next.** Rerun the cross-check. The same-minute add / take-profit order stays adverse-first: of the 3 minutes it got wrong out of 13, two took the take-profit first although the add was nearer the open (invisible in OHLC), and one added then took the new take-profit on a rising candle. A candle-direction rule would fix that one, but one case is too little to make fills more optimistic (DESIGN Known limits).

## 2026-12-16 -- backtest rounds quantities to the exchange step

**Changed.** `InstrumentMeta::qty_step` reads `lotSizeFilter.qtyStep`, and `pbtb-bt` / `pbtb-bc` set `Instrument.qty_step` from it next to `min_qty`, so `decide` rounds backtest quantities as it does in paper. Workspace version 0.2.1, so `pbtb-bc`'s `code_version` tells rounded scores from unrounded ones. Why: the NautilusTrader cross-check (Top_Trading, 2026-09-14..12-14) found backtest quantities unrounded, the largest residual against it (+0.6 pp return).

**Verified.** Unit test: `minOrderQty` and `qtyStep` read from `lotSizeFilter`, 0 when absent.

**Next.** Split fills that gap through a resting limit (maker at the limit) from orders already marketable when placed (taker at market).

## 2026-12-16 -- paper pays funding and liquidates at the maintenance margin

**Changed.** At each hourly step paper reads `/v5/market/funding/history` for every held symbol since the newest settlement it paid (`PaperState.funding_through`, per symbol; else since the position opened, never before `funding_since_ms`: the start, or the first resume of an account saved without funding, so no backlog is charged), and settles it at the latest price, so a rate published late is paid at the next step; a symbol whose history fails is asked again the next hour without holding back the others, and after a transient failure the remaining symbols wait for the next hour too; `funding_paid` is kept in the state and logged on `[heartbeat]`. The account exits as wiped out when equity falls to `paper.maintenance_margin_rate` (default 0.01) of the open notional, where it was equity <= 0. Why: backtests pay funding since #330, and paper must price the same way to audit them.

**Verified.** Unit tests: funding rows parse (malformed skipped); a short receives a positive rate and pays a negative one, the total is kept; maintenance margin at the latest price; the per-symbol cursor rule; a state saved without the funding fields loads.

**Next.** Rebuild the engine image and restart toptrading-paper (account kept); check the first `funding` log lines against Bybit.

## 2026-12-16 -- backtest params from a file

**Changed.** `pbtb-bt backtest --params @<path>` reads the extra `SimParams` from a file. Why: Passive-Income's replay (624 fills) did not fit on a Windows command line.

**Verified.** Unit test for inline, file and missing file.

## 2026-12-16 -- backtests pay funding and liquidate at the maintenance margin

**Changed.** `BacktestData.funding` (per-symbol `(ts, rate)`) settles on the positions held at each rate's time, at the latest close; `Report.funding` is the net paid and counts in each position's win/loss. Liquidation is now equity at the bar's adverse extremes <= maintenance margin: `Instrument.margin_tiers` (Bybit risk-limit tiers, `notional * mmr - mm_deduction`) or `SimParams.maintenance_margin_rate` (default 0.01) without them, where it was equity <= 0. `engine-data::funding`: funding store (`<SYMBOL>.csv`), `/v5/market/funding/history` and `/v5/market/risk-limit` downloads; `pbtb-bt fill-funding`, `fetch-risk-limits`, `backtest --funding --risk-limits` (`summary.json` lists traded symbols without rates as `missing_funding`). Workspace version 0.2.0, so `pbtb-bc`'s `code_version` tells the two liquidation rules apart. Why: the owner asked how far the backtest can be trusted; Passive-Income's net losses were mostly funding (PUFFER paid 37.9 U on a price-winning short) and the old liquidation ignored the exchange's margin, so short and long-hold results were optimistic.

**Verified.** Unit tests: tier lookup and past-the-table tier; funding direction; settlement before the run, at its start and twice while held; liquidation at 1% but not at 0.1% tiers; funding page parse, store merge/window, risk-limit rows to sorted tiers.

**Next.** On the lab machine: `fill-funding` for the traded symbols since 2021-11 and `fetch-risk-limits`, then rerun Passive-Income's replay and compare funding paid with his recorded `cumFundingFee`. Paper funding and liquidation; funding in `pbtb-bc` perf windows.

## 2026-12-16 -- paper reports its own memory

**Changed.** The paper runner logs `mem_mb` (cgroup usage minus inactive file cache, as pb-runner reports it) plus `rss_mib` and `peak_rss_mib` (process VmRSS/VmHWM) on "warmed up" and every `[heartbeat]`; `pbtb_ops.py bot-status --memory` reads the engine's JSON heartbeat too (65 min look-back, since it is hourly). Why: the owner asked how much memory the engine uses; the cluster has no Container Insights.

**Verified.** Unit tests for both parsers and for `heartbeat_mem` on an engine line.

## 2026-12-16 -- paper fetches only the symbols a strategy names

**Changed.** When a strategy names all its symbols (`universe.include`, symbol gates, no breadth gate), paper keeps only those instruments (plus any held), so the hourly step fetches 3 symbols' 1h bars instead of ~846. The hourly step's market fills are stamped with the time they were priced, not the whole hour. Why: toptrading-paper's first hour took until 10:02:23Z, so 10:00-10:02 went unmatched and its first fills carried 09:00 stamps priced at 09:50.

**Verified.** Unit test for `StrategyConfig::symbol_scope`; workspace tests.

**Next.** Rebuild the image, reset and restart toptrading-paper.

## 2026-12-16 -- Top_Trading grid: minute entries, first-fill grid, per-symbol values

**Changed.** Strategy config blocks for Top_Trading's long grid
(`configs/top_trading.json`), each optional and off by default:
- `entry.every_minute`: entries of the `universe.include` symbols are also
  decided at every 1m close, in the backtest minute walk and in paper, so a
  position reopens in the minute its take-profit fills.
- `entry.pullback` (or per symbol `entry_pullback`): enter only after price
  pulls back that fraction from the 1m high (short: low) since the symbol's
  last close. The range lives in `Account.flat_range`.
- Ladder anchor `first_fill`: add k rests at `distance x k` from the first
  fill, sized first qty x the product of the legs' multipliers.
- `symbols.<SYM>`: per-symbol `leg_distance`, `take_profit`, `entry_pullback`.
- `Instrument.qty_step` (Bybit `qtyStep`): decide rounds entry and add
  quantities to it; `ladder.round_up_to_min_qty` raises a too-small entry to
  the minimum instead of skipping it.

Why: the owner asked for a paper bot that mirrors Top_Trading's current
per-symbol rules for fill-by-fill comparison with his live fills
(300 USDT, first order 0.6 USDT).

**Verified.** Unit tests (grid prices and quantities, overrides, pullback,
rounding, config checks), a backtest minute-walk test (take-profit then
reopen at that minute's close; pullback entry inside the hour) and a paper
test (entry at the close, DOGE raised to its minimum, HYPE waits).

**Next.** Paper bot toptrading-paper (300 USDT); the Top_Trading thread
scores its fills against his daily.

## 2026-12-16 -- rerank of replication candidates (pbtb-opt rerank)

**Changed.** `pbtb-opt rerank` and `pbtb-opt rerank-holdout`
(docs/OPTIMIZER.md, section Rerank).
- Up to 10 frozen candidate groups, each one searched trial per stage
  study, are scored by a `perf` scorer on the record split and on windows
  outside the leader's record.
- A group is vetoed on liquidation, or on a window drawdown above 1.5 times
  its record-split drawdown.
- The rest are ranked by the lower quartile of Calmar over the bear windows.
- The holdout window opens once, for at most 3 groups.
- Every run is written to the ledger.

Why: the owner's two-layer replication rule (2026-12-16). Layer 1 is the
overlap with the leader's real fills, which is the gate. Layer 2 is the
best low-drawdown performance outside the record, among the candidates
that passed layer 1.

**Verified.**
- Unit tests: quartile interpolation, veto rules, and null Calmar handling.
- End-to-end tests against the mock scorer's `perf` stage: ranking values
  and order, rerun sends nothing, changed config refused, holdout once,
  vetoed groups kept from the holdout, conflicting params and a missing
  bear window refused.

**Next.** Run the two-layer flow on Passive-Income with the `pbtb-bc` `perf` stage.

## 2026-12-16 -- pbtb-bc perf stage for out-of-record backtests

**Changed.** `pbtb-bc` stage `perf`: the trial's parameters run alone (no
replay) on a split or a spec `perf_windows` window, loaded on demand and
cached one at a time; the reply carries return, drawdown, intrabar
drawdown, Calmar, entries per week and liquidation. Windows must end
`perf_buffer_days` (60) before the leader's first event, or the scorer
does not start; a window the data does not reach is an error. Entry replies add `our_entries` (`[ts, matched]`) for weekly
bootstrap of precision. Why: aligned candidates are narrowed on history
outside the record (`docs/DESIGN.md`, two layers); the ranking command,
`pbtb-opt rerank`, is planned.

**Verified.** Unit tests: perf on a split and on a loaded window (loader
called once), unknown window and fidelity refused, window/record overlap
check, `our_entries` length.

**Next.** PI: align per stage, then rerank on 2022-2025 bear windows.

## 2026-12-15 -- factor lab batch-5 factors (pbtb-lab factors --set batch5)

**Changed.** `pbtb-lab factors --set batch5` writes `own_stuck_28` and
`own_stuck_84`, the coin's own mean `L1_stuck` over past start days, as
pre-registered in the factor lab's `prereg/batch5.md`. The label loader reads
`L1_stuck` next to `L2_pnl`.

**Verified.** Unit tests (window bounds, start day `t - 6` excluded, minimum
counts). Cross-check against an independent Python script on all 702,739
rows of the full panel: values equal (max abs diff 0), NaN masks equal.

**Next.** Lab runs the batch-5 pre-label report, placebo gate and trials.

## 2026-12-15 -- factor lab batch-4 factors (pbtb-lab factors --set batch4)

**Changed.** `pbtb-lab factors --set batch4` writes the 18 derivatives-state
columns pre-registered in the factor lab's `prereg/batch4.md` (premium,
funding, open interest, long/short ratios, taker flow from Binance USDT-M
public files, and the coin's own lagged L2) with a Bybit/Binance price
identity guard. `Daily::close_before` exposes the Bybit close of day `t - 1`.

**Verified.** Unit tests (identity guard, minimum valid days with day `t`
excluded, 30-day funding scaling, own-label window, median). Cross-check against the independent
Python script on all 163,709 discovery pool rows x 18 columns: values within
1e-6 relative, NaN masks equal, with Binance metrics files for only a few
symbols at the time (F08..F16 mostly NaN). The full-coverage rerun gates
any use of those columns. `--labels` refuses a panel whose horizon exceeds
7 days.

**Next.** Lab runs the batch-4 placebo gate and trials.

## 2026-12-15 -- label horizon flag (pbtb-lab labels --horizon-bars)

**Changed.** `pbtb-lab labels --horizon-bars <n>` labels each start day over
`n` 1h bars instead of the fixed 168; the TM-lite state machine is unchanged.
The split purge before each boundary and the default `--end` are one
horizon long (whole days, rounded up; `purge_days` in `meta.json`), so no
label reads the next split.

**Verified.** Discovery run at the default horizon equals the published
`tm4101_v1` labels on all 184,611 rows (max L2 difference 0, same validity
and pool flags). 672-bar run for the factor lab's label audit LBL-R1.

**Next.** The lab decides whether a 28-day label is calibrated against
passivbot v9 before any trial uses it.

## 2026-12-15 -- factor lab batch-3 factors (pbtb-lab factors --set batch3)

**Changed.** `pbtb-lab factors --set batch3` writes the 40 Alpha158
features pre-registered in the factor lab's `prereg/batch3.md` on daily bars
built from the 1h store (>= 22 stored hours per day). `Series` now keeps
base volume. `write_factors` takes any column count.

**Verified.** Unit tests (22-hour rule, values from day `t - 1` only, a
missing day NaNs only the windows that span it, index-of-extreme and OLS).
Cross-check against the independent Python script on all 163,709 discovery
pool rows x 40 columns: every value within 1e-6 relative, NaN masks equal.
Full run: 702,739 coin-days in 7 s.

**Next.** Rerun the M1 placebo gate on batch-3 factors, then the discovery
test.

## 2026-12-15 -- factor lab batch-1 factors (pbtb-lab factors)

**Changed.** `pbtb-lab factors` writes the batch-1 coin factors F01..F37 of
the factor lab's pre-registration (`prereg/batch1.md`): volatility, path,
trend, BTC-beta, liquidity and candle-shape factors on 1h bars, causal at
`t` 00:00 UTC, with a 95% coverage rule over stored bars. `Series` now
records which hours the store holds (`real`), so filled flat bars never
count as returns or window coverage (the EMAs and the 720-bar history gate run on the dense series, as in the labeler).

**Verified.** Unit tests (history gate, trend efficiency / drawdown /
return, coverage gaps, BTC beta recovery and NaN for BTC itself). Full Bybit
run: 667,635 coin-days for 1173 symbols in 18 s; spot check of one day's
distributions (no unexpected NaN or constant columns).

**Next.** Join with the TM-lite labels (kappa 0.10, calibrated for L2/L4),
run the placebo pipeline check, then the discovery test of batch 1.

## 2026-12-15 -- market data recorder on the ECS pool

**Changed.** New crate `engine-recorder` (binary `pbtb-rec`), its image
(`recorder-image` workflow, tag `pb-runner:rec`) and an ECS service with one
task (`terraform/envs/dev/market-recorder.tf`). It records what cannot be
downloaded later into `s3://<market-data>/live/`: Bybit `allLiquidation` for
every linear perpetual (WebSocket), the linear ticker snapshot each minute,
the instrument list daily; Hyperliquid `metaAndAssetCtxs` each minute, the
leaderboard daily and the top 200 accounts' `clearinghouseState` every five
minutes. Why: the owner wants every live-only dataset kept as an archive
(cloning leaders, liquidation studies), running unattended.

**Kept alive.** ECS replaces a stopped task (desired 1); the stream
reconnects with backoff and writes a `gaps` row; buffers flush every 10
minutes; the process exits 1 when tickers or asset contexts are silent for
10 minutes, liquidations for 2 hours, or uploads fail for 30 minutes.

**Verified.** Unit tests (object keys, gzip rows, page parsing, leaderboard
selection, staleness, tick alignment, backoff); terraform validate. Not yet
run against the live endpoints from here (the dev network blocks them).

**Next.** Build the image, apply the service (owner), check the first
objects, then a Telegram alert when the recorder task stops; phase 2 order
books.

## 2026-12-15 -- pbtb-bc behaviour-cloning scorer

**Changed.** New interface crate `engine-bc` (binary `pbtb-bc`, in the
`LAYERS` table): `serve` keeps the data loaded and scores JSONL trials
(params as JSON pointers into a base config, split, stage entry|add|exit,
fidelity, seed) against `leader_events.jsonl`, with replay for the add and
exit stages; `segments` prints the leader's strategy breakpoints. Bar
loading and time parsing moved from `pbtb-bt` into `engine-data` so both
binaries share them. Contract: `docs/BC_SCORER.md`. Why: the factor
thread's searcher (`pbtb-opt`) optimises parameters toward trade-by-trade
overlap with the leader.

**Verified.** Unit tests: leader lines and leg numbering, fills to
positions, JSON-pointer params, exit stage hit and miss on a replayed
position, entry stage placebo and unknown split.

**Next.** `leader_events.jsonl` for Passive-Income from the lab history;
oracle-ceiling runs per rule family before any search.
## 2026-12-15 -- factor lab label panel (pbtb-lab)

**Changed.** New crate `engine-lab`, binary `pbtb-lab` (docs/LAB.md).
`labels` writes the TM-lite label panel for the factor program: for every
coin-day, how a frozen 4101 long grid started that day behaves over 7 days.
Each row also carries the tradable-pool rank, the bear-day flag and the
research split.

Why: the factor program judges coin factors against strategy labels, not
forward returns (Fable's plan v1 and its spec `tm_lite_v1`).

**Verified.**
- Unit tests: the cap from the config, a steady decline gets stuck, a range
  takes profits, short series are invalid unless delisted, splits and the
  purge, the bear run length, and pool ranks.
- A full run over the 1h store (1173 perps) takes 2.7 s and gives 662k rows,
  343k of them in the pool.
- The discovery stuck base rate is 2.8%, inside the spec's 2-25%.

**Next.** Calibrate against passivbot v9 1m backtests (30 coins x 40 start
days). Until that passes, the labels are not used for factor verdicts.

## 2026-12-15 -- behaviour overlap metrics and strategy breakpoints

**Changed.** `usecase::overlap`: one-to-one entry matching per symbol and
side, add hits by leg (price and time tolerance), exit hits on the closing
VWAP within max(1h, 10% of the hold), per-position records, placebo skill.
`usecase::segments`: breakpoints in per-position features (exact optimal
partitioning, BIC-like penalty by default). Why: the owner judges a cloned
trader by trade-by-trade overlap per stage, not by return; and a leader may
change strategy midway (Passive-Income's take-profit stepped from 3.8% to
7.5% on 10-27), so each version is fitted on its own and daily tracking can
flag a new break.

**Verified.** Unit tests: matching prefers more pairs then closer ones,
per-symbol entries, add-by-leg and VWAP exit within the hold share,
censored and unpaired positions, placebo skill; a TP step found at its row,
no break in a steady series, minimum segment length.

**Next.** `pbtb-bc`, the resident JSONL scorer over replay backtests.
## 2026-12-15 -- backtest replay of a trader's fills

**Changed.** `SimParams.replay {fills, blocks: entries|entries_and_adds}`:
recorded opening fills are applied at their own time and price, and the
strategy's own orders of the blocked reasons are dropped, so its adds and
exits (or exits only) run from the trader's real positions. A fill inside a
minute lands after that minute's candle and before the re-plan at its close;
a fill that does not fit the strategy's position (an add after its exit,
an entry while one is open, the other side) is skipped and counted. Symbols
walked on minutes no longer take the whole 1h bar's range into their best
price at the hour's end, so a trailing exit no longer counts a run from
minutes before a mid-hour fill (this also applies without replay).
Why: the behaviour-cloning scorer grades each stage (entry, add, exit)
against the leader's own fills with the earlier stages teacher-forced.

**Verified.** sim tests: replayed entry then our add and take-profit,
blocked entries, replayed adds moving the take-profit, add after our exit
skipped, entry while held and other-side fills skipped, hourly add after the
take-profit, best price after a mid-hour entry, out-of-range, no-bar-that-hour
and non-opening fills rejected.

**Next.** Per-stage overlap metrics in engine-core and the `pbtb-bc` scorer.
## 2026-12-15 -- parameter search driver (pbtb-opt)

**Changed.** New crate `engine-opt`, binary `pbtb-opt` (docs/OPTIMIZER.md).
It searches parameters over resident scorers that speak JSONL on
stdin/stdout.
- Samplers: Sobol, CMA-ES and NSGA-II.
- The study config is frozen, with a cap of 2000 evaluations.
- The trial log is append-only and replays on resume.
- `val` candidates are picked by plateau (nearest-neighbour mean
  rank-loss), not by the single best trial.
- The `test` split opens once per study, for at most 3 trials.
- Every search and test is appended to a shared ledger.

Why: the owner asked for an optimizer for factor research and our own
strategies. Fable's design keeps path-dependent searches on CPU cores and
leaves GPU work to offline factor batches. The behaviour-cloning scorer
(`pbtb-bc`, engine thread) plugs in through the same protocol.

**Verified.**
- Unit tests: CMA-ES beats Sobol on 5-d Rosenbrock at 400 evaluations in at
  least 4 of 5 seeds. NSGA-II reaches the ZDT1 front. Plateau selection
  prefers a wide basin to a lone spike.
- End-to-end tests against `pbtb-opt mock-scorer` cover search, val, the
  ledger, test-once, resume after a lost result, and refusal of a changed
  config.

**Next.** A `pbtb-bt` scorer adapter (serve mode). Wire in `pbtb-bc` when it
is ready.

## 2026-12-15 -- rsi and moving-average ratio indicators

**Changed.** New indicator kinds `rsi {period, bar_hours}` (Wilder, completed
bars only) and `ma_ratio {fast, slow, bar_hours, ma: ema|sma}` (fast/slow - 1,
the 50/200 cross state; `fast: 1, ma: sma` is the last close against an SMA).
Bucketed indicators share one bucketing helper, and buckets a whole number of
weeks wide start on Monday 00:00 UTC (no shipped config uses a weekly
width, so config version 1 keeps its meaning). Why: round 9 of the Passive-Income
search checks gate neighbours (150/200/250 days, SMA vs EMA) and the owner
asked whether RSI, crosses and weekly trend were tried.

## 2026-12-15 -- market gates

**Changed.** `entry.market_gates`: new entries open only while every gate
holds; `symbol` checks one reference symbol's feature, `breadth` the share
of priced symbols above a level. Why: out of sample (lab
`pi_1m/mc7/RESULTS7.md`) the Passive-Income candidate liquidated 46% of
seeds in 2023 and 34% in 2024, in alt-wide rallies (BONK, TRB, ORDI late
2023; AGI, FLOKI March 2024) where 5-16 shorts lost together; per-coin
filters cannot see a market-wide rally. The owner's rule for short
strategies is to run them only in a bear regime.

**Verified.** New decide test: symbol gate bounds, missing reference
symbol closes the gate, breadth share bounds.

**Next.** Lab: the candidate with BTC below its 200-day EMA and a breadth
cap, 2022-2026 per year, 50 seeds.

## 2026-12-14 -- add distance cap

**Changed.** `ladder.max_add_distance`: no add once price is that fraction
against the average (scan adds stop chasing; resting adds are not placed
beyond it). Why: the lab Monte Carlo of `passive_income_scan` ($3000, 50
seeds, `pi_1m/mc/RESULTS.md`) liquidated 22% of seeds at 1.5 scans/day in
the leader's window and 58% over 2026-03..12, almost all from one coin
squeezing 30-90x (IRYS 10-21..23, RAVE 04-09..18) after scan adds at
+154% and +275% from the average; the pre-add cost cap let them through.

**Verified.** New decide test for scan and resting adds.

**Next.** Lab Monte Carlo with `max_add_distance` and `risk.max_symbol_loss`
swept, to see whether the liquidation tail can be removed at an acceptable
return.

## 2026-12-14 -- scan sessions, scan adds, add cost cap

**Changed.** Optional config blocks, all off by default:
`entry.sessions` (`per_day`, 24 `hour_weights`, `seed`) draws the scan
hours; `ladder.add_mode: scan` places adds as market orders at a scan when
price is past the trigger instead of resting limits;
`ladder.max_cost_to_add` stops adds once qty x average reaches a quote
amount; `ladder.add_conditions` gates adds on features. `pbtb-bt backtest
--seeds 1-200` runs every balance per seed into `<out>/<balance>/seed<k>`.
`configs/passive_income_scan.json` is the leader model from the
2026-12-14 lab study (`tmp_engine_stage/pi_1m/`): $30 first leg, 24h-return
rank with a +10% floor, adds at +10/+15/+22% only while cost < $250, no
stop. Why: his entry times are not explained by any of 746 tested features
(`timing_search/REPORT.md`), so timing is a swept nuisance parameter, and
his adds are scan-time market orders (113 of 117 came after price passed
the add price, median 204 min after the +10% cross).

**Verified.** New tests: session frequency and hour weights over 4000 days,
allowed hours, seed determinism; scan add only past the trigger and only in
scan hours; cost cap and add conditions; sessions gate entries; backtest
scan add fills at the next scan's open.

**Next.** Lab: 1m runs of `passive_income_scan` over his window, 2026-03..12
and 2022 at $3000, sweeping `per_day`, the floor, `max_cost_to_add` and
total exposure, 200 seeds each; report median and p5/p95 of multiple and
worst intrabar drawdown, and liquidations.

## 2026-12-13 -- trailing restarts at each add

**Changed.** `Account::apply_fill` resets `best_price` to the add's price.
The trailing run is measured against the new average, so a best price kept
from before the add made every add exit at a loss one minute later: 182 of
182 adds in the leader-window run of the trailing variant.

**Verified.** New account test. Trailing variant, 1h screen, 09-01..12-08:
762 trailing exits, 629 winning closes and 140 losing.

## 2026-12-13 -- exits checked every minute

**Changed.** In the 1m walk, `decide` now runs at every minute's close,
not only after a fill. Every walked symbol's reduce-only market orders
(max_symbol_loss, stops, trailing, max hold) execute at that close.
Symbols that filled also take new resting orders. Before this, risk closes
waited for the next fill or the next hour. The Passive-Income comparison
with the leader (lab `tmp_engine_stage/pi_1m/compare_his.md`) found that
hourly checks let losses run past the 5% cap: IRYS lost 344 against a cap of
about 57, and the overshoot cost 51 USDT on F and 701 on A over 09-01..12-08.

Paper (`engine-live` `on_minute_bars`) mirrors this: each minute's
decision executes every held symbol's forced exits.

**Verified.** New tests (backtest and paper): a loss that breaches the cap at minute 1 closes at
that minute's close, where the 1h run holds on.

## 2026-12-13 -- 1m walk across symbols; paper on the platform

**Changed.** The 1m walk now runs minute-major over every held symbol, the
way `engine-live`'s paper trader handles each minute's bars. Each minute,
each symbol's resting orders are matched, then the minute's extremes are
observed and its close recorded. Symbols that filled are re-planned with
`now` = the minute's close and the latest prices of every symbol. Before
this, one symbol's whole hour ran before the next, so a re-plan could see
another symbol's later minutes (look-ahead on exposure caps and
`max_symbol_loss`), and it decided at the top of the hour.

Platform thread (PR 284): `engine-live` follows the backtest's rules for
min qty, fill timestamps and re-plans. It also throttles Bybit requests to
one per 100 ms, with a 2 s global pause on 10006/429/403, because the
trading NAT is shared. Paper `pi-paper` ($1000, `passive_income.json`)
has run on the platform since 2026-12-13 14:52Z, for fill-by-fill
reconciliation against a same-period 1m backtest.

Whole-hour fallback fills (symbols without complete minutes) are applied
after the minute walk, so no minute's re-plan sees them.

**Verified.** Engine workspace tests pass, including `engine-live`. A new
two-symbol test fails when the fallback fills are applied before the walk:
a re-plan then sees another symbol's whole-hour take-profit and skips a
`max_symbol_loss` close.

## 2026-12-13 -- 1m matching, per-instrument min qty

**Changed.** Owner: results must come from 1m matching, and Bybit's 5 USDT
minimum is not applied to our orders. New port `IntrabarSource`;
`engine_backtest::run_with` matches a held symbol's resting orders on the
hour's 1m candles through `match_bar` and re-plans that symbol after every
fill (take-profit follows the new average at once, as a live runner does).
Hours without minutes fall back to the 1h bar and are listed
(`Report::missing_minutes`, `missing_1m.csv`). `engine-data::MinuteStore`
keeps only the symbol-hours a run asked for (30-day npy blocks);
`pbtb-bt fill-1m` fills them from passivbot's caches, then Bybit 1m klines.
`Instrument::min_qty` (from `lotSizeFilter.minOrderQty`) gates opening orders;
`min_notional` default stays 0. `BybitHourly` became `BybitKlines` (any interval).

**Verified.** 4 new backtest tests (dip-first minutes take profit before the
add the 1h bar would assume; add then re-planned take-profit in the same
hour; fallback lists missing hours and equals the 1h run; min qty), 4 store
tests (only requested hours, not-yet-closed hour skipped, ranges, partial
hours from cache or exchange never count as held).

**Next.** Fill the 1m store on the lab machine (cloud cannot reach Bybit) for
Passive-Income variants over 2022, 2026-03..12 and the leader's window, then
report 1m results. Entry-timing study: the leader opens 92% of positions in
batches (mean 3.6), mostly 07-09 and 14-16 UTC, within 20 min after the hour;
batch timing does not track market state.

## 2026-12-13 -- shared matching model

**Changed.** `engine-core::usecase::matching::match_bar(resting, position,
candle, min_notional) -> Vec<BarFill{order, qty, price, liquidity}>`: the
intrabar rules for any candle size. `engine-backtest` matches resting
orders through it; paper (platform thread, `engine-live`) and the coming 1m
refinement call the same function.

**Verified.** 3 unit tests (add then stop closes the grown position and
blocks take-profit; gaps fill at the open; min notional and no position).
Passive-Income run (cooldown 24 h, 8/day, $3000, 08-16..12-13):
`fills.csv` and `equity.csv` byte-identical to the run before the change.

**Next.** 1m refinement for traded symbols; long-window runs.

## 2026-12-13 -- Rust data layer and CLI; Python removed

**Changed.** Owner rule 2026-12-13: Rust by default, Python only where it
alone does the job. New crates `engine-data` (npy reader/writer, own 1h store,
passivbot 1m caches v9+v8 mapped from the instrument list, `resample_hourly`
keeping only full hours, `Layered`, `missing_hours`, `fill_missing`,
`BybitHourly`) and `engine-cli` (binary `pbtb-bt`: `backtest`, `fill`).
`engine-py` and `python/` are gone, along with the gate's Python step.
`engine-core` split into `domain/`, `usecase/`, `ports` (the historical
source traits moved there from `engine-data`); `tests/architecture.rs`
enforces the layer table, inward-only crate dependencies and a core with no
I/O. AGENTS.md lists every engine rule.

**Verified.** 11 new Rust tests (npy round trip and structured dtype, both
passivbot layouts, symbol mapping incl. `1000PEPE` and ambiguous coins,
layer priority, gap-only and open-hour-safe fill, instrument rows, dates).
`pbtb-bt backtest` on the 881-symbol copytrade cache reproduces the Python
run exactly (cooldown 24 h, 8/day, $3000: 1.0416x, dd 0.1275, 952
positions; 4.8 s for two balances). On the lab machine passivbot's AAVE 1m
shards resampled vs Bybit 1h klines: OHLC within 4.3e-8 (float32), turnover
ratio median 1.00006. Lab 1h store: `strategy_lab/caches/ohlcv_1h_bybit`,
1173 USDT perps incl. 326 delisted, 2021-11-01..2026-12-13.

**Next.** Bar-size-independent order matching in `engine-core` (shared by
1h backtest, 1m refinement and paper); long-window Passive-Income runs.

## 2026-12-13 -- engine core, backtester, Python bindings

**Changed.** `engine-core` (indicators, config schema, account, `decide`,
ports), `engine-backtest` (1h simulator), Python bindings and data loader (later
replaced by Rust), `configs/passive_income.json`.

**Verified.** 21 Rust tests and 2 Python tests. Passive-Income spec on the
lab's 1h cache (881 Bybit perps, 2026-07-15..12-13; backtest 08-16..12-13,
$3000): 4.5 s per run. Base spec churns (5143 positions vs the leader's 413,
0.55x); with a 24 h re-entry cooldown and 8 entries/day: 952 positions,
1.04x, max drawdown 0.13. Same coin within +-24 h of the leader's entry: 46%
(+-6 h: 7%), so entry timing does not match yet.

**Next.** Download Bybit 1h bars for every USDT perp from 2021-11 on the lab
machine; fit entry timing against the leader's entries; long-window runs at
$300/$500/$1000; GridHopper cross-check against passivbot v8.
