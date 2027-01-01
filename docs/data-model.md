# Data Model

Persistent state lives in two AWS stores: a single DynamoDB table for bot metadata and observed runtime, and an S3 bucket for configurations, templates, and API keys. In both stores, `user_id` is the tenant isolation boundary — every record is scoped under the owning user.

## DynamoDB (single table)

One table holds the tenant's rows under a shared partition key `pk = "user_id#<user_id>"` (the sort key `sk` distinguishes the kinds), plus the account, identity and link-ticket rows under partition prefixes of their own.

```
Bot row      pk = "user_id#<user_id>", sk = "<bot_id>"
             Attributes: name, exchange, api_key, secret_key, enabled,
                         runtime, public_url, showcase, leader_url, created_at, updated_at
             (enabled = desired state; there is no status attribute)

Runtime row  pk = "user_id#<user_id>", sk = "ecs_task_metadata#<bot_id>"
             Attributes: status (starting/running/stopping/stopped), task_id,
                         task_updated_at, task_current_version,
                         pending_task_ids, stopped_task_ids (string sets,
                         on a claim only)
             (observed ECS task state)
```

### Bot row

The bot's configured identity and desired state.

| Attribute | Description |
|-----------|-------------|
| `name` | Bot display name |
| `exchange` | `bybit` or `hyperliquid`. Fixed for the bot's life: an overwrite that names another exchange is refused |
| `api_key` | Bybit: the API key. Hyperliquid: the account address (`0x` + 40 hex, lowercase) |
| `secret_key` | Bybit: the API secret. Hyperliquid: the private key of an API wallet approved for the account (`0x` + 64 hex); the account's own key is refused, and so is a wallet another of the account's bots signs with |
| `enabled` | Desired state (user intent) — whether the user turned the bot on |
| `runtime` | Which image runs the bot's engine line: `py` (passivbot, Python) or `rs` (pb-runner, Rust). Optional; a row without it reads as `py`. Read at launch only (`PUT /api/v1/bots/{id}/runtime` or `set_bot_runtime` sets it; applies on the next Run or Restart) |
| `public_url` | The bot's page on its exchange: an https URL on `bybit.com` (a copy-trading page) or `hyperliquid.xyz` (a vault), or a subdomain of either, matching the bot's `exchange`. Optional; written by the ops `set-public-url` (any account; the collector publishes only an operator's bots, so on a member's bot the link is inert); `off` removes it. The Telegram bot's `/public` writes it too, where that bot is deployed. Read as stored |
| `showcase` | Whether the bot is on the public showcase page: a boolean the operator sets from the console (`PUT /api/v1/bots/{id}/showcase`). Optional; absent means no choice was made, and the bot is shown exactly when it carries `public_url`. Independent of the link: hiding keeps `public_url`, and a bot without one can be shown (its page has no exchange button) |
| `leader_url` | On a paper bot, the page of the copy-trading leader it replicates, under the same URL rule as `public_url`. Optional; set by its owner from the console (`PUT /api/v1/bots/{id}/leader`), shown to that account alone and never published; an overwrite with a real key drops it |
| `created_at` | Creation timestamp |
| `updated_at` | Last-modified timestamp |

`enabled` records desired state only. There is **no `status` attribute** on the bot row; observed run/stop reality lives on the separate runtime row.

### Runtime row

The observed `BotRuntime` for a bot — whether the ECS task is actually running. Written by the ECS Task State Change Lambda (`task_state_change_handler`): the RUNNING path records the observed-running task, and the STOPPED path reconciles the stop.

| Attribute | Description |
|-----------|-------------|
| `status` | Observed phase (`starting` / `running` / `stopping` / `stopped`) |
| `task_id` | ECS task identifier |
| `task_updated_at` | Timestamp of the last observed update |
| `task_current_version` | Version counter for the runtime row |
| `pending_task_ids` | String set, only on a `starting` claim: RUNNING events that arrived before the launcher attached its task id; `attach_started_task` settles the row to `running` when the attached id is among them; a stale claim is reclaimed only once each of them reads gone in ECS, and `adopt_pending_task` settles a claim with no id attached to `running` on a live one (a stale claim on Run, any claim on Stop) |
| `stopped_task_ids` | String set, only on a `starting` claim: STOPPED events the id-less claim refused; an id among them never settles the claim to `running` |

### Account row

