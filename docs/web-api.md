# Web API

The REST surface the browser console drives. `src/interface/api/` is a sibling
of `src/interface/mcp/` and `src/interface/telegram/`: all three adapters call
the same use cases, so the exclusive start lock and the tenant boundary hold for
a `fetch` from a browser exactly as they do for a tool call or a button press.

It is served by the same Lambda as the MCP surface (`mcp_http`), under
`/api/v1`, behind the same bearer check. One token, one host, one way of being
turned away.

## Why it exists next to MCP

Three things the web needs that the MCP surface must not, or need not, offer:

- **Key entry.** Adding a bot with real keys means entering exchange keys. A
  tool argument lands in a model's context and a transcript, so `add_bot` is
  absent from MCP by design (its `add_paper_bot` takes a name and a balance, no
  credential); a browser posting over TLS has no such audience. `POST /bots` and
  `POST /bots/{id}/go-live` are the only routes on any surface that accept a
  secret. The body is handed to the use case and nothing of it is logged or echoed.
- **Signing up.** `POST /signup` creates the account a principal is resolved
  from, so it is the one route that answers a subject with no account. A tool
  cannot be reached before that account exists.
- **JSON in, JSON out.** A tool result is text a model reads; a page wants
  status codes and structured bodies.

Everything else but the alerts and the market data has a tool beside it ([mcp.md](mcp.md)), rendered by the same
functions (`src/interface/describe.rs`), so the two surfaces answer with one
shape.

## What it never returns

🔴 **A strategy's parameters.** A template's config is what makes a bot worth
running, and a caller who can read it can run it anywhere. No route returns a
config: templates and bots are *described* — name, description, sides, coins,
risk level, exposure caps, leverage, engine line — and the `bot` section stays on the server.
`tests/web_api.rs` asserts on the responses rather than trusting review.
One exception, for the operator's account alone: `config.rules` on the
operator's own bots, and `internal.changes` / `internal.rules` on `GET /templates`
(both below), so the console can list what a bot or a template filters by.

Note that the MCP tool `get_bot_config` does return the stored config. It is
the one call on any surface that does, and it sits behind a scope of its own
(`config:read`, [mcp.md](mcp.md)) that a signed-up user's token does not carry.
Keep it that way; do not add a config route here.

**Exchange keys**, as everywhere: `api_key` / `secret_key` are never part of a
response.

## Authentication

Identical to MCP: `Authorization: Bearer <token>`, verified by the same
`TokenVerifier` — with an issuer configured, a WorkOS access token audienced for
this function's URL whose subject has an account here (`POST /signup` is what
creates one) and whose account is active. The tenant is the token's; no route
takes a `user_id`, and a bot outside the caller's tenant answers exactly like a
bot that does not exist (404).

`POST /signup` is the one route that takes a verified subject *without* an
account: it creates the account (level 0, active) and writes the `workos`
identity, or answers with the account the subject already has. It is explicit
so that authenticating with Google is never, by itself, an account. The
shared-bearer transport names no subject and cannot sign anyone up (403).

| Refusal | Status | `WWW-Authenticate` |
| --- | --- | --- |
| no token, or one that does not verify | 401 | `error="invalid_token"` + `resource_metadata` |
| a token whose subject has no account (sign up first), or a suspended one | 403 | `resource_metadata` only |
| a good token without the scope a route needs | 403 | `error="insufficient_scope", scope="bots:write"` |

Scopes are two of the three MCP defines: `bots:read` for every `GET`,
`bots:write` for everything else. No route here asks for `config:read`.

The browser gets its token with the OAuth authorization-code flow + PKCE
against the issuer, as a **public** client (no secret), with
`resource=<this function's URL>` so the token's `aud` is this server. The client id and redirect URIs live with the issuer, not here: see
[workos.md](workos.md), including the environment-level CORS list the token
endpoint needs before a browser can complete a sign-in.

## Routes

All under `/api/v1`. Bodies and responses are JSON; every response carries
`Cache-Control: no-store`.

