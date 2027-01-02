# PBTB Console

The browser console for the bot manager: a Vite + React + TypeScript single-page
app served from GitHub Pages at `https://iengai.github.io/pbtb-rust/`. It drives
the REST surface in [`docs/web-api.md`](../docs/web-api.md), which is also where
the per-bot return curves come from: each account sees its own.

No UI kit, and one chart library: a coin's candles are drawn by `lightweight-charts`
(`chart/CandleChart.tsx`), loaded when the first one is opened; its licence asks for
the logo in the corner. Every other chart is dependency-free SVG in `src/chart/`. The design assets beyond the code are the Hanken Grotesk typeface
(`@fontsource-variable/hanken-grotesk`) and a grain texture
(`src/assets/grain.webp`), both served from the bundle.

Every page opens with the same picture (`components/Sea.tsx`): 0% is the
surface of the water, a gain stands above it and a loss sinks below. A bot's
line or bead is solid when it trades real money, dashed or hollow when its
fills are simulated; coral is a loss or an alarm. The open positions and the trade lists alone take an
exchange's colours, green for a buy, a long or a gain and red for a sell, a short or a loss. A bot's page keeps the account's worth and what its trades add up to in view and
puts positions, trades, returns and configuration in tabs under it (`pages/AccountDesk.tsx`); on a real bot's, the balance and positions say when they were read. Its trade list opens on the present config's own trades, and the sums cover those alone.
Pressing a coin's name in the positions or the trades opens its candles above the tabs, where they stay from tab to tab (`pages/CoinChart.tsx`),
with the bot's own trades, average entry and waiting orders on them, each candle's volume and turnover, and above them the contract's 24-hour figures, open interest, mark, index and best prices, its turnover on Bybit and on all exchanges, futures and spot, and the funding rate, its next settlement and what the position will pay; in the trades it also keeps that coin's rows alone, until pressed again.
A real bot opens on what it made in the chosen range, open PnL included, over its equity at the range's start and what was paid in since, and so do its
rows in the list and the column of bots (`lastDays` in `chart/paidInCurve.ts`). A range reaches back no further than the switch to its present config, or a re-funding later than that or up to 30 days before; one that does shows the return since then on all that was put in (`onPaidIn` in `data/positions.ts`). The account's figures on the left count from that same day at any range: the net paid in, what was put in less what was taken out, and the equity above or below it. The curve is the same figure at each day's close, as Bybit draws an account's P&L, so it ends at the figure in large; what came before is not drawn, nor a close whose open PnL is not on record. The showcase draws the same curve from percentages the collector works out by the same rule, as of its last read; `tests/fixtures/paid_in_curve.json` holds the two to it. A paper bot's curve and a Hyperliquid account's are the collector's time-weighted index.
The bot list keeps three ages of figures apart and says how old each is: the return, from the daily curve (a real account's, from its money and the live price); a real bot's
positions, read every five minutes; and what open positions are worth at the live price (`pages/OpenPnl.tsx`). On the config page's chart
the backtest's equity is solid and its balance dashed. A light and a dark theme follow the system's
setting, as tokens at the top of `src/styles.css`; motion stops under
`prefers-reduced-motion`.

Above every page of a signed-in reader stand the alerts nobody has confirmed (`components/AlertBar.tsx`), read again every
minute. A failed read is retried without a word; after ten minutes of failures a small line says so.

Right under a bot's curve stand the configs it ran, each by name below its own days; the line under them names each in full, the one under the pointer brighter. What each day made, with the best
and the worst day, is in the returns tab (`pages/DailyPnl.tsx`). `/returns` redirects to the bot list.

A bot's page has every bot beside it to switch to (`BotRail` in
`pages/BotFleet.tsx`): a column on the left, or below 1180px a strip above the
page that scrolls sideways. The open tab and the chosen period go along from
bot to bot, and the opening picture is drawn at once from what the list holds.

The pages work down to phone width, with the phone breakpoint at 760px in
`src/styles.css`: the header's links fold onto a row of their own that scrolls
sideways, and the grids drop to one or two columns. The config page's chart is
drawn at its container's measured width, one viewBox unit to a CSS pixel
(`chart/frame.ts`, `chart/useWidth.ts`), so its text does not shrink on a small
screen; the other curves are stretched sideways as SVG, with their text and
marks as HTML over them. Charts read by touch as well as by mouse.