The account behind a tenant: whether it exists, what level it holds, and
whether it is allowed in. Under its own partition prefix (`user#`, not the
tenant's `user_id#`), so the bot readers never meet it.

```
Account row  pk = "user#<user_id>", sk = "profile"
             Attributes: vip_level (0..9), status (active | suspended),
                         role (operator | member; absent = member), email,
                         created_at, updated_at
```

`role` marks the operator's account: the person running this deployment,
the one account whose bots may be put on the public showcase page. Every
other row is absent or, after a demotion, `member`; an unknown value reads as
`member` (logged, not a corrupt row). Set with `set-role` and by nothing else; the API's own
authorization is the WorkOS org role of the same name (docs/workos.md),
granted separately.

`user_id` is opaque and minted here (32 hex chars for new accounts); it is
neither a Telegram id nor an identity provider's subject, so a change of
provider or of WorkOS environment touches identity rows only, never the
tenant's data. Accounts that predate the row keep the id their data already
lives under.

### Identity rows

An external identity mapped onto an account. Two providers: `workos` (the
subject a token presents; the primary identity, written at signup and never
released) and `telegram` (the sender id the bot sees; can be released and
bound again).

```
Identity     pk = "identity#<provider>#<subject>", sk = "profile"
             Attributes: user_id, email, linked_at
Listing      pk = "user_id#<user_id>", sk = "identity#<provider>#<subject>"
```

An identity names exactly one account (conditional write); one account may
hold several. The listing row sits in the tenant's partition and is skipped
by the bot readers (`is_bot_row`).

Signup writes the account row first and the `workos` identity second, so two
signups racing for one subject leave the loser's account row behind with no
identity pointing at it. Such a row is inert — nothing resolves to it and it
holds no data — and is tolerated rather than cleaned up.

Operator commands for these rows: `python scripts/ops/pbtb_ops.py user-show |
user-create | set-vip | set-role | user-status`; for a bot row's showcase link, `set-public-url`.

### Telegram chat rows

What the Telegram bot remembers between messages. The partition is the chat,
not a tenant: the sender is resolved to an account again on every update.

```
Chat state    pk = "telegram_chat#<chat_id>",     sk = "dialogue" | "context"
              Attributes: state (JSON), expires_at
Update claim  pk = "telegram_update#<update_id>", sk = "claim"
              Attributes: expires_at
```

`dialogue` is the step of a multi-message flow; during the add-bot flow it
holds the exchange credentials entered so far, in the same table as the bot
row they end up on. It is deleted when the flow ends and expires an hour after
its last change. `context` is the selected bot (30 days). The update claim is
written by the webhook function before it carries an update out, so a repeated
delivery is dropped (48 hours). `expires_at` is the table's TTL attribute;
deletion can lag, so chat state is checked against it on read.

### Alert confirmation rows

```
Confirmation  pk = "user_id#<user_id>", sk = "alert_confirmed#<alert id>"
              Attributes: confirmed_at
```

An alert of the console (`GET /alerts`, [web-api.md](web-api.md)) this account
has confirmed. The alerts themselves are stored nowhere; their ids name the
event (`bot_down:<bot_id>:<stopped at>`, `btc_above_average:<first|review>:<first day>`).

### Row shapes and the readers

Two readers walk rows without a sort-key condition: `find_by_user_id` queries
a whole tenant partition, and `find_all` scans the table for the daily
return-curve collector. Both tell bot rows from the rest by shape: a bot row's
`sk` is the bare `bot_id`, which `Bot::validate_name` keeps free of `#`, and
every other row in the partition carries a `<kind>#` prefix
(`ecs_task_metadata#`, `config_switch#`, `identity#`, `alert_confirmed#`). `is_bot_row` in
`src/infra/botrepository.rs` admits only the former, so a shape added later is
skipped without being named; `find_all` additionally ignores any `pk` that is
not a `user_id#` partition, and `scripts/ops/pbtb_ops.py bot-status` applies
the same two rules.

A new `<kind>#` row therefore needs no change to the readers, as long as it
keeps the prefix; `tests/identity_link_test.rs` and `tests/botrepository_test.rs`
hold the tests that the readers survive foreign rows. What still fails them is
a bot row that does not parse: `parse_bot_row` raises `CorruptRecord` and takes
the whole result with it — the tenant's bot list, every launch, and the restart
lambda for that tenant via `find_by_user_id`; every tenant's daily snapshot via
`find_all`. The rows have no TTL, so that lasts until the row or the reader is
fixed. Binaries built before `is_bot_row` still carry one predicate per known
shape and fail on a shape they were not taught; deploy them before writing a
new one.

## S3 (configurations, templates, API keys)

A single bucket (`{project}-{env}-bot-configs`) holds reusable templates under `predefined/`, the archived ones under `retired/`, and per-bot data under `{user_id}/{bot_id}/`.

```
Bucket: {project}-{env}-bot-configs
├── predefined/              # Configuration templates, keyed by id
│   ├── tpl-bzwt9jn2.json
│   └── tpl-sappt9w2.json
├── retired/                 # Archived: same objects, out of every listing
│   └── tpl-wuy2q2df.json
├── backtests/               # Backtests kept off the public site
│   ├── index.json           # Their headline rows
│   └── tpl-t9rdpc25.json    # One template's, with its curve
└── {user_id}/              # User-specific data
    └── {bot_id}/
        ├── {bot_id}.json   # Bot configuration
        ├── api-keys.json   # API credentials
        ├── paper_state.json # Paper bot's simulated account (v9 image)
        ├── paper_state_rs.json # Paper bot's simulated account (rs runner, lines 8 and 9)
        ├── engine_state.json   # Paper account of a self-built engine bot (pbtb1)
        ├── engine_live_state.json # The same bot's memory when it trades a real key
        ├── engine_live_fills/  # Its fills on the real account, one object per UTC day
        ├── engine_fills/       # Its fills, one YYYY-MM-DD.jsonl per UTC day
        ├── engine_funding/     # Its funding settlements, the same way
        ├── symbol_table.json   # Per-coin facts an engine bot's spike entries read
        ├── engine_spikes/      # That bot's price jumps and what it did, one YYYY-MM-DD.jsonl per UTC day
        └── closed_accounts/{name}/ # engine_state.json, engine_fills/, engine_funding/ of a paper account started over
```

- `predefined/` — reusable configuration templates. The key is the template's
  id, an opaque `tpl-<8 characters>` fixed for its life (see
  [config-transfer.md](config-transfer.md)). The template's own metadata sits
  under its top-level `pbtb` object: `title` / `title_zh`, what a reader is
  shown it as; the naming properties they are composed from (`universe`,
  `capital_usdt`, `style`, `profile`, `generation`, `engine`); `exchange`, the
  exchange the template is for (absent reads as `bybit`; a template is applied
  to, and launched on, a bot of that exchange only),
  `description`, `strategies`; `min_vip_level`, the lowest account level
  that may apply it (absent = open to all); and `audience`, `"operator"` on a
  retired template, offered to the operator's account only (absent =
  published, everyone; a member is not listed it and may not apply it). An
  operator edits the object to change the level, no deploy needed. The
  audience is set from the console's Configs page, which rewrites the object
  (formatting and key order may change; what passivbot reads does not) and
  republishes the public catalogue's overlay (`public/templates/audience.json`
  below); an audience edited in the object directly reaches the public pages
  at the next switch, an unchanged one included, or template script run. Beside it, `lab` is the strategy
  lab's record of the tuning (run, seeds, genome, verdicts) and the operator's own:
  `label`, `notes` and `fork`, the template it was made from
  ([config-transfer.md](config-transfer.md)). Those three are served to the operator's
  account alone, and a bot's copy of the template drops the whole block. `fork.parent_version` names a
  version of the parent's object, so neither `predefined/` nor `retired/` may
  get a rule that expires old versions.
