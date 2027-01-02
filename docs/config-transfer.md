# Config transfer: passivbot config → our S3

How a raw passivbot config becomes a usable strategy/bot config in our platform,
and **exactly which custom properties we adjust** at each stage. Everything not
listed here is left as passivbot produced it.

## Stages and S3 layout

Bucket: `scalable-cluster-dev-bot-configs`

| Stage | S3 key | Who writes it | Custom properties touched |
|-------|--------|---------------|---------------------------|
| Predefined strategy | `predefined/<id>.json` | `scripts/transfer_config_to_s3.py` | `pbtb`, `lab` (and nothing else) |
| Per-bot config | `<user_id>/<bot_id>/<bot_id>.json` | telebot use cases | `live.user`, `live.forced_mode_<side>`, `bot.<side>.total_wallet_exposure_limit` (v8: `bot.<side>.risk.total_wallet_exposure_limit`), `live.leverage`; on v9 the paths in the table below |
| API keys | `<user_id>/<bot_id>/api-keys.json` | provided per bot | — |

At runtime the ECS task's `entrypoint.sh` downloads `<user_id>/<bot_id>/<bot_id>.json`
and `<user_id>/<bot_id>/api-keys.json`, then runs `python src/main.py configs/<bot_id>.json`,
which launches passivbot live (the user is read from `live.user`). The v9 image
(`deploy/passivbot-image-v9/`) first drops `pbtb`/`lab` from its local copy, then
runs `passivbot live configs/<bot_id>.json -u <bot_id>`.

## Stage 1 — predefined transfer (the only schema addition)

A raw passivbot optimizer/strategy config is already valid; the transfer adds
**two top-level objects and nothing else**, split by who may read them: `pbtb`
is the console's, `lab` is ours.

### `pbtb` — what the console reads

```json
"pbtb": {
  "name": "tpl-35c6wt6w",
  "title": "10-coin basket · Bold · $700 · 35C6",
  "title_zh": "十币组合 · 进取 · $700 · 35C6",
  "universe": "mix10",
  "capital_usdt": 700,
  "style": "grid",
  "profile": "bold",
  "generation": 5,
  "engine": "v7",
  "audience": "operator",
  "exchange": "bybit",
  "description": "…",
  "strategies": [{ "name": "tpl-35c6wt6w", "side": "long" }]
}
```

- `name` — the template's id, which is also its S3 key (see below).
- `title` / `title_zh` — what a reader is shown the template as, per language,
  composed from the naming properties.
- `universe`, `capital_usdt`, `style`, `profile`, `generation`, `engine` — the
  naming properties (see below).