A tab left open loads itself again when its reader comes back to it and a newer build is published
(`data/freshBuild.ts`), unless a dialog is open, a form is part filled or a change is still being sent.

## Layout

```
site/
  index.html            Vite entry
  src/
    main.tsx            router (basename = BASE_URL) + auth provider
    App.tsx             routes
    auth/               PKCE + OAuth (public client), session in sessionStorage
    api/                /api/v1 client, response types, load/action hooks, dev mock
    chart/              return curve (windowing, re-basing), the water pictures' geometry (water.ts) and
                        curves (ReturnSea), a real bot's curve on the money put in (paidInCurve), replay and pointer reading, the showcase's runs, the config
                        page's combined chart (backtest + live runs over a chosen period, presets and a brush),
                        a coin's candles (CandleChart) and what is marked on them (coinMarks)
    components/         nav, the sea and its beads, badges, banners, modal, icons, the sign-in scene
    data/               static JSON access (templates/, the showcase), a bot's status in one word, Bybit's
                        public mark-price stream and what positions are worth at it, a coin's
                        candles and funding from Bybit or through the server, a spike bot's checklist (rules) and which
                        template it is held against (family), the check for a newer build
    i18n/               English + Simplified Chinese catalogs (see Languages below)
    pages/              Login, Signup, Callback, BotFleet (the bots Bots and BotDetail share, and the rail), Bots, BotDetail,
                        AddBot, CoinChart, Configs, ConfigDetail (+ ConfigChart, and TemplateFamily: the self-built engine's templates as branches off their parent, for the operator, and a template's own record),
                        Account, Showcase (+ ShowcaseManage), ShowcaseBot
  templates/            strategy-template backtests (committed; see below)
  dist/                 build output (gitignored)
```

## Languages

English and Simplified Chinese, hand-rolled (no i18n library), in `src/i18n/`:

```
i18n/
  locale.tsx      Lang = "en" | "zh"; detectLang/loadLang/saveLang; LocaleProvider (context
                  {lang, setLang, t}); useT() -> Messages; useLang() -> {lang, setLang}; LangSwitch
  messages.ts     Messages = typeof en; messages: Record<Lang, Messages>
  en/index.ts     en = { common, auth, bots, configs, account, returns, showcase }
  en/<area>.tsx   one file per page area, plain object literal
  zh/index.ts     zh: Messages = { common, auth, bots, configs, account, returns, showcase }
  zh/<area>.tsx   import { <area> as en } from "../en/<area>"; export const <area>: typeof en = {...}
```

Each `zh/<area>.tsx` is typed `typeof en`, so a key the zh side is missing or invents is a `tsc`
error (`npm run lint` runs `tsc --noEmit`) — parity between the two catalogs is enforced by the
compiler, not by convention. A catalog leaf is a `string`, or a typed function of its interpolated
values returning a `string` or `ReactNode` (never build a message by concatenating leaves — Chinese
word order differs from English); rich text with inline markup (`<b>`, `<span>`) is a function
returning `ReactNode`, which is why catalog files are `.tsx`. Components read `t.<area>.<key>` via
`useT()`.

The pure modules — `chart/returnCurve.ts`, `chart/showcase.ts`, `chart/combo.ts`, `chart/water.ts`, `chart/coinMarks.ts`, `data/klines.ts`,
`pages/metrics.ts`, `pages/fillKind.ts`, `data/positions.ts`, `data/rules.ts` — stay language-free: they return structured data (an enum-like reason, numbers, timestamps) rather than
sentences, and the React side (`ReturnSea.tsx`, `ComboChart.tsx`, the pages) resolves it through
`t`.

The language is stored in `localStorage["pbtb.lang"]`; absent that, it defaults from
`navigator.languages` (the first entry starting with `zh` picks `"zh"`, else `"en"`).

## Scripts

| Command | What |
| --- | --- |
| `npm run dev` | dev server on `http://localhost:5173` (base `/`) |
| `npm run build` | `tsc --noEmit` + `vite build` → `dist/` (base `/pbtb-rust/`) |
| `npm run preview` | serve `dist/` on `http://localhost:4173/pbtb-rust/` |
| `npm run lint` | `tsc --noEmit` + `eslint .` |
| `npm test` | vitest, the unit tests beside the pure modules (`src/**/*.test.ts`) |