- `retired/` — an archived template, offered to no one. `S3TemplateRepository::list`
  scans `predefined/` only, so an object here is absent from the Telegram
  chooser, the API and the site while its content and version history stay
  intact. `scripts/archive_templates.py` moves an id either way and refuses to
  archive one a bot's stored config still names or another template was forked from.
- `backtests/` — the backtests of the self-built engine's templates, written by
  `scripts/backtest_engine_templates.py` in the shape of the site's
  `templates/` snapshot (site/README.md). The site is public and these
  templates are not, so they stay in this private bucket, and
  `S3TemplateBacktestRepository` serves each to the accounts its template is
  listed to (`GET /api/v1/backtests`). A row's `audience` is what the template
  said when it ran; who is served follows the template as it is now.
- `{user_id}/{bot_id}/{bot_id}.json` — the bot's configuration. A passivbot
  config is passivbot's own document plus the `pbtb` block; its line is the
  `config_version` major. A config for the self-built engine (`engine/`)
  carries a top-level `engine` object instead, `{"name": "pbtb", "major": 1}`,
  beside the same `pbtb` block and `live.user` (the `api-keys.json` entry),
  and on a real key `live.real_money: {"leverage": N}`, the consent the engine
  asks for, written when a paper bot is moved to live (`BotConfig::consent_to_real_money`);
  the strategy, in the engine's own schema, is under `strategy` and the
  platform never edits inside it. Its line is `pbtb<major>`; passivbot edits
  (risk level, leverage, coins, side switches, the runtime switch) are refused
  on it (`BotConfig::engine_line`).