- `audience` — `"operator"` marks the template **retired**: no longer
  published, kept for the operator's account. It is absent from every listing
  a member or a visitor sees (the Telegram chooser, MCP `list_templates`,
  `GET /templates`, the site's Configs list) and a member's apply is refused
  (`operator_only`), while the operator is offered it — the site lists it under
  its Retired tab, a self-built (`pbtb`) one under its engine in the engine filter — and its site page stays reachable by link. Absent means
  **published**: everyone. `min_vip_level` (absent = 0) is the other gate, on
  level rather than role: applying above it is refused, listing is not.
  The operator switches it on the console's Configs page
  (`PUT /api/v1/templates/{id}/audience`); `annotate_templates.py` keeps the
  mark the object carries.
- `exchange` — the exchange the template is for: the one exchange whose bots
  may apply it, and whose candles its site backtest runs on. The Telegram
  chooser offers a bot its own exchange's templates, the server refuses any
  other at the preview and at every launch, and the site's catalogue splits by
  it once it holds more than one. The transfer refuses a config that names no
  exchange this service trades on. A Hyperliquid template's `capital_usdt` is
  in USDC, and its title may repeat a Bybit one: titles are told apart within
  an exchange only. A tuning is one template per exchange, so a tuning offered
  on both is two templates (see *Hyperliquid copies* below).
- `strategies` (array of `{name, side}`) — every side this strategy drives. A
  single-direction strategy lists one entry, a dual-sided one both.
  `annotate_templates.py` stamps the list from the config — a side with an
  exposure limit and positions to hold — on the template and on each bot's
  stored copy, so `--sides` on the transfer holds only until the next run.
- `description` — what a user reads about the template: the Telegram confirm
  and **State** views, and the console's template page beside the backtest
  chart. `scripts/describe_templates.py --apply` composes it from the site
  backtest, the config's exposure, and the character and stress-window runs it
  holds per template, then copies it onto the bots built from the template;
  run it after `backtest_templates.py` or after adding a template. The
  character and the stress windows describe the template at its
  `capital_usdt`, the least capital the tuning passes the lab's gates at,
  stress windows included, so a tuning is one template, at that capital.
  Above it the full-window backtest reads alike; below it a cold-start
  window can fail while the full window still looks the same (96e827a3e2:
  FEB26 dd 0.319 at $700, 0.615 at $500, both 29–30x over the full window),
  which is what the cold-start gate below runs at every upload. A PUBLIC
  entry names the `capital` its windows were run at, and
  `describe_templates.py` refuses a template whose `capital_usdt` is another —
  one of the refusals its docstring lists, which is where they all live.
  The transfer refuses a config whose `params_sha` (the strategy
  without its `backtest` block) a template in `site/templates/index.json`
  already carries (so only a template `backtest_templates.py` has indexed in
  this checkout); `--allow-same-params` moves a tuning to a lower capital,
  and the template it replaces is retired.
  `--description` on the transfer sets one until then; absent, a view shows `—`.
  It never reaches the published site data.

Anything under `pbtb` can reach a user.

### `lab` — the operator's record

```json
"lab": {
  "original_name": "bybit-cap1000-iter7-winner-v810",
  "source": "cap1000_iter7_winner",
  "tier": "cap1000", "iter": 7,
  "run": "1b750084", "member": "8914adeb2d",
  "seeds": ["cap1000_iter6_winner", "…"],
  "genome": "6501db3f96", "branch": "let-profits-run",
  "notes": "…",
  "label": "…",
  "fork": {
    "parent": "tpl-…", "kind": "variant", "at": 1798816533,
    "parent_sha": "…", "parent_version": "…"
  }
}
```

Where the tuning came from: the lab config it was harvested as (`source`, with
its `tier` and `iter`), the optimizer `run` and population `member`, the
`seeds` that run warm-started from, the `genome` (the member its family
descends from; a template with no family is its own) and `branch` within it,
`migrated_from` on a v8 conversion of a v7 template, the lab's `status` verdict
and free-text `notes`. The name before the rename stays as `original_name`.
`stress` is the transfer's cold-start run (below), which the transfer reads
back to decide whether an overwrite runs the gate again.

`label` is the name the operator knows the template by, beside the `title`
everyone reads, which names no filter and no threshold. `fork`
(`src/domain/configlineage.rs`) is the template it was made from: `kind` is
`variant`, an experiment that changes one variable, or `next`, the next version
of the main line; `parent_sha` is the fingerprint of the parent's trading content
then and `parent_version` the S3 version of its object. `adopted` marks a parent
named after the fact, `merged_from` and `rebased_from` the experiment whose change
was taken over. Do not edit a template's trading content once a template is
forked from it or a bot runs it: make the change as a new template with a `fork`.
A parent edited anyway is flagged by its fingerprint.

The service makes and keeps these records: `POST /api/v1/templates/{id}/fork`,
`PUT …/labels`, `PUT …/parent` and `POST …/promote` ([web-api.md](web-api.md)), or the MCP
tools of the same names. A fork gets a new id, is for the operator alone until it
is published, copies the parent's `pbtb` and starts an empty `lab`: the parent's
tuning record and `stress` run are not the child's. A promoted experiment whose
parent is the main line's last version becomes the next version itself;
otherwise its change is made to that version in a new template.

`GET /templates` and the MCP `list_templates` hand `label`, `notes` and `fork` to the
operator's account alone; no other product surface reads `lab`, and `BotConfig::from_template` leaves it out of a bot's
copy, so the MCP `get_bot_config` tool never returns it. Write it with
`transfer_config_to_s3.py --lab <file.json>`, which replaces the block, the
`stress` run with it, so the gate runs again; `scripts/annotate_templates.py`
holds the catalogue's lineage and re-applies it. Both keep `label` and `fork`, and the transfer the
`notes` where the file has none.

Everything outside `pbtb` and `lab` — `live`, `bot`, `approved_coins`,
`coin_overrides`, `optimize`, `backtest`, `analysis`, `logging`,
`disable_plotting` — is byte-for-byte what passivbot produced.

Older templates carried the same fields as top-level `strategy_name` /
`strategies` / `name` / `description`. `BotConfig::meta` still reads those, for
the per-bot configs written before the block; no template in S3 has them.

### The id, and the names

    id     tpl-<8 random characters>        e.g. tpl-bzwt9jn2

The id addresses the template — it is the S3 key, the site URL, the Telegram
callback, and what a bot's stored config and its config-switch rows quote — and
says nothing about it, so nothing learnt about the template can make it wrong.
It is **fixed for the life of the template**.

What a reader is told lives in the naming properties, each read off the config
or the strategy lab:

| Property | Values | From |
|---|---|---|
| `universe` | `mix3`, `mix8`, `mix10`, `mix12`, `mix17`, `mix24`, `alt10`, `xrp` | the backtest's coins |
| `capital_usdt` | `100` … `10000` | the backtest's starting balance: the least capital the tuning is offered for. Not a promise that a larger balance behaves the same: the site's capital profile (site/README.md `capital_profile`) shows each balance's gain, drawdown and traded coins |
| `style` | `grid`, `martingale`, `ema_anchor` | v8 `live.strategy_kind`; every v7 config is the grid. One family, martingale-style averaging: the grid is v7's trailing grid, which v8 keeps as a deprecated compatibility strategy beside the trailing martingale, so it is not what the catalogue splits on (that is the position class, read off `n_positions`; site/README.md `positions`) |
| `profile` | `guard` (≤12%), `steady` (≤20%), `balanced` (≤28%), `bold` (≤40%), `extreme` | the tier the worst drawdown across the strategy lab's robustness runs falls in, by the lab's bands (`strategy_lab/scripts/round22_accept.py` `BANDS`): the full-window backtest, the jittered parameters and the leave-one-coin-out runs at `capital_usdt`, and the capital scan at every balance from it up (`lab.notes` quotes them), so the site's full-window drawdown can sit in a lower tier than the profile; a template that predates the lab keeps the tier measured when it was published (under the earlier <10% / <25% / <35% / <60% bands); a Hyperliquid copy keeps its Bybit template's tier, since its own hourly run overstates the drawdown (its page shows both); one tuning on both engine lines keeps the more cautious |
| `generation` | the lab iteration | `lab.iter`, counted per capital tier; absent on a template that predates the lab |
| `engine` | `v7`, `v8`, `v9`, `pbtb1` | a top-level `engine` object's major (the self-built engine), else `config_version`'s major, else the config's shape |

`title` / `title_zh` are composed from universe, profile and capital:
`10-coin basket · Balanced · $1k`. Two templates listed together whose titles
would read the same both take the first four characters of their id as a
suffix (`· BZWT`), so a reader can tell them apart and find the id. Neither a
title nor a property carries a claim about what the template returns.

`scripts/template_naming.py` holds the vocabulary and the ids the store used
before (`bybit-mix10-1000u-balanced-v8`, and the optimizer-run names before
those), and resolves an old name a stored config or history row still quotes.
`scripts/annotate_templates.py --apply` re-derives the properties and the
sides in `strategies`, and recomposes every title but a fork's, which the service
sets; a title set through the service on any other template whose properties
compose one lasts until then. Run it after adding, retiring or archiving a
template.

Run it:

```bash
# preview
python scripts/transfer_config_to_s3.py --config E:/projects/passivbot/configs/xrp-cus.json
# upload a dual-sided strategy under a new id, then recompose the titles
python scripts/transfer_config_to_s3.py --config <raw.json> \
    --universe xrp --capital 100 --risk-profile steady \
    --upload --profile dev
python scripts/annotate_templates.py --apply --profile dev
# once backtest_templates.py has run it and it has a PUBLIC entry, compose its description
python scripts/describe_templates.py --apply --profile dev
# single-direction
python scripts/transfer_config_to_s3.py --config <raw.json> --sides long --upload --profile dev
```

### The cold-start gate

`--upload` first runs `scripts/stress_gate.py` on the config: each stress
window on its own, from `starting_balance = capital_usdt`, which must complete
(no liquidation) inside its drawdown cap. The windows and caps are the
strategy lab's eligibility gates (passivbot
`strategy_lab/scripts/harvest_round16.py`; a lab round that changes them edits
`WINDOWS`). It needs the passivbot checkout of the config's engine (`--pb-v9`
/ `--pb-v8` / `--pb-v7`, the defaults are `backtest_templates.py`'s) and takes a few
minutes; from a git worktree the defaults resolve beside the worktree, so
pass them. The run is kept as `lab.stress` (`capital`, `params_sha`, `engine`,
`ohlcv_source_dir`, `passed`, each window's `return` as a fraction, drawdown
and failure); an overwrite is not run again when it holds a passed run of the
same parameters at the same capital, engine and candle directory over today's
windows. A gate that cannot run (no checkout, a candle gap, a timeout) uploads
nothing. A failing config is refused, and the message says a higher `--capital`
may pass. `--allow-failed-stress` uploads it retired (`audience: operator`)
with the failed run on record, and publishing it is the owner's switch.
`python scripts/stress_gate.py --config <raw.json> --capital <n>` runs the
gate alone.