`.github/scripts/gate.sh` runs `lint`, `test` and `build` whenever
`site/package.json` exists.

## Configuration

Build-time env, read via `import.meta.env` (copy `.env.example` to `.env`):

| Variable | Meaning |
| --- | --- |
| `VITE_API_URL` | The Lambda Function URL, **with its trailing slash**. Also sent as the OAuth `resource`; the token's `aud` must equal it byte for byte. |
| `VITE_OAUTH_ISSUER` | The AuthKit issuer; the app uses `/oauth2/authorize` and `/oauth2/token` on it. |
| `VITE_OAUTH_CLIENT_ID` | The public Connect application. Registered redirect URIs: `http://localhost:5173/callback`, `https://iengai.github.io/pbtb-rust/callback`. |
| `VITE_EGRESS_IP` | Optional. The NAT egress IP shown on the Account page and in the add-bot hint. |
| `VITE_SHOWCASE_URL` | Optional. The showcase CDN, **with its trailing slash**; it answers CORS for the Pages origin alone. Unset, the showcase pages read `data/` beside the app (see Static data below). |
| `VITE_MOCK_API` | Dev only. `1` replaces the API with an in-memory fake and a fake session (`src/api/mock.ts`), for working on pages without an issuer. Not in production bundles. |

All three required values are public identifiers, not secrets; the pages
workflow sets them inline.

## Auth

OAuth 2.1 authorization code + PKCE (S256, WebCrypto) as a public client —
hand-rolled in `src/auth/oauth.ts`; the AuthKit JS SDK is not used because it
talks to a different endpoint and mints a token for a different audience.
`state` and the code verifier live in `sessionStorage` for the round trip —
they belong to one tab and one redirect. A 403 without an `error=` code (a
verified subject nobody has linked from the Telegram bot) shows the "not
linked" login variant; a 403 with `insufficient_scope` asks for a fresh
sign-in with both scopes.

### The session

An access token is good for five minutes (`accessTokenExpiry` on the AuthKit
application), so the login asks for `offline_access` too and the API client
renews the token from the refresh token whenever it is within a minute of
expiring. Signing out, a revoked session, or a spent refresh token is what
ends a session — not the clock, and not closing the tab: it is kept in
`localStorage`. WorkOS rotates the refresh token on every use, so only one
exchange may run at a time; `navigator.locks` serializes the tabs, and the tab
that gets in second re-reads the session and finds it already renewed.

The stricter answer — an HttpOnly, SameSite cookie the JavaScript cannot read
— needs a backend on the site's own domain to hold the token and proxy the
API. The API is a Lambda Function URL on `amazonaws.com`, so its cookies are
third-party to `github.io` and Safari and Firefox drop them outright; the
alternative is not a cookie flag but the custom domain + CloudFront migration
described under **Deploy**, plus a Lambda that keeps the refresh token instead
of verifying a JWT. What is left to lose to XSS is bounded by what the token
is: five minutes, `aud` fixed to this API, `bots:read`/`bots:write`, and a
refresh token that rotates — and an XSS on this origin could call the API as
the user with or without a readable token. The bundle carries no third-party
script and sets no `innerHTML`: every chart and tooltip is JSX.