| Route | Scope | Telegram equivalent | Notes |
| --- | --- | --- | --- |
| `POST /signup` | — | — | verified subject in, account out: 201 `created` / 200 `existing`, `{user_id, vip_level}` |
| `GET /me` | read | — | `{user_id, vip_level, role, scopes, telegram, identities:[{provider, subject}]}`; `role` is `member` or `operator`; `telegram` is the bound Telegram id or `null` |
| `POST /me/telegram/bind-ticket` | write | — | `{token, url, expires_in}`: a one-time `/start` payload for the bot; `url` is the `https://t.me/<bot>?start=` deep link when `APP__TELEGRAM__BOT_USERNAME` is set |
| `DELETE /me/telegram` | write | `/unlink` | releases the caller's bound Telegram id so another can be bound; the `workos` identity has no release route |
| `GET /bots` | read | List | `{bots:[…]}`, each with observed `phase` |
| `GET /overview` | read | — | the console's first screen in one request: `{bots:[…]}` as `GET /bots` lists them, each with `config` described (or `null`) and `returns`, the series `GET /bots/{id}/returns` answers (`null` where there is none or it could not be read). One request, because concurrent ones to an idle Lambda each wait out a cold start |
| `GET /alerts` | read | — | `{alerts:[…]}`, what the console keeps at the top of every page until confirmed; empty when there is nothing. Each has `kind` and `id`: `bot_down` `{bot_id, name, paper, since}`, a bot switched on whose task has stopped (a row a lost ECS event left in `starting` or `stopping` raises none); and for the operator's account `btc_above_average` `{review, since, days, ended, close, average}`, Bitcoin's daily close above its 200-day average, one alert at the first close and another (`review: true`) at 14 in a row, which outlives the spell by 30 days; and `check_missing` `{last_day}`, the daily check behind it is more than six hours late, was never made or cannot be read (`id: null`: it ends only when the check runs). Worked out from the present state on every request (`src/usecase/get_alerts.rs`). No MCP tool has it |
| `POST /alerts/confirm` | write | — | body `{id}`; hides that alert for the account for good, the next event of its kind has another id. 404 when no open alert has the id |
| `GET /accounts` | read | — | what each of the caller's bots holds and has made, for the list and a real bot's page to price in the browser: `{accounts:[{bot_id, account, realized}]}`. `account` has the shape `GET /bots/{id}/paper-account` answers; a real bot's (`source` `bybit`) is its balance (in USDT, open PnL left out), open USDT perpetual positions and waiting orders (`null` when that read failed) as the collector last read them, every five minutes, at `saved_ms`. `realized` is `{net, since_ms, switched, refunded, put_in, before}`: realized PnL after fees and funding, a real bot's from where `live-fills` starts `current`, a paper bot's over its whole account (`since_ms` `null`). Either is `null` before the first read, on Hyperliquid, where no chart bucket is configured (a real bot), or when that bot's read failed. `put_in` is what a real account held at `since_ms` and every deposit since, so a withdrawal does not lower it, and `before` what its return series counts as realized before that moment; both `null` on a paper bot and until the collector has written `paid_in`. The list and the column of bots beside an open one ask after `GET /overview` and then every minute, a real bot's page every minute, the returns page once |
| `GET /market/klines` | read | — | query `symbol` (Bybit's spelling, `SOLUSDT`), `interval` (`1`, `5`, `15`, `60`, `240`, `D`), and optionally `end` (Unix ms) and `limit` (at most and by default 1000) → `{klines:[[start_ms, open, high, low, close, volume, turnover]]}`, oldest first, volume in the coin and turnover in USDT: a USDT perpetual's candles from Bybit's public API, for a browser whose network cannot reach the exchange. The console reads Bybit itself and asks here only then, or when its reader picks the server. 400 for a missing or malformed parameter, 404 for a symbol Bybit does not list. No MCP tool has it |
| `GET /market/ticker` | read | — | query `symbol` → `{last, mark, index, change_24h, high_24h, low_24h, volume_24h, turnover_24h, spot_turnover_24h, open_interest, open_interest_value, bid, ask, funding:{rate, next_ms, interval_hours}}`: the contract's market figures as Bybit gives them now, for the same reader. `change_24h` is a fraction; `volume_24h` and `open_interest` are in the coin, `turnover_24h` and `open_interest_value` in USDT; `spot_turnover_24h` is the coin's own spot turnover on Bybit in USDT, `null` too where it has no spot market there or that read failed; every figure but `last` and `mark` is `null` where Bybit has none. `funding.rate` is a fraction of the position's value, which longs pay to shorts while it is positive and shorts to longs while it is negative; `next_ms` the settlement it applies to; `interval_hours` `null` where Bybit does not say; `funding` `null` on a contract that settles none. 404 for a symbol Bybit does not list. No MCP tool has it |
| `POST /bots` | write | Add bot | `{name, exchange?, api_key, secret_key, overwrite?}` (`exchange` is `bybit`, the default, or `hyperliquid`, where `api_key` is the account address and `secret_key` an API wallet's private key; malformed credentials are a 400) → 201 `added`; 409 `already_exists` unless `overwrite: true` (then 200 `overwritten`: keys rotated, id and desired state kept) |
| `GET /bots/{id}` | read | State | bot + observed runtime + `config` described (or `null`) + `image`: the live task's task definition, `repo:tag` (no registry host) and digest (or `null`) |
| `DELETE /bots/{id}` | write | Delete API key | body `{confirm: "<id>"}`; drops the row, the config and the keys |
| `POST /bots/{id}/start` | write | Run bot | claims the start lock; `started` / `already_running` / `already_starting`; 409 `stopping` (retry); 403 `quota_exceeded` past the level's ceiling |
| `POST /bots/{id}/stop` | write | Stop bot | `stopped` / `not_running` / `already_stopping`; 409 `start_in_progress` (retry) |
| `POST /bots/{id}/restart` | write | Restart bot | `restarting` (the task stops with desired state kept on; the reconcile Lambda relaunches it) / `started` (nothing was running); 409 `start_in_progress` / `stopping` (retry); 403 `quota_exceeded` for a bot that is off past the level's ceiling |
| `POST /bots/{id}/go-live` | write | — | moves a paper bot's strategy to a real account: `{name, api_key, secret_key, leverage?}` → 201 `created` with the new `bot`, or `{bot_id, leverage?}` → 200 `replaced` with an existing one, which keeps its name and key. Either has the paper bot's stored config (its edits included) and runtime and is left switched off; the paper bot is not touched. The existing bot's own config is overwritten (the bucket's object versions keep it; no route brings it back), and its account is not checked for open positions or orders. `leverage` (1–125) is required for a self-built engine config, where it is written as `live.real_money`, and a 400 on a passivbot config, which carries its own; what the engine refuses on a real account (engine/docs/DESIGN.md § Real accounts) is found out at its start, not here. 409 `already_exists` for a new bot's name or id in use, 409 `target_not_stopped` for an existing bot with a task, 409 `not_paper`; 400 for a key another of the account's bots uses, an existing bot that is paper or on another exchange, and a paper bot with no config |
| `PUT /bots/{id}/sides` | write | Sides | `{side: "long"\|"short", enabled}` |
| `PUT /bots/{id}/runtime` | write | Runtime | `{runtime: "py"\|"rs"}` |
| `POST /bots/{id}/template` | write | Choose config | `{name}`, applies on the next start or restart; 403 `insufficient_level` for a template above the caller's level, 403 `operator_only` for an operator-only template unless the account is the operator's; 400 for a self-built engine template without `live.real_money` on a bot with a real key, which the engine would refuse to start |
| `GET /bots/{id}/balance` | read | Balance | 501: a placeholder in the Telegram bot, so a placeholder here |
| `GET /bots/{id}/returns` | read | — | the bot's return series as the collector wrote it: a return index plus realized PnL in the settlement coin (`realized_usdt` / `cum_realized_usdt` per point, `total_realized_usdt` overall), on a real Bybit bot `open_usdt`, the open PnL at that day's close, absent on the running day and where it cannot be told, `paid_in[{ts, usdt}]`, the net money paid in from the end of that day on, an entry for each change, and for a paper bot that was started over `earlier_accounts[{points}]`; 404 until it has; 501 where no chart bucket is configured |
| `GET /bots/{id}/live-fills` | read | — | the trades and funding settlements of a bot on a real key, as the collector last read them from Bybit (every five minutes, back to the two years it serves): the shape of `paper-fills` below with `through_ms`, up to when the exchange was read (`null`, over an empty list, before the first read and always on Hyperliquid, which is not collected), and `current`, the same totals from one moment on: `{since_ms, switched, refunded, total, trades, fees, funding, realized_pnl}`. That moment is the last recorded switch to another config (`switched: true`; when it was chosen, so trades before the bot's next start are still the earlier config's); on an account that was emptied and funded again no more than 30 days before that switch, or after it, the UTC day the present funds arrived instead (`refunded: true`, the last of the return series' `capital_resets`), so switches made while settling on a config do not restart the count; with neither recorded (both `false`) when the bot was added (`null` before the first read). The balance less the net is what the account held at that moment and was paid in since; the console opens on those rows and sums nothing over the whole history, which other configs or a person may have traded. `source` is `bybit`; `reason` is read from the order's client id (older passivbot ids name the type without its size variant), `unknown` for an order no bot placed, and is `liquidation`, `adl` or `delivery` where the exchange closed the position; `maker` is always `null`; it is the account's history, whichever config or person traded it; 409 `paper` for a paper bot; 501 where no chart bucket is configured |
| `GET /bots/{id}/paper-fills` | read | — | a paper bot's simulated trades and funding settlements, which reach no exchange: `{bot_id, total, trades, truncated, fees, funding, realized_pnl, fills:[{ts_ms, symbol, side, position_side, qty, price, fee, pnl, funding_rate, reason, maker, source}]}`, oldest first, the newest 10 000 (`truncated` past that; totals cover all); read from the running paper account of each runtime, never from `closed_accounts/` (`source`: `rs`, `py`, `pbtb1`; [data-model.md](data-model.md)); `reason` is passivbot's order type or the engine's reason, `liquidation` on a fill that closed a liquidated account, or `funding` on a settlement, whose `side` is empty, `qty` the position it was paid on, `price` what valued it, `pnl` the amount received (negative: paid) and `funding_rate` its rate (`null` on a fill); `total` counts rows, `trades` fills only; `funding` is the net received, in neither `realized_pnl` nor `fees`; `pnl` (before fees) is what the runtime recorded (`null` where it recorded none), or for `pbtb1` replayed from the whole fill log with the engine's average-entry rule (`null` for a reduce with nothing held); `maker` is `null` where the runtime does not record it; `realized_pnl` is `null` when any fill lacks `pnl`; 409 `not_paper` for a bot on a real key |
| `GET /bots/{id}/paper-account` | read | — | a paper bot's simulated account as its runtime last saved it: `{bot_id, account: {saved_ms, balance, positions:[{symbol, position_side, qty, entry_price}], orders:[{symbol, side, position_side, qty, price, conditional, reason}], source}}`, `account` `null` before the first run saves one; `orders` are the ones waiting for their price, `conditional` where `price` is a trigger, `qty` 0 where the whole position closes, `reason` as on a fill, and `null` where they were not read; `balance` is realized (starting balance plus realized PnL less fees and, on `rs` and `pbtb1`, net funding paid); of a bot moved between runtimes, the account saved last; no market price, so the console prices the positions itself from Bybit's public ticker stream; 409 `not_paper` for a bot on a real key |
| `PUT /bots/{id}/leader` | write | — | `{url: string\|null}` → `updated` / `unchanged`; the page, on the bot's exchange, of the copy-trading leader a paper bot replicates, which every bot answer carries as `leader_url` (`null` where none); 400 for a link off the exchange's site, 409 `not_paper` for a bot on a real key |
| `PUT /bots/{id}/showcase` | write | — | `{public: bool}` → `updated` / `unchanged` with `public` and `published`; puts one of the caller's bots on the public showcase page or takes it off, keeping its `public_url` either way, and writes or removes its public artifact at once, which the showcase CDN serves within about half a minute (`published`: whether the artifact is on the public prefix now, `false` for a hidden bot and for a shown one with no collected curve yet); a publish fault after the choice is saved answers 503 `retryable` or 500, and repeating the call repairs it; 403 `operator_only` unless the account is the operator's |
| `GET /showcase` | read | — | `{bots:[{bot_id, name, exchange, public_url, public}]}`: the caller's own bots as showcase candidates; 403 `operator_only` unless the account is the operator's |
| `GET /templates` | read | Choose config | `{templates:[{name, title, title_zh, engine, exchange, min_vip_level, audience}]}`; `engine` is the engine line (`v9`, or `pbtb1` for the self-built engine), null on an unreadable stamp; a template applies to bots of its `exchange` only; nothing is hidden by level; `audience` is `everyone` (published) or `operator` (retired), and an `operator` one is listed to the operator's account only, whose rows alone carry `internal` (below), which the console's Configs, Bots and bot pages read |
| `GET /templates/{name}` | read | — | the template described (with `min_vip_level`), never its parameters; 404 for an operator-only one unless the account is the operator's, as for an unknown name |
| `GET /backtests` | read | — | `{backtests:[…]}`: the headline rows (the shape of the site's `templates/index.json`, no curve) of the backtests kept off the public site, which are the self-built engine's templates ([data-model.md](data-model.md), `backtests/`); only the templates `GET /templates` lists the caller; empty when none was uploaded |
| `GET /backtests/{name}` | read | — | one of them with its curve, the shape of the site's `templates/<name>.json`; 404 for a template with none and, the same, for one the caller is not listed |
| `PUT /templates/{name}/audience` | write | — | `{audience: "everyone"\|"operator"}` → `updated` / `unchanged` with `audience`; publishes or retires a listed template by rewriting its object (404 for a name `GET /templates` would not list, so no object is created); 403 `operator_only` unless the account is the operator's; then republishes the public catalogue's overlay, an unchanged audience included, which the showcase CDN serves within about half a minute; a publish fault after the save answers 503 `retryable` or 500, and repeating the call repairs it |
| `POST /templates/{name}/fork` | write | — | `{kind: "variant"\|"next", patch, label, notes?, title?, title_zh?}` → 201 with the new template's lineage (below); `patch` is a JSON Merge Patch (RFC 7386) of the parent's config; the new template is operator-only; 400 for a patch that writes `pbtb`, `lab` or a per-bot value, that changes nothing, or that leaves no launchable config, for a blank `label`, and for a `next` of a parent that has one or is not on the main line |
| `PUT /templates/{name}/labels` | write | — | `{label?, notes?, title?, title_zh?}` → the four as they are now; one left out stays, a blank `label` or `notes` removes it, a blank title is 400; a title of a published template also republishes the public catalogue's overlay, with the faults of `audience`; the console's template page sets the first two |
| `PUT /templates/{name}/parent` | write | — | `{parent, kind}` → the lineage; names the parent of a template made without the record (`fork.adopted`), and on the parent already recorded changes `kind` alone; `parent: null` removes the record; 400 for a parent that is not in the catalogue, is the template or comes from it, for a `next` as above, and for making a version that has a `next` a `variant` |
| `POST /templates/{name}/promote` | write | — | no body → the lineage of the main line's last version, which is the experiment itself (`kind` now `next`) or, where the main line has moved on, a new template with the experiment's change made to that version (`fork.merged_from`); 400 for a template that is no experiment, one whose main line is archived, one whose parent was edited since the fork, and a change to a value the main line changed too |

A template is addressed by its opaque id (`tpl-…`) and read by its `title` /
`title_zh`, which every described config carries alongside `template_name`,
with its `style` and `generation`: the console shows the generation as a tag and
the style as a Setup row (the tag beside it, the position class, is
the published backtests' `positions`). `GET /templates`
lists each id with both titles. The console names a template by the published
backtests' titles where it holds them and by the listing's elsewhere; on the
operator's pages `internal.label` comes before either.

Config changes take effect on a bot's next start or restart. A running task
keeps the config and the binary it started with; `POST /bots/{id}/restart` is
how a change is applied to one.

`config.exposure_caps` is the most each side may hold,
`[{side, limit, usdt, implied}]`: `limit` is position value over balance (equity
on the self-built engine), all coins together. It is the risk level on
passivbot and `strategy.risk.max_total_exposure` on the self-built engine. An
engine config that sets none gets `implied: true` and the cost of its positions
with every slot open and every add filled (`src/domain/engineladder.rs`), an
aggregate that names no parameter; a ladder sized in USDT is divided by a paper
bot's starting balance, and for a bot on a real key, whose balance is not known
here, is given as `usdt` with a `null` `limit`. Exchange minimum orders are not
counted. Both are `null` where the figure needs that balance (a per-symbol cap,
USDT and fraction sizes mixed) or is more than any margin covers: over 100 times
the account, or over 100M USDT where its size is not known. A side switched off or capped at zero
is left out; the whole field is `null` where the config could not be read.

`config.rules` is on `GET /overview` and `GET /bots/{id}` for the operator's
account only, absent for anyone else: the blocks of a
self-built engine's `entry.spike` strategy that decide when it opens, how much
and when it closes, `{side, spike, market_gates, universe, ladder, symbols, exit,
risk}`, as the config holds them; `null` on any other strategy. The wording and the comparison of bots
are the site's (`site/src/data/rules.ts`), which shows a field it has no words
for by its name. Beside it, `config.fingerprint` is the sha256 of the config's
trading content, equal to the template's `internal.fingerprint` while neither
was changed.

`internal`, on the operator's `GET /templates` rows, is the template's own
record (`lab`, [config-transfer.md](config-transfer.md)) read against its parent:
`{label, notes, fork, fingerprint, parent_moved, parent_missing, changes, rules}`.
`fork` names the parent (`null` without one); `parent_moved`: the parent's
trading content is not what it was at the fork; `parent_missing`: the parent is
not in the catalogue. `changes` is `[{path, from, to}]` against the parent as it
is now (`from` absent on a new path, `to` on a removed one), `null` without a
parent to compare with; `rules` is what `config.rules` is on a bot.

The four routes that write a template's family are the operator's alone (403
`operator_only`), answer 404 for a name `GET /templates` does not list, and write
template objects only: no bot's config is read or written and nothing starts or
stops. A lineage is `{name, fork, fingerprint, change_count, changes}`, `changes`
as in `internal`, `[]` without a parent. The catalogue has no lock: two forks at
once can both become a parent's `next`.

A bot's risk level (per-side wallet exposure, and the leverage derived from
it) comes from its template and is not a setting on any surface: there is no
route, tool or button that writes it. `UpdateRiskLevelUseCase` stays in the
use-case layer without an adapter.

`GET /bots/{id}/balance` is a placeholder in the Telegram bot too (`$0.00`), so the API
mirrors it rather than inventing behaviour; `GET /accounts` carries a balance
up to five minutes old. One read on request has an
infrastructure cost, not a code cost: the exchange keys are IP-whitelisted to
the NAT's elastic IP, and `mcp_http` runs outside the VPC with no NAT egress,
so no signed request of it is accepted (public market data, as `GET /market/*` reads, needs no key). Doing it means moving the function into
the VPC behind the NAT, which is its own piece of work.

As `mcp_http` runs outside the VPC, `GET /market/*` never spends the bots' own
request limit at Bybit, which is counted by address. It goes out by an address shared with other AWS
customers, so Bybit can answer `10006` "too many visits" because of them;
`BybitMarket` asks again twice before the read fails.

Errors: `400 {error}` for the caller's own input (including the validation
errors a use case raises, verbatim), `403 {error, message, …}` for what the
account's level or role does not allow (`quota_exceeded {limit}`,
`insufficient_level {required, current}`, `operator_only` — `error` is a code, `message` the
same in words; the site keeps the session on these, unlike the token refusals
above), `404 {error:"not found"}`, `409 {status,…}` for a write the bot's state
does not admit right now, and `500`/`503 {error, retryable}` for a use-case
fault — redacted the way a chat reply is, to a category and a correlation id,
with the cause logged under that id.

## Levels

An account's `vip_level` (0–9, `GET /me`) sets what it may do; the table is
`src/domain/entitlement.rs`. Level 0 runs one bot at a time, each level adds
one, level 9 is unlimited; the count is over bots switched on (desired state),
so a bot that is on but between tasks holds its slot, and starting a bot that
is already on never trips it. A template may ask for a level
(`pbtb.min_vip_level` in its JSON, absent = 0): applying one above the caller's
is refused, listing and describing are not. A template may instead be retired,
the operator's alone (`pbtb.audience: "operator"`, absent = everyone): a member is
not listed it, is refused applying it, and is answered 404 when asking for it by
its id. The operator switches it with
`PUT /templates/{name}/audience` (the console's Configs page). Levels are changed with
`python scripts/ops/pbtb_ops.py set-vip`; lowering one stops nothing, it
only refuses the next start past the new ceiling.

Every write is logged with principal, route, bot or template id and outcome.

## CORS

The Function URL carries the CORS policy (`web_origins` in
`terraform/envs/dev`); AWS answers the preflight at the edge and the function
never sees an `OPTIONS`. The allowed origin is the console's, nothing wider. No
credentials flag: the token is a header, never a cookie.

## Running it

Nothing beyond `mcp_http`: the surface is on by construction whenever that
function is. Code updates go through
`gh workflow run lambda-deploy.yml --ref main -f target=mcp-http`; the CORS
policy is a scoped apply of `aws_lambda_function_url.mcp_http`.

Verify without credentials:

```bash
curl -i "$URL/api/v1/bots"                       # 401 + WWW-Authenticate
curl -i -X OPTIONS "$URL/api/v1/bots" \
  -H 'Origin: https://iengai.github.io' -H 'Access-Control-Request-Method: GET'   # 200 + allow-origin
```