### Hyperliquid copies

Hyperliquid serves only its latest 5000 candles per interval: about 208 days
at 1 hour, nothing older at 1 minute. A tuning the strategy lab built to run on
both exchanges — every coin listed on both, Hyperliquid's $10 order floor in
every backtest, and a passed transfer check (passivbot
`strategy_lab/scripts/hl_check.py`) — reaches Hyperliquid bots as a copy of
its Bybit template:

```bash
python scripts/hyperliquid_copy.py --from tpl-wjcxjbar --out hl.json --lab-out hl-lab.json
python scripts/transfer_config_to_s3.py --config hl.json --lab hl-lab.json --exchange hyperliquid \
    --universe mix24 --capital 10000 --risk-profile guard --generation 22 --sides long \
    --pb-v8 E:/projects/passivbot --upload --profile dev
```

The copy is the Bybit template's strategy with one `backtest` block changed:
Hyperliquid's candles (`caches/ohlcv_hl`, the lab's 1-hour candles written as
1-minute rows), `candle_interval_minutes` 60, over the days every coin has
less a 30-day warm-up. Fees stay the Bybit template's, above both exchanges'
base tiers. `lab` is the Bybit template's plus `copied_from`, without `label` and `fork`. The transfer's
`params_sha` refusal counts templates of the copy's own exchange only.