`/configs`, `/configs/:name`, `/p` and `/p/bots/:id` render without a token (static
data). A `/configs` row names the bots that hold its template now: the
showcase's, by each public file's latest switch, for everyone but the operator
(whose own bots they are), and with a token the account's own, from `GET
/overview`. Every other page requires a token; `/bots` opens with one `GET /overview` (bots, configs and
curves: concurrent requests to an idle API each wait out a cold start) and then polls `GET /bots` every
15 s, and `GET /accounts` every minute, once the list is there, for each bot's open positions and realized net PnL; `/bots/:id` shares that list for its rail, and polls its bot and a paper bot's
`GET /bots/{id}/paper-account` as often. A real bot's trades (`GET /bots/{id}/live-fills`) are asked for every minute, though the collector reads the exchange only every five. A real bot's page takes its balance and positions from the same `GET /accounts`, every minute. The prices of open positions come to the browser from
Bybit's public WebSocket stream, not from the API. A coin's candles are read by the browser from Bybit's public REST API every
2 s (`data/useCandles.ts`), or every 10 s through `GET /market/klines` once the browser fails to reach it or the reader picks the server; the contract's market figures come the same way, as often (`data/useTicker.ts`, `GET /market/ticker`). A coin's turnover beyond Bybit is asked by the browser alone, every two minutes and without a key: spot from CoinGecko, whose terms want it named beside the figure, and futures as the sum of the exchanges in `data/wholeMarket.ts`, the large ones that answer a browser. Return curves (the bot list and `/bots/:id`) come
from `GET /api/v1/bots/{id}/returns` — a `BotReturnSeries` (`points[{ts, index,
return_pct}]`, `config_switches[{ts, template_name}]`, `capital_resets[ts]`,
`paid_in[{ts, usdt}]`, `earlier_accounts[{points}]` of a paper bot that was started over)
the daily collector writes under the owner's tenant, so an account only ever
sees its own bots' curves. A 404 there means the collector has not written the
bot yet.

## Static data: the showcase

Read at run time from `VITE_SHOWCASE_URL`, the showcase CDN over the chart
bucket's `public/` prefix, never built into the site. Unset, as in a local
build, the pages read `data/` beside the app instead, which `npm run fixtures`
fills from the sample in `fixtures/data/`. Two shapes, built in
`src/domain/showcase.rs` (`PublicIndex` / `PublicBotSeries`):

- `index.json`: `{generated_at, bots[{id, name, exchange, public_url,
  current_return_pct, spark[30 × return_pct]}]}`.
- `bots/{id}.json`: `{id, name, exchange, public_url, generated_at,
  current_return_pct, points[{ts, index, return_pct}], config_switches[{ts,
  template_name, cap_usdt}], capital_resets[{ts, cap_usdt}]}`, and on a real
  Bybit bot, whose curve is on the money put in, `paid_since` (the day it
  counts from), `day_pct` in each point whose own day is known,
  `windows[{days, points[{ts, return_pct}]}]` (the look-backs that open later,
  each from its own start) and
  `runs[{template_name, cap_usdt, start, end, points[{ts, return_pct}]}]`.

`public_url` is `null` on a bot shown without a Bybit link. The pages link it
only when it is an https URL on bybit.com (`bybitLink` in `src/data/static.ts`)
and leave the link out otherwise.

`id` is opaque (twelve hex characters), not the bot id. Percentages only:
`cap_usdt`, the capital the bot ran a config at, is the one balance-derived
figure and is rounded to one significant digit; there is no realized
PnL and no balance. `capital_resets` dates a wipe-out-and-refund. The S3
layout is in docs/data-model.md.

Which bots are shown is the operator's choice on `/p/manage`, the showcase with its switchboard open (`GET
/api/v1/showcase`, `PUT /api/v1/bots/{id}/showcase`), reachable from the
showcase page when `GET /me` says the session is the operator's. A switch
writes or removes the bot's file and rebuilds `index.json` at once, the
collector brings a shown Bybit bot's up to date every five minutes, and the
CDN serves the change within about half a minute; a shown bot with no
collected curve yet (`published: false`) appears after the collector's next
run. How the prefix is kept is in docs/data-model.md.

## Static data: `templates/`

The directory sits at the project root, not under `public/`, beside the script
that generates it. A small plugin in `vite.config.ts` makes it behave like
`public/`: served verbatim by `vite dev` and `vite preview`, copied verbatim
into `dist/` after `vite build`. The build also copies `index.html` to
`dist/404.html` so GitHub Pages resolves deep links through the SPA router.

- `templates/index.json` — `[{name, title, title_zh, style, generation, profile,
  positions, engine, audience, exchange, coins, start, end, starting_balance, params_sha,
  metrics, traded, capital_drawdown}]`, where `name` is the opaque template id, `positions` is `single` or
  `multi` (whether the template holds one position at a time or several; the
  Configs list splits on it, read off the config by `backtest_templates.position_class`
  and held in no S3 object or `pbtb` block), `traded` is `[{coin, share}]`, the
  coins the backtest's fills went to in percent of the fill count (the picked
  template shows it instead of `coins` when present: a template that holds one position trades
  far fewer coins than its basket names), `profile` is the strategy lab's risk
  tier (`guard` … `extreme`, docs/config-transfer.md; null on an artifact
  not rerun since it was added), `capital_drawdown` is `{median,
  worst}` over the template's capital profile or null without one (the picked
  template names the worst under its own drawdown), `starting_balance` is the least
  capital the template is offered for (the Configs list sorts by it and the
  template's page names it), `params_sha` is the sha of the strategy without
  its `backtest` block (what `transfer_config_to_s3.py` refuses a second
  template of; no page reads it and it skips no backtest) and `audience` is `"operator"` on a retired template,
  offered to the operator's account only (the Configs page lists it under its
  Retired tab, or a self-built one under its engine in the engine filter, when `GET /me` says the session is the operator's and leaves it
  out otherwise; its page stays reachable by link). The `audience` here is the
  snapshot's: everyone but the operator reads it through the overlay
  `templates/audience.json` beside the showcase (`VITE_SHOWCASE_URL`,
  `{generated_at, published[id], templates[{name, title, title_zh, engine, exchange}]}`;
  `staticData.templatesOverlay`), where a
  template the overlay does not name is retired, and the snapshot's mark holds
  only while there is no overlay (none written, an error, or no answer in 3 s;
  locally, with no `VITE_SHOWCASE_URL`, always). For the operator both pages
  read the audience live from `GET /api/v1/templates` instead, and a template's
  page offers Retire / Publish (`PUT /api/v1/templates/{name}/audience`), which
  rewrites the overlay; the public pages follow within about half a minute.
  A template the snapshot holds no backtest of (not rerun since its upload, or
  on an engine line `backtest_templates.py` has no checkout for) is listed
  from the overlay's `templates` (the operator's, from `GET /api/v1/templates`)
  as a row without numbers, marked "no backtest yet", and its page shows the
  same head with the switch and the apply. The list filters by engine line
  (`v7`, `v8`, `v9`, the major of a backtest's `engine` or the overlay's, and
  `pbtb1` for the self-built engine) once
  it holds more than one. How the overlay is kept is in docs/data-model.md. `templates/<name>.json` — the same
  (without `capital_drawdown`) plus `capital_profile` (`{key, rows[{balance, gain,
  drawdown_worst, coins[{coin, share}]}]}`: the same parameters and window started
  from the template's own balance and each larger rung of
  `backtest_templates.CAPITAL_LADDER` (`LARGE_CAPITAL_LADDER` for a template
  offered from its top rung or above), written by `--capital-profile`; the
  template's page shows it as a table, because the capital in a title is the
  least the template is offered for and not a promise that more behaves the
  same; `key` is what the profile was run on, so a rerun keeps it), plus
  `strategies[{name, side}]`, `points[{ts, equity, balance}]` normalized to
  100 at the backtest start, and the `source_sha` / `trading_sha` /
  `generated_at` the pipeline uses to skip unchanged templates (`trading_sha`
  covers what passivbot reads alone, less the candle directory, which the
  artifact's `ohlcv_source_dir` records, so an audience switch does not re-run
  a backtest), and `candle_minutes`, the candle the run stepped by (60 on a
  Hyperliquid template, whose page says so; docs/config-transfer.md,
  *Hyperliquid copies*). A Hyperliquid copy also carries `copied_from`, the
  Bybit template it was made from, and `reference` (`{key, rows[{exchange,
  candle_minutes, gain, drawdown_worst}]}`: the same body, window and balance
  on Bybit's candles at 60 and at 1 minute; `key` works as `capital_profile`'s,
  and `rows` is empty when the runs failed); its page shows the rows beside its
  own run and the tier its hourly drawdown alone would read. `metrics` follow passivbot's
  `analysis.json` (`gain` is the final/starting ratio, `adg*` and
  `drawdown_worst` are fractions; `backtest_completion_ratio` is 1 for a run
  one candle short of its window, which passivbot reports at a candle wider
  than a minute). **Never put strategy parameters in these
  files** (the owner chose to publish two parameter-derived facts: the coins a
  capital profile's balances traded, which bound the first order's size from
  the rung an expensive coin first fills at, and `positions`: `single` says a template holds one position at a time, `multi`
  never says how many), and that includes the
  template's `description`: the authors' notes name leverage, position counts
  and exposure caps, so the description is
  deliberately absent here and reaches a signed-in tenant only through
  `GET /api/v1/templates/{name}`.

The self-built engine's templates are not in the snapshot: their backtests stay
off the public site, and a signed-in account reads those of the templates it is
offered from `GET /api/v1/backtests` and `/backtests/{name}`, in the same shape
without the capital profile. The Configs list merges them in and the template's
page falls back to them, so a visitor sees neither.
`scripts/backtest_engine_templates.py` writes them.

`templates/` is generated, committed output of `scripts/backtest_templates.py`
(its docstring has the flags). The script syncs the `predefined/` templates
from S3 and reruns each one through the passivbot engine its `config_version`
selects (v8 → the `passivbot` checkout at v8.1.0, v7 → the `pb-v712` worktree
at v7.12.0, v9 → the `pb-v900` worktree at v9.0.0, all siblings of this repo
with their own venv). A v9 run's copy leaves out the `pbtb` and `lab` blocks,
which v9's strict validation refuses, and v9 reports no gain, adg, calmar or
sterling: the gain is read off the run's equity curve and the rest stay null. A
template is reproducible from its own file — window, coins and exchange are
inside it — which is why the pipeline reruns rather than mining passivbot's
`backtests/` directory, whose runs are named by pid and timestamp with no link
back to a config. It is CPU-bound and runs on a developer machine; a template
whose artifact is current is skipped (the script's docstring owns what current
means), so a rerun after adding or editing templates only costs the changed ones.
`--end-date now` runs every template from its own start to the last complete
day (the template in S3 is not touched; the artifact's `end` says which),
which is how the catalogue is brought up to date; without the flag a template
keeps the end its artifact was run to, and only a template with no artifact
yet runs to its own `backtest.end_date`. The mainstream templates read candles
from `caches/ohlcv_combined` (their `backtest.ohlcv_source_dir`, on the
developer machine kept current by the strategy lab's `fetch_live_ohlcv.py`);
the XRP templates that set no directory read passivbot's own data.
`--ohlcv-source-dir` points every run at another directory, the XRP templates
included. When a run has a candle directory, from the template or the flag,
and that directory stops before the day before the window end, the template
fails instead of running: passivbot completes such a run without the missing
candles and reports the window as complete. A template with no candle
directory is not checked. The descriptions quote the artifact, so run
`describe_templates.py --apply` after. Commit the resulting JSON.

The `extreme`-profile templates come close to liquidation inside their window
(`backtest_completion_ratio < 1`); the pages badge them rather than headline the
pre-wipe gain.

The config page draws the backtest's equity (balance dashed) and the live runs
of that template on the showcase bots (`chart/showcase.ts`) on one chart,
`chart/combo.ts` + `chart/ComboChart.tsx`. Every curve
arrives as an index and is re-based to 0% at its first point inside the chosen
period, so a backtest and a run over the same days read as returns over those
days; a run on the money put in alone keeps counting from its own start. The period comes from the presets (anchored at the latest point any
curve reaches) or the brush strip under the chart. The y-axis is log by
default (rows at equal multiples of the period's first point, labelled in %,
0% always in view and padded below only where a curve goes under it) with a
Linear toggle. The bot with the newest run is drawn first, all its spans on
the config in its colour; the bot list under the chart ticks the others on,
and "untick all" clears them.

## Deploy

`.github/workflows/pages-publish.yml`: `npm ci && npm run build` in `site/`,
upload `site/dist`. On every push to `main` that touches `site/`, or `gh
workflow run pages-publish.yml --ref main`. No cloud credentials: the page is
code and the committed backtests, nothing per tenant; the showcase comes from
the CDN at run time, so neither a switch nor a collector run needs a publish.

GitHub Pages is enough: the app is static, the OAuth redirect URI is just a
path on the Pages origin, the API sits on the Lambda with CORS, and the only
values in the bundle are public identifiers. The repository being public does
not matter for the same reason. What would justify moving is a private site
(pointless while the API does the authentication), a custom domain (Pages
supports one), or server rendering (nothing needs it). If one of those ever
applies, an S3 + CloudFront origin in the same Terraform is the replacement;
the front end does not change.