- `{user_id}/{bot_id}/api-keys.json` — the bot's exchange API credentials, in
  the shape passivbot reads: `{"<bot_id>": {"exchange": "bybit", "key", "secret"}}`,
  or on Hyperliquid `{"<bot_id>": {"exchange": "hyperliquid", "wallet_address",
  "private_key", "is_vault": false}}`. A file without `exchange` is Bybit's.
  A Bybit entry whose `key` is `paper` is a paper bot (no exchange account;
  the `secret` is its starting balance, matched trimmed and case-insensitive),
  which the v9 image and the rs runner of lines 8 and 9 run; on line 8 it
  launches only from the engine table's `8rs-paper` entry, elsewhere from
  `9rs-paper` / `pbtb1-paper` where the table has them. The v8 Python
  image has no paper account: it would sign Bybit requests with the key `paper`.
- `{user_id}/{bot_id}/paper_state.json` — a paper bot's simulated account
  (balance, positions, resting orders, fills), written by the v9 task's
  entrypoint (`deploy/passivbot-image-v9/pbtb_paper.py`) and read back when
  the task restarts. Deleting the bot leaves it behind; delete it to start the
  account over.
- The paper records `paper_state.json`,
  `paper_state_rs.json`, `engine_fills/` and `engine_funding/` are also read by the web/MCP Lambda
  (`S3PaperFillRepository`) for a paper bot's trade history
  (`GET /bots/{id}/paper-fills`, `get_paper_fills`), and by the collector
  Lambda (`daily_pnl_snapshot`, the same reader) for its return curve. The
  web/MCP Lambda reads the balance, open positions and resting orders from the two passivbot
  records and `engine_state.json`, whichever was written last
  (`GET /bots/{id}/paper-account`, `get_paper_account`, and for every bot at once `GET /accounts`).
- `{user_id}/{bot_id}/paper_state_rs.json` — the same for a paper bot on the
  rs runner (`runner/crates/runner/src/paper.rs`, saved after every change),
  its funding settlements beside its fills. An account without them (saved by a
  build that charged none) is charged from its first fill at its next start.
  The two runtimes keep separate accounts and neither reads the other's, so a
  bot moved between them starts a new paper account; deleting the bot leaves
  both behind.
- `{user_id}/{bot_id}/engine_state.json` — a self-built engine bot's paper
  account (`engine/crates/engine-live`): the engine's `Account`, the resting
  orders, how far the 1h decisions, 1m matching and funding payments have
  got, the net funding paid, and under `squeeze_guard.release` the jumps
  it defers and the symbols a release opened, saved after
  every pass and read back when the task restarts. Deleting the bot leaves it
  behind. Each funding settlement is also a row of `engine_funding/`
  (`{ts, symbol, side, qty, price, rate, paid}`), which is what the trade
  history and the curve read. To start the account over, stop the bot and move
  this file, `engine_fills/` and `engine_funding/` together to `closed_accounts/<YYYYMMDD>/`: the collector draws
  each account kept there as an earlier curve ahead of the reset. Until its next daily run the console can draw
  the new account's return as a jump on the old curve.
- `{user_id}/{bot_id}/symbol_table.json` — facts per contract that a
  self-built engine bot with `entry.spike` reads at its start and every hour
  and never writes: `{"updated_at", "symbols": {"<SYMBOL>": {"circ_ratio",
  "circ_fd", "ath", "copy_trading", "crypto"}}}`, each optional
  (`copy_trading` is the directions open, `both` for long and short). Whoever keeps the facts writes
  it; without it, or for a contract it leaves out, every rule that needs a
  fact fails, except the all-time high, which then is the highest snapshot
  the bot has seen; one that goes missing or unreadable later leaves the last
  table loaded in force.