The site shows the copy's own backtest, at 1 hour, and its page says so: a
drawdown read at 1 hour runs higher than at 1 minute (0.30 against 0.08 for
the same run of tpl-jmx3u265). Its description (`describe_templates.py`, whose
PUBLIC entry names the Bybit template and the transfer check) adds the Bybit
template's multi-year 1-minute backtest and the check. The cold-start windows
predate Hyperliquid's candles, so `stress_gate.py` runs a Hyperliquid config's
windows on Bybit's 1-minute candles, which are the Bybit template's run: its
`lab.stress` stands for the copy and the gate is not run again. Rerun
`hyperliquid_copy.py` and the backtest only after the lab has fetched newer
candles.

> A combined bot mixes strategies per side (e.g. one strategy's `long`, another's
> `short`). Each predefined file still describes only its own strategy; the
> combination lives in the per-bot config's `strategies` array.

### Retiring one

A template the owner stops publishing but still runs on their own bots is
retired: signed in as the operator, open its page on the console's Configs list
and press Retire (Publish undoes it). That writes `pbtb.audience: "operator"`
into the object. Nothing moves: the operator keeps applying it, everyone else
stops seeing it. The public catalogue follows within about half a minute,
through the audience overlay the switch republishes (docs/data-model.md, S3
(return curves)); the committed snapshot keeps its own mark until the next
template script run, and the rewrite does not make its backtest stale
(`trading_sha`).

### Archiving one

A template another one beats on gain with worst drawdown no worse (a gap under
0.01 is a tie), at the same capital tier or a lower one, is not worth offering
to anyone: capital is the member's barrier, and whoever holds the larger amount
can run the cheaper template. The comparison runs inside one position class,
never across: a template that holds one position at a time (`n_positions` 1, or a single
approved coin) and one that holds several (2 or more) are different products, and a smoother
multi-position template is not beaten by a single-position one that returns
more at the same capital. It also runs inside one coin universe: the basket is
what a member picks a template by (`mix12` holds only coins the owner's rule
admits, a subset of `mix17`), so a template is not beaten by a better one on
another basket. `scripts/archive_templates.py
<id> … --apply` moves the object to the `retired/` key prefix — out of every
listing, the operator's included, content and history intact — deletes its
backtest artifact and rebuilds the site index; `--restore` puts it back. It
refuses to archive a template a bot's stored config names on either side,
resolving the old names those configs still carry through the rename catalogue
first, or one that another template in the catalogue was forked from. Only drawdowns measured over the **same backtest window** may be
compared: a run that stops at 2025-04-30 never met the 2025-10-10 crash.
Then re-run `annotate_templates.py --apply`: a title suffix the archived
template forced on a sibling is dropped.

## Stage 2 — per-bot adjustments (telebot, not the transfer script)

These are applied to the per-bot config by the bot, never at transfer time:

| Property | Set by | Meaning |
|----------|--------|---------|
| `live.user` | `BotConfig::from_template` / `set_live_user` (apply template) | identity the running task reports under = `bot_id` |
| `live.forced_mode_<side>` | `SetStrategySideUseCase` (Telegram **Sides**) | `""`/`"normal"` = side on; `"graceful_stop"` = side off (close out, no new entries) |
| `bot.<side>.total_wallet_exposure_limit` (v7) / `bot.<side>.risk.total_wallet_exposure_limit` (v8) | `apply_risk_level` (no adapter calls it; the template's value stands) | risk per side; the path follows the config's schema (see below) |
| `live.leverage` | `apply_risk_level` | derived: `max(long, short) + 1.0` |

A v9 config (`config_version` v9.x) refuses unknown keys, so the same operations
write v9 paths instead:

| Property (v9) | Meaning |
|---------------|---------|
| `live.account.user` | identity = `bot_id` |
| `live.modes.<side>` | `null`/`"normal"` = on, `"graceful_stop"` = off; a side reads on only when `bot.<side>.enabled` is also true, and turning on a side whose `bot.<side>.enabled` is not true is refused |
| `bot.<side>.risk.total_wallet_exposure_limit_ratio` | risk per side; read falls back to `bot.global.risk.…` when the side sets none |
| `live.account.leverage` | derived as above, rounded up to the integer v9 requires |

Code: `src/domain/botconfig.rs`, `src/usecase/apply_template.rs`,
`src/usecase/set_strategy_side.rs`.

## passivbot v8 schema

passivbot v8 configs carry `"config_version": "v8.1.0"` and nest the per-side
wallet exposure under a `risk` object: `bot.<side>.risk.total_wallet_exposure_limit`
(v7 keeps it flat at `bot.<side>.total_wallet_exposure_limit`). Both shapes
coexist in S3 while bots are migrated (`passivbot tool migrate-config-v7`
produces the v8 shape).

- The transfer script is a pass-through: it adds the marker properties above
  and never touches `bot.*`, so a v8 config uploads as v8 and a v7 one as v7.
- telebot handles both shapes per config: `BotConfig::risk_level` /
  `set_risk_level` use the `risk.*` path when `bot.<side>.risk` is an object and
  the flat path otherwise. On a v8 config a write also removes any stale flat
  key, because the v8 engine still honours a flat key left beside `risk.*`.
  A v7 config never gains a `risk` object.

## Runtime image

The predefined/per-bot config schema is consumed by the passivbot live image
(`passivbot-live:v8.1.0-arm64`, built from `deploy/passivbot-image/Dockerfile.ecs`
in this repo, overlaid onto the upstream checkout by
`scripts/build_passivbot_image.py`). passivbot 8.1.0 expects the v8 schema.