- `{user_id}/{bot_id}/engine_spikes/<YYYY-MM-DD>.jsonl` — a spike bot's (paper or real)
  jumps of one UTC day, one JSON object per line: `kind` `trigger` (with
  the window's low, the highest price seen, the 24h change, the table's
  `ath`, `circ_ratio` and `circ_fd`, and in `refused` the first rule failed
  or `held` / `pending`, always `turnover_14d` (the coin's `t14` in the
  market-data bucket's `derived/bybit/turnover_14d.json` as last loaded, null
  when unknown) and `turnover_asof` (that table's `asof`, null without one),
  and under `max_runup` the symbol's low over its
  span in `runup_low`, and in `runup_hours` whether that low took its hour
  bars, and `index_discount`, `index_discount_now`, `oi_rise_30m`,
  `oi_rise_240m` where the bot has seen them, `oi_rise_5m_now` (the open
  interest of the trigger's snapshot over that of one 285 to 315 seconds
  before it, - 1; left out without one; no rule reads it), and under `squeeze_guard`
  `squeeze_flagged` (when true, refused as `squeeze` unless an earlier rule
  refused it), `squeeze_index` (the guard's `index`: `before_minute` when it
  judges `index_discount`, `snapshot` when it judges `index_discount_now`), under
  `squeeze_guard` or `max_oi_rise_240m` `oi_source` (per boundary of the
  rises, `snapshots` or `history`), and under `max_oi_rise_240m` `refused`
  `oi_buildup` when no other rule refused it and `oi_rise_240m` is at or above
  the limit) or `due` (whether it opened; under `max_runup` judged again, with
  `runup_low` and `refused` `runup`; under `min_turnover_14d` judged again,
  `refused` `turnover`; for a trigger whose rises lacked a
  boundary, the rises filled from the open-interest history, `oi_source`,
  under `squeeze_guard` `squeeze_flagged`, `squeeze_index` and `refused`
  `squeeze`, and under `max_oi_rise_240m` `refused` `oi_buildup`; on paper, `refused` `delisting`
  for a symbol the exchange has scheduled to delist), or, on paper under
  `squeeze_guard.release`, `defer` (a flagged trigger held back:
  `deferred_ts`, `deferred_price`, and the trigger's `index_discount`, whatever
  the guard's `index`, and rises), `release` (the
  settlement in `settlement_ts` / `funding_rate`, `lag_seconds`,
  `wait_hours`, `since_deferred`, `late`, the run-up low and `runup_hours`,
  `index_discount_now`, the rises, `positions` held before it, `opened`, and
  in `refused` why not: a rule, `held`, `pending`, `delisting`, `listed`, `runup_unknown`,
  `not_taken` (slots, exposure or cooldown) or `missed`; `price` 0 and no quote for a symbol
  without a ticker) or `expire` (`deferred_ts`, `deferred_price`,
  `wait_hours`; no quote); or, on paper, once per
  position per run, `stop` (the snapshot that reached the resting stop, with its
  trigger in `stop`) or `time_limit`; each with the price and the ticker's
  best bid and ask. For comparing the bot with a
  replay of the same trades; nothing reads it back.
- `{user_id}/{bot_id}/engine_fills/<YYYY-MM-DD>.jsonl` — that bot's fills of
  one UTC day, one JSON object per line in the backtest report's `Fill`
  shape (`ts, symbol, side, order_side, qty, price, fee, reason`), and
  `released: true` on the fills of a position a `squeeze_guard.release`
  opened, for reconciling paper against a backtest of the same period. The console's
  trade history replays the whole log from an empty account to give each
  fill its PnL, so a log that outlives its account misprices what follows.
- `{user_id}/{bot_id}/engine_live_state.json` and `engine_live_fills/` — a
  self-built engine bot trading a real key: what the exchange does not report
  (ladder leg, partial closes, the orders behind both, opening time, best price
  and close, executions already applied), saved every minute and after every
  fill, and its fills in the same shape. No other service reads them. Without
  the state a bot refuses to start on an account that is not flat.

## S3 (market data)

The market-data bucket (`{project}-{env}-market-data`, private, `terraform/envs/dev/hl-candles.tf`) holds Hyperliquid 1m candles for the strategy lab's backtests, the market recorder's `live/` objects and the Bybit turnover table derived from them (both below). Hyperliquid serves only the latest 5000 candles of an interval, so the candles here are the only history. `hyperliquid/1m/{COIN}/{YYYY-MM-DD}.json` is one UTC day of one coin, the `candleSnapshot` rows as served (`t`, `T`, `s`, `i`, `o`, `c`, `h`, `l`, `v`, `n`; prices and volume as strings), written once by the `hl-candle-collector` Lambda for every coin a `predefined/` Hyperliquid template approves. A minute without trades has no row; a day with none at all (a coin Hyperliquid does not list) is stored as `[]`, so it is not fetched again. `scripts/hl_candles_pull.py` mirrors the prefix into the passivbot checkout and writes passivbot shards under `caches/ohlcv_hl_1m`.

The market-data bucket also holds `live/<dataset>/dt=<YYYY-MM-DD>/<HHMMSS>_<first ms>.jsonl.gz`, written by the market recorder (`pbtb-rec`, `engine/crates/engine-recorder`, `terraform/envs/dev/market-recorder.tf`): gzip JSON lines `{"t":<receive ms>,"d":<payload as served>}`, one object per dataset per ten-minute flush, named after its first row (UTC). Datasets: `bybit/liquidation` (each `allLiquidation.<symbol>` push), `bybit/tickers` (`/v5/market/tickers?category=linear` result, each minute; the `hl-candle-collector` Lambda reads the first row of each UTC day for the turnover table below), `bybit/instruments` (instruments-info pages, daily), `bybit/depth` (every perpetual each two minutes: `{"s","ts","bid","ask","b","a"}`, where `b` / `a` are the USDT resting within 0.1, 0.25, 0.5, 1, 2, 3, 5 and 10 % of the mid; `null` where the 200 levels served end before that distance), `bybit/orderbook` (the `/v5/market/orderbook` result every ten seconds, 200 levels a side and 1000 in the first of each minute, for up to 20 symbols that move hard or pay extreme funding, and for an hour after; limits in `depth.rs`), `hl/asset_ctxs` (`metaAndAssetCtxs`, each minute), `hl/leaderboard` (the top 1000 rows by month PnL, all-time PnL and account value, daily), `hl/positions` (`{"user","state"}` with `clearinghouseState` for the 200 followed accounts, every five minutes), `gaps` (`{"dataset","last_data","error"}` when a stream dropped, or with `"until"` when a Bybit rate limit paused both order book datasets; liquidation rows add `"group"` and `"replica"`: each topic group runs on two connections and records a message once, so data is lost only where both replicas of a group were down at once or at a `"resubscribe"` row; a message is deduplicated whole, so readers should still deduplicate liquidations on `(s, T, S, v, p)`). Data is kept, never rewritten; the task role can only put under `live/`.

`derived/bybit/turnover_14d.json`, in the same bucket, is each Bybit linear contract's median daily turnover, written by the `hl-candle-collector` Lambda at the start of its daily 00:15 UTC run and read by the self-built engine's spike bots on a line whose task definition sets `MARKET_BUCKET` (`pbtb1-paper`), at their start and each hour (`asof`, `asof_ms` and each `t14`; `engine/docs/DESIGN.md`, Known limits): `{"asof","asof_ms","updated_ms","window_days","min_days","symbols":{"<SYMBOL>":{"t14","days"}}}`. The first `bybit/tickers` row of a UTC day, if received within ten minutes after midnight, gives every symbol's `turnover24h` for the day that just ended; `t14` is the median over the last 14 such days, `null` when the symbol has fewer than 7 (`days` counts them). `asof` is the last UTC day the table covers, `asof_ms` the end of that day and `updated_ms` the time of the write. When the newest row is missing the table is written with an older `asof` and the run fails; with fewer than 7 of the 14 rows, or a failed S3 call, nothing is written and the previous table stays. It is derived data, rewritten by every run: it may be deleted, and the next run rebuilds it from `live/`.

The exchange-archive bucket (`{project}-{env}-exchange-archive`, private, versioned, no lifecycle rule; `terraform/envs/dev/exchange-archive.tf`) keeps every Bybit bot's raw history (a paper bot has none), because Bybit serves only the last two years and the return curve keeps daily aggregates alone. `{user_id}/{bot_id}/bybit/{dataset}/{YYYY-MM}.jsonl` is one UTC month, one row per line exactly as Bybit returned it, in fetch order (each 7-day window newest first, the windows oldest first; sort by `transactionTime` / `execTime`): `transaction-log` (`/v5/account/transaction-log`, the unified account, every category and coin) and `executions` (`/v5/execution/list`, linear fills in the settlement coin). The collector Lambda writes it on a monthly rule (`detail.job = "raw-archive"`, 03:00 UTC on the 2nd): it lists what a bot has and fetches each complete month missing, oldest first, back to the `backfill_days` horizon, so the first run back-fills and a missed run is made up by the next. An empty month is stored empty so it is not fetched again; the horizon's month is partial, its `from-ms` metadata says where it starts. A run near the Lambda deadline stops between months and logs `pending`; invoke it again with the rule's input to carry on.

## S3 (return curves)

The collector reads each exchange its own way into one neutral ledger: Bybit's signed transaction log, which carries the balance after every entry, and on Hyperliquid the public `info` queries keyed by the account address (fills' closed PnL net of fees, funding, the non-funding ledger's transfers), with the balance walked back from the account's cash at the time of the read. The index is time-weighted: a deposit or withdrawal splits its day, and each part's PnL is set against the balance it traded with (`growth` in the stored day); a deposit at least 20 times what was left is a re-funding, which restarts the index from 100. A day stored without `growth` in which money moved is read again from the exchange by the bot's next run. The daily rule (01:00 UTC) rebuilds every bot's series; the five-minute job also rebuilds a real Bybit bot's after new trades or once a day has closed, and the showcase's after every read, and the console brings a paper bot's up to its account's balance. On a real Bybit bot's series each closed day also has the open PnL at its close (`open_usdt`, `open` in the stored day), which the exchange keeps no history of: the recorded trades under `_fills/` give the positions then held and Bybit's daily mark-price candles their price. Every close is checked against the PnL Bybit booked on it, and the size held against each funding settlement; while a position's trades do not add up its days have none, and they are not guessed. A paper bot reaches no exchange: its ledger is its simulated account's fills and funding settlements (the same reader as `GET /bots/{id}/paper-fills`), realized PnL less fees and funding paid walked forward from the starting balance its secret stores, recomputed whole each run with no `_state/` file; the curve is realized-only (open positions do not move it) and follows the account of the newest fill when the bot moved between runtimes. The accounts under `closed_accounts/` go beside it as `earlier_accounts[{points}]`, each with its own index from its own starting balance and in none of the totals. Money fields named `usdt` hold the exchange's quote coin: USDC on Hyperliquid.

The chart bucket (`{project}-{env}-return-charts`) is the collector's, keyed by tenant like the config bucket: `charts/{user_id}/{bot_id}.json` is the series the API serves to the bot's owner (`GET /api/v1/bots/{id}/returns`, `GET /api/v1/overview`), whose `capital_resets`, with the config switches, also decide where `GET /bots/{id}/live-fills` and `GET /accounts` start a real bot's totals, and whose `paid_in` gives `GET /accounts` what was put in, `_state/{user_id}/{bot_id}.json` the accumulated ledger only the collector reads. The prefix is one Terraform local shared by the collector and the API function. The console reads a tenant's curves through the API after sign-in.

`charts/_fills/{user_id}/{bot_id}/` holds a real Bybit account's trades and funding settlements for `GET /bots/{id}/live-fills` (`src/infra/livefillstore.rs`): `{YYYY-MM}.json` is one UTC month's rows, each under Bybit's own entry id, `index.json` each month's totals and `through_ms`, up to when the account was read, and `account.json` its balance (in USDT, open PnL left out, other coins at their worth in it), open USDT perpetual positions (each with the mark price it was read at) and waiting `orders` (`null` when only they could not be read) at `read_ms`, for `GET /accounts`. The collector Lambda refreshes them every five minutes (`detail.job = "live-fills"`): the balance, positions and orders from `/v5/account/wallet-balance`, `/v5/position/list` and `/v5/order/realtime`, the trades from the transaction log, the linear entries of type `TRADE`, `SETTLEMENT`, `LIQUIDATION`, `ADL` and `DELIVERY`; the position side is the sign of the size left. Replaced versions under this prefix expire after a week. It is derived data: deleting a bot's directory makes the next runs read the account again from the start, which a bot whose key is moved to another Bybit account needs, or it keeps the old account's trades and reads the new one's only from then on.

`charts/_market/btc_trend.json` is the daily market check behind the console's BTC alert (`src/infra/markettrendstore.rs`): the last finished UTC day (as a day number from the Unix epoch), Bitcoin's close and 200-day average, and the runs of closes above it that still last or ended within 30 days. The five-minute job makes it from Bybit's public daily candles, first thing in its run, whenever the last finished day is not stored yet; a failed check is tried again by the next run.

`public/` is the one prefix that leaves the bucket: the showcase CDN serves it (`terraform/envs/dev/showcase-cdn.tf`; the bucket's only policy, pinned to this prefix and to that distribution), and the site's showcase and catalogue pages read it from there. It holds `public/index.json` (every showcase bot: opaque id, name, exchange, link or `null`, current return, a 30-day sparkline) and `public/bots/{id}.json` (the curve in percent per day, its `windows`, the config switches, capital resets and `runs` each with the rounded capital the bot ran at, never a balance or a realized figure). A real Bybit bot's curve is on the money put in from `paid_since` on, by the rule the owner's console draws (`Capital::curve` in `src/domain/returncurve.rs` and `site/src/chart/paidInCurve.ts`, held together by `tests/fixtures/paid_in_curve.json`), and ends at the positions' worth when the account was read, `generated_at`; each of its `windows` is a look-back of 30, 90 or 180 days that opens after `paid_since`, counted from its own start (`last_days` beside `Capital::curve`), as its percentages alone do not tell it, with no points where nothing was held, and a look-back not among them reaches back to `paid_since`; each of its `runs` is one config on one stake, counted from its own start. A curve without `paid_since`, as a Hyperliquid bot's, is the time-weighted index. `{id}` is `sha256("{user_id}#{bot_id}")` cut to twelve hex characters: a collision-safe key across tenants (bot ids are per-tenant names), not a shield for the `user_id`, which a keyed hash would be. The published set is every bot, but a paper bot, whose account row is the operator's and that is on the showcase (`showcase`, or with no choice made, `public_url`); the switch neither lists nor publishes a paper bot. Two writers keep the prefix to it, both in `infra::showcasestore` and both rebuilding `index.json` from the files present, with `Cache-Control: public, max-age=30`: the showcase switch (`PUT /api/v1/bots/{id}/showcase`) writes or removes that one bot's file as it saves the choice, and the collector, whose daily run writes every published bot's file and whose five-minute job each published Bybit bot's; both remove the files of bots not published, deciding on the rows as they re-read them just before writing.

`public/templates/audience.json` is the public catalogue's overlay: `{generated_at, published[template id], templates[{name, title, title_zh, engine, exchange}]}`, the templates offered to everyone, exactly what `GET /api/v1/templates` lists a member, each described by what that listing shows and its engine line, never a parameter or the description. The site's catalogue pages read it over the committed backtest snapshot (`site/templates/index.json`): a snapshot template it names is published and one it does not is retired, and with no overlay, or none within 3 s, the snapshot's own `audience` holds. A published template the snapshot holds no backtest of (not rerun since its upload, or on an engine line `scripts/backtest_templates.py` has no checkout for) is listed from `templates`, marked as having no backtest, so a publish shows on the public pages within the overlay's cache, not at the next snapshot rebuild. Three writers, each rebuilding it whole from `predefined/` with `Cache-Control: public, max-age=30`: the template switch (`PUT /api/v1/templates/{name}/audience`, `infra::templateaudiencestore`) after it saves, an unchanged audience included, a new title of a published template (`PUT /api/v1/templates/{name}/labels`), and each template script that rebuilds the snapshot from S3 (`scripts/backtest_templates.py` and the scripts that call its `write_index`), so an overlay never outlives a newer snapshot. Two switches racing can each miss the other's save; the next switch repairs it.

`showcase/bots/{id}.json` is the same artifact for every bot on the operator's account but a paper bot (whose curve is never published), shown or not, written by each daily run and, of a published Bybit bot, by the five-minute job; the switch publishes from it with the name and link overwritten from the row. It is private (no bucket policy names it; only the collector's and the API function's roles read it) and never deleted, so a bot recreated under the same id, or an account given the operator role back, publishes its last collected curve until the next run replaces it.

## Tenant isolation

`user_id` is the tenant isolation boundary. Every DynamoDB row lives under `pk = "user_id#<user_id>"`, and every S3 object lives under the `{user_id}/` prefix, so a caller must only ever touch their own data. Derive the `user_id` from the authenticated principal (the account a Telegram sender's `telegram` identity row resolves to, or a verified token's linked subject), never from client-supplied input, and validate it before any read or write. Treat any cross-`user_id` access as a privilege-escalation bug.
