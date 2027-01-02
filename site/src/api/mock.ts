// A dev-only fake of `/api/v1` and of a signed-in session, so the pages can be
// worked on without an issuer or a Lambda. Loaded only when
// `VITE_MOCK_API=1` under `vite dev`; never part of a production bundle.

import { saveSession } from "../auth/oauth";
import { api, ApiError } from "./client";
import type { AccountOrder, Alert, BotDetail, BotSummary, ConfigDescription, Fork, GoLiveBody, Me, PaperFill, Phase, SpikeRules, TemplateListing, TemplateRecord, Ticker } from "./types";
import type { BotReturnSeries } from "../chart/returnCurve";
import type { TemplateBacktest } from "../data/static";

const now = () => Math.floor(Date.now() / 1000);

const config = (name: string, version: string, coins: string[], short = false): ConfigDescription => ({
  template_name: name,
  title: null,
  title_zh: null,
  style: "grid",
  generation: null,
  template_version: version,
  description: null,
  tuned_on: "bybit",
  config_version: version.startsWith("8") ? 8 : 7,
  strategies: [{ name: name.replace(/-v\d+$/, ""), side: short ? "long,short" : "long" }],
  sides: { long: true, short },
  risk: { long: 1.75, short: short ? 0.5 : 0 },
  exposure_caps: [{ side: "long", limit: 1.75 }, ...(short ? [{ side: "short" as const, limit: 0.5 }] : [])],
  leverage: 2.75,
  coins: { long: coins, short: short ? coins.slice(0, 2) : [] },
  updated_at: now() - 86400 * 3,
});

// A spike strategy's rules, with made-up numbers.
const spikeRules = (spike: Record<string, unknown>, step = 0.05): SpikeRules => ({
  side: "short",
  spike: {
    ...{ rise: 0.5, window_seconds: 120, check_seconds: 1, delay_seconds: 10, min_change_24h: -0.5 },
    ...{ min_below_ath: 0.5, copy_trading_only: true, crypto_only: true, max_runup: { days: 10, limit: 1 } },
    ...spike,
  },
  exit: { scale_out: { step, parts: 3, readd: 0.05 }, stop_loss: 0.5, max_hold_hours: 240 },
  ladder: { initial: { balance_fraction: 0.1 }, max_legs: 1 },
  symbols: null,
  risk: { max_positions: 10 },
  market_gates: null,
  universe: {},
});

// Bots on one spike strategy whose rules differ.
const spikeBot = (name: string, paper: boolean, template: string, spike: Record<string, unknown>, step = 0.05): BotDetail => ({
  bot_id: `b-${name}`,
  name,
  exchange: "bybit",
  enabled: true,
  runtime: "rs",
  paper,
  phase: "running",
  created_at: now() - 86400 * 20,
  updated_at: now() - 86400 * 4,
  task_id: "arn:task/spike",
  observed_at: now() - 3600,
  restarts: 0,
  config: {
    ...config(template, "1", []),
    fingerprint: template,
    engine: "pbtb1",
    sides: { long: false, short: true },
    risk: null,
    exposure_caps: [{ side: "short", limit: 1, implied: true }],
    leverage: null,
    coins: null,
    rules: spikeRules(spike, step),
  },
});
const guard = { max_index_discount: 0.05, index: "snapshot" };

// A deterministic random walk per bot, so the charts have something to draw
// and the same bot draws the same curve on every reload.
function fakeSeries(b: BotDetail): BotReturnSeries {
  let seed = [...b.bot_id].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7);
  const rand = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 2 ** 32) * 2 - 1;
  const days = 120;
  const start = now() - 86400 * days;
  const points: NonNullable<BotReturnSeries["points"]> = [];
  let index = 100;
  let cum = 0;
  const stake = 1000;
  for (let i = 0; i <= days; i++) {
    const dr = rand() * 0.02 + 0.0015;
    index *= 1 + dr;
    const realized = i === 0 ? 0 : stake * dr;
    cum += realized;
    points.push({
      ts: start + 86400 * i,
      index,
      return_pct: (index / 100 - 1) * 100,
      realized_usdt: realized,
      cum_realized_usdt: cum,
      // One close of a real bot has no open PnL on record.
      ...(b.paper || i === days - 1 || i === days - 5 ? {} : { open_usdt: -12 + 9 * Math.sin(i) }),
    });
  }
  // The second paper bot was started over two days ago, after three weeks.
  const startedOver = b.bot_id === "b-papertwo";
  const earlier = startedOver ? points.splice(0, days - 1).slice(0, 20) : [];
  if (startedOver) {
    const ends = points[0]!.ts;
    earlier.forEach((p, i) => (p.ts = ends - 86400 * (earlier.length - 1 - i)));
    const base = points[0]!.index;
    for (const p of points) {
      p.index = (p.index / base) * 100.2;
      p.return_pct = p.index - 100;
    }
  }
  return {
    ...(startedOver ? { earlier_accounts: [{ points: earlier }] } : {}),
    id: b.bot_id,
    name: b.name,
    exchange: b.exchange,
    generated_at: now(),
    current_return_pct: points[points.length - 1]!.return_pct,
    total_realized_usdt: cum,
    points,
    config_switches: b.config
      ? [
          ...(b.bot_id === "b-spike-control" ? ["tpl-spikev10", "tpl-spikeflr"].map((template_name, i) => ({ ts: now() - 86400 * (50 - i * 22), template_name })) : []),
          { ts: b.config.updated_at, template_name: b.config.template_name },
        ]
      : [],
    ...(b.paper ? {} : { paid_in: [{ ts: start, usdt: stake }] }),
    capital_resets: b.bot_id === "b-dollardigger" ? [points[Math.floor(points.length * 0.9)]!.ts] : [],
  };
}

/** What a real bot's series says of the money behind a net realized. */
function realBehind(b: BotDetail, net: number) {
  const before = b.paper ? null : (fakeSeries(b).total_realized_usdt ?? 0) - net;
  return { put_in: before == null ? null : 1000 + before, before };
}

const day = (ago: number) => (Math.floor(now() / 86400) - ago) * 86400;

let alerts: Alert[] = [
  {
    kind: "btc_above_average",
    id: "btc_above_average:review:1",
    review: true,
    since: day(14),
    days: 14,
    ended: false,
    close: 71240.5,
    average: 68433.9,
  },
  { kind: "bot_down", id: "bot_down:b-lowrisk:1", bot_id: "b-lowrisk", name: "Low-Risk Trader", paper: false, since: now() - 7200 },
  { kind: "check_missing", id: null, last_day: day(4) },
];

let bots: BotDetail[] = [
  {
    bot_id: "b-dollardigger",
    name: "DollarDigger",
    exchange: "bybit",
    enabled: true,
    runtime: "py",
    paper: false,
    phase: "running",
    created_at: now() - 86400 * 120,
    updated_at: now() - 86400 * 3,
    task_id: "arn:aws:ecs:ap-northeast-1:000000000000:task/x/abc",
    observed_at: now() - 86400 * 3,
    restarts: 4,
    config: config("bybit-cap300-iter1-winner-v712", "7.12.0", ["SOL", "XRP", "DOGE", "ADA", "LINK", "AVAX", "SUI", "TON"]),
  },
  {
    bot_id: "b-lowrisk",
    name: "Low-Risk Trader",
    exchange: "bybit",
    enabled: true,
    runtime: "py",
    paper: false,
    phase: "running",
    created_at: now() - 86400 * 200,
    updated_at: now() - 86400 * 10,
    task_id: "arn:task/def",
    observed_at: now() - 3600 * 5,
    restarts: 1,
    config: config("tpl-3en2ktxp", "8.1.0", ["SOL", "XRP", "DOGE", "ADA", "LINK"]),
  },
  {
    bot_id: "b-abot",
    name: "abot",
    exchange: "bybit",
    enabled: true,
    runtime: "rs",
    paper: false,
    phase: "starting",
    created_at: now() - 86400 * 30,
    updated_at: now() - 600,
    task_id: null,
    observed_at: now() - 60,
    restarts: 0,
    config: config("tpl-3x8we339", "8.1.0", ["XRP"], true),
  },
  {
    bot_id: "b-paper",
    name: "PaperTrader",
    exchange: "bybit",
    enabled: false,
    runtime: "py",
    paper: true,
    phase: "stopped",
    created_at: now() - 86400 * 400,
    updated_at: now() - 86400 * 40,
    task_id: null,
    observed_at: now() - 86400 * 40,
    restarts: 9,
    config: null,
  },
  {
    // Enabled with no task: the state the console raises an alarm for.
    bot_id: "b-drifter",
    name: "Drifter",
    exchange: "bybit",
    enabled: true,
    runtime: "rs",
    paper: false,
    phase: "stopped",
    created_at: now() - 86400 * 90,
    updated_at: now() - 86400 * 20,
    task_id: null,
    observed_at: now() - 3600 * 2,
    restarts: 2,
    config: { ...config("tpl-3x8we339", "8.1.0", ["XRP"]), exposure_caps: [{ side: "short", limit: null, usdt: 1850, implied: true }] },
  },
  {
    bot_id: "b-papertwo",
    name: "PaperTwo",
    exchange: "bybit",
    enabled: true,
    runtime: "rs",
    paper: true,
    leader_url: "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=mock3",
    phase: "running",
    created_at: now() - 86400 * 60,
    updated_at: now() - 86400 * 6,
    task_id: "arn:task/ghi",
    observed_at: now() - 3600,
    restarts: 0,
    config: {
      ...config("tpl-engine00", "8.1.0", []),
      engine: "pbtb1",
      risk: null,
      exposure_caps: [{ side: "long", limit: 6.2, implied: true }],
      leverage: null,
      coins: null,
    },
  },
  { ...spikeBot("EngineReal", false, "tpl-engreal", {}), config: { ...spikeBot("", false, "tpl-engreal", {}).config!, rules: null, sides: { long: true, short: false } } },
  spikeBot("spike-live", false, "tpl-spikev20", { squeeze_guard: guard }),
  spikeBot("spike-control", true, "tpl-spikev20", { squeeze_guard: guard }),
  // Switched off: its template does not name it.
  { ...spikeBot("spike-stopped", true, "tpl-spikev20", { squeeze_guard: guard }), enabled: false, phase: "stopped", task_id: null },
  spikeBot("spike-release", true, "tpl-spikerel", { squeeze_guard: { ...guard, release: { min_funding: -0.0005, max_wait_hours: 48 } } }),
  spikeBot("spike-floor", true, "tpl-spikeflr", { squeeze_guard: guard, min_turnover_14d: 1_000_000 }),
  spikeBot("spike-floor-oi", true, "tpl-spikefo0", { squeeze_guard: guard, min_turnover_14d: 1_000_000, max_oi_rise_240m: 1 }),
  spikeBot("spike-oi", true, "tpl-spikeoi0", { squeeze_guard: guard, max_oi_rise_240m: 1 }),
  spikeBot("spike-new-rule", true, "tpl-spikenew", { squeeze_guard: guard, a_new_rule: 0.5, min_change_24h: null }),
  spikeBot("spike-plain", true, "tpl-spikev10", {}, 0.1),
];

const me: Me = {
  user_id: "5351234539",
  vip_level: 9,
  role: "operator",
  scopes: ["bots:read", "bots:write"],
  telegram: "5351234539",
  identities: [
    { provider: "workos", subject: "user_01MOCKSUBJECT" },
    { provider: "telegram", subject: "5351234539" },
  ],
};

// Each bot's link and showcase choice, by bot id; a bot not named here has neither.
const showcase: Record<string, { public_url: string | null; public: boolean }> = {
  "b-dollardigger": { public_url: "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=mock1", public: true },
  "b-lowrisk": { public_url: "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=mock2", public: false },
};

const templates: TemplateListing[] = [
  { name: "tpl-bzwt9jn2", title: "10-coin basket · Balanced · $1k · BZWT", engine: "v8", exchange: "bybit", min_vip_level: 0, audience: "everyone" },
  { name: "tpl-8ctkayqd", title: "8-coin basket · Bold · $300 · 8CTK", engine: "v8", exchange: "bybit", min_vip_level: 0, audience: "operator" },
  { name: "tpl-san8qrvj", title: "3-coin basket · Steady · $100", engine: "v8", exchange: "bybit", min_vip_level: 3, audience: "everyone" },
  { name: "tpl-engine00", title: "Self-built engine · $300", title_zh: "自研引擎 · $300", engine: "pbtb1", exchange: "bybit", min_vip_level: 0, audience: "operator" },
  // A published template the committed snapshot holds no backtest of.
  { name: "tpl-v9nobt00", title: "v9 basket · no backtest yet", title_zh: "v9 组合 · 暂无回测", engine: "v9", exchange: "bybit", min_vip_level: 0, audience: "everyone" },
];

for (const tpl of templates) {
  const none = { label: null, notes: null, fork: null, changes: null, rules: null };
  tpl.internal = { ...none, fingerprint: tpl.name, parent_moved: false, parent_missing: false };
}

// The spike strategy's family: two versions of its main line, and experiments on each.
const release = { min_funding: -0.0005, max_wait_hours: 48 };
const spikeTemplate = (
  name: string,
  label: string | null,
  fork: Fork | null,
  rules: SpikeRules | null,
  changes: TemplateRecord["changes"],
  over: Partial<TemplateRecord> = {},
): TemplateListing => ({
  ...{ name, title: `Sudden-jump short · ${name.slice(-4)}`, title_zh: `急涨做空 · ${name.slice(-4)}`, engine: "pbtb1" },
  ...{ exchange: "bybit", min_vip_level: 0, audience: "operator" },
  internal: { label, notes: null, fork, fingerprint: name, parent_moved: false, parent_missing: false, changes, rules, ...over },
});
const on = (parent: string, kind: Fork["kind"], over: Partial<Fork> = {}): Fork => ({ parent, kind, at: now() - 86400 * 5, adopted: true, ...over });
const spikePath = (field: string) => `strategy.entry.spike.${field}`;
templates.push(
  spikeTemplate("tpl-spikev10", "急涨做空 第一版", null, spikeRules({}, 0.1), null),
  spikeTemplate("tpl-spikeold", "第一版＋成交额门槛", on("tpl-spikev10", "variant"), spikeRules({ min_turnover_14d: 1_000_000 }, 0.1), [
    { path: spikePath("min_turnover_14d"), to: 1_000_000 },
  ]),
  spikeTemplate("tpl-spikev20", "急涨做空 主线", on("tpl-spikev10", "next"), spikeRules({ squeeze_guard: guard }), [
    { path: spikePath("squeeze_guard"), to: guard },
    { path: "strategy.exit.scale_out.step", from: 0.1, to: 0.05 },
  ]),
  spikeTemplate("tpl-spikerel", "补开版", on("tpl-spikev20", "variant"), spikeRules({ squeeze_guard: { ...guard, release } }), [
    { path: spikePath("squeeze_guard.release"), to: release },
  ]),
  spikeTemplate("tpl-spikeflr", "成交额门槛版", on("tpl-spikev20", "variant"), spikeRules({ squeeze_guard: guard, min_turnover_14d: 1_000_000 }), [
    { path: spikePath("min_turnover_14d"), to: 1_000_000 },
  ]),
  spikeTemplate("tpl-spikefo0", "成交额门槛版＋持仓量", on("tpl-spikeflr", "variant"), spikeRules({ squeeze_guard: guard, min_turnover_14d: 1_000_000, max_oi_rise_240m: 1 }), [
    { path: spikePath("max_oi_rise_240m"), to: 1 },
  ]),
  spikeTemplate("tpl-spikeoi0", "持仓量版", on("tpl-spikev20", "variant"), spikeRules({ squeeze_guard: guard, max_oi_rise_240m: 1 }), [
    { path: spikePath("max_oi_rise_240m"), to: 1 },
  ]),
  spikeTemplate("tpl-spikenew", null, on("tpl-spikev20", "variant"), spikeRules({ squeeze_guard: guard, a_new_rule: 0.5, min_change_24h: null }), [
    { path: spikePath("a_new_rule"), to: 0.5 },
    { path: spikePath("min_change_24h"), from: -0.5 },
  ], { parent_moved: true }),
  // Two steps that end where the main line is.
  spikeTemplate("tpl-spikebar", "去掉防逼空", on("tpl-spikev20", "variant"), spikeRules({}), [{ path: spikePath("squeeze_guard"), from: guard }]),
  spikeTemplate("tpl-spikebak", "防逼空加回来", on("tpl-spikebar", "variant"), spikeRules({ squeeze_guard: guard }), [
    { path: spikePath("squeeze_guard"), to: guard },
  ]),
);

// A strategy without a checklist: its differences are told setting by setting.
templates.push(
  spikeTemplate("tpl-engreal", "自研引擎 · 实盘用", on("tpl-engine00", "variant"), null, [{ path: "paper", from: { warmup_hours: 48 } }]),
  spikeTemplate("tpl-engfixd", "自研引擎 · 首单固定金额", on("tpl-engine00", "variant"), null, [
    { path: "strategy.ladder.initial.equity_fraction", from: 0.5 },
    { path: "strategy.ladder.initial.quote", to: 50 },
    { path: "strategy.a_new_setting", from: 1, to: 2 },
  ]),
);

// A backtest only the API serves: a grid that averages down and once nearly loses it all.
const engineBacktest: TemplateBacktest = (() => {
  const points = Array.from({ length: 356 }, (_, i) => {
    const balance = 100 * Math.exp(i * 0.005);
    const dip = i > 210 && i < 240 ? 0.55 * Math.sin(((i - 210) / 30) * Math.PI) : 0.04 * (1 + Math.sin(i));
    return { ts: Date.UTC(2026, 0, 1 + i) / 1000, balance, equity: i ? balance * (1 - dip) : 100 };
  });
  return {
    name: "tpl-engine00",
    title: "Self-built engine · $300",
    title_zh: "自研引擎 · $300",
    style: null,
    generation: null,
    positions: "single",
    engine: "pbtb1",
    engine_version: "0.2.9",
    audience: "operator",
    exchange: "bybit",
    coins: ["VVV"],
    start: "2026-01-01",
    end: "2026-12-22",
    starting_balance: 300,
    candle_minutes: 1,
    strategies: [],
    metrics: { gain: points[355]!.equity / 100, adg: 0.005, drawdown_worst: 0.54, sharpe_ratio: 0.11 },
    traded: [{ coin: "VVV", share: 100 }],
    points,
    source_sha: "mock",
    trading_sha: "mock",
    generated_at: now(),
  } as unknown as TemplateBacktest;
})();

const summary = (b: BotDetail): BotSummary => ({
  bot_id: b.bot_id,
  name: b.name,
  exchange: b.exchange,
  enabled: b.enabled,
  runtime: b.runtime,
  paper: b.paper,
  phase: b.phase,
  created_at: b.created_at,
  updated_at: b.updated_at,
});

const find = (id: string) => {
  const b = bots.find((x) => x.bot_id === id);
  if (!b) throw new ApiError(404, { error: "not found" }, "not found");
  return b;
};
const delay = <T,>(v: T, ms = 250) => new Promise<T>((r) => setTimeout(() => r(v), ms));
const settle = (b: BotDetail, phase: Phase, ms: number) =>
  setTimeout(() => {
    b.phase = phase;
    b.observed_at = now();
  }, ms);

/** Made-up candles, the same on every read: the newest `limit` up to `end`, or up to now. */
function fakeKlines(symbol: string, interval: string, limit: number, end = Date.now()) {
  const base = { BTCUSDT: 87123.4, ETHUSDT: 2960.15, SOLUSDT: 124.38, "1000PEPEUSDT": 0.0040213 }[symbol];
  if (!base) return null;
  const step = (interval === "D" ? 1440 : Number(interval)) * 60_000;
  const price = (i: number) => Number((base * (1 + 0.03 * Math.sin(i / 19) + 0.012 * Math.sin(i / 5.3) + 0.004 * Math.sin(i * 2.1))).toPrecision(6));
  const newest = Math.floor(end / step);
  return Array.from({ length: limit }, (_, k) => {
    const i = newest - limit + 1 + k;
    const [open, close] = [price(i), price(i + 1)];
    const wick = base * 0.003 * Math.abs(Math.sin(i * 1.7));
    const at = (v: number) => Number(v.toPrecision(6));
    const volume = (2e6 + 1.8e6 * Math.sin(i * 0.9)) / base;
    return [i * step, open, at(Math.max(open, close) + wick), at(Math.min(open, close) - wick), close, volume, volume * close];
  });
}

/** What a long bot has waiting: two take-profits, an add, and a stop far below. */
function fakeOrders(symbol: string, entry: number, qty: number): AccountOrder[] {
  const order = (reason: string, side: string, times: number, conditional = false): AccountOrder => ({
    symbol,
    side,
    position_side: "long",
    qty: conditional ? qty : qty / 2,
    price: Number((entry * times).toPrecision(5)),
    conditional,
    reason,
  });
  return [
    order("take_profit", "sell", 1.04),
    order("take_profit", "sell", 1.07),
    order("add", "buy", 0.98),
    order("stop_loss", "sell", 0.6, true),
  ];
}

function fakeFills(id: string) {
  const coins: [string, number][] = [["BTC", 87123.4], ["ETH", 2960.15], ["SOL", 124.38], ["1000PEPE", 0.0040213]];
  const longCloses = ["close_grid_long", "close_trailing_long", "close_unstuck_long", "stop_loss"];
  const shortCloses = ["take_profit", "close_panic_short", "time_exit", "liquidation"];
  const fills: PaperFill[] = Array.from({ length: 60 }, (_, i) => {
    const [coin, base] = coins[Math.floor(i / 3) % coins.length]!;
    const long = Math.floor(i / 3) % 3 !== 2;
    const closing = i % 3 === 2;
    const closes = long ? longCloses : shortCloses;
    const reason = closing ? closes[Math.floor(i / 3) % closes.length]! : i % 3 === 0 ? "entry_initial_normal_" : "entry_grid_normal_";
    const price = Number((base * (1 + ((i * 37) % 50) / 1000)).toPrecision(6));
    const qty = Number(((60 + (i % 4) * 25) / base).toPrecision(3));
    const loses = /unstuck|panic|stop_loss|liquidation/.test(reason);
    return {
      ts_ms: (now() - 86400 * 5 + i * 7213) * 1000,
      symbol: `${coin}/USDT:USDT`,
      side: closing === long ? "sell" : "buy",
      position_side: long ? "long" : "short",
      qty,
      price,
      fee: price * qty * 0.0002,
      pnl: closing ? (loses ? -1.7 : 1.3) * (1 + (i % 5)) : 0,
      reason: closing ? reason : reason + (long ? "long" : "short"),
      maker: true,
      source: "rs",
    };
  });
  const funding: PaperFill[] = Array.from({ length: 14 }, (_, i) => {
    const [coin, base] = coins[i % coins.length]!;
    const rate = [0.0001, -0.00025, 0.00005][i % 3]!;
    const qty = Number((85 / base).toPrecision(3));
    return {
      ts_ms: (Math.floor(now() / 28800) - 14 + i) * 28800_000,
      symbol: `${coin}/USDT:USDT`,
      side: "",
      position_side: "long",
      qty,
      price: base,
      fee: 0,
      pnl: -rate * qty * base,
      funding_rate: rate,
      reason: "funding",
      maker: null,
      source: "rs",
    };
  });
  const rows = [...fills, ...funding].sort((a, b) => a.ts_ms - b.ts_ms);
  return {
    bot_id: id,
    total: rows.length,
    trades: fills.length,
    funding: funding.reduce((a, f) => a + (f.pnl ?? 0), 0),
    truncated: false,
    fees: fills.reduce((a, f) => a + f.fee, 0),
    realized_pnl: fills.reduce((a, f) => a + (f.pnl ?? 0), 0),
    fills: rows,
  };
}

export function installMock(): void {
  saveSession({
    access_token: "mock",
    expires_at: now() + 3600,
    claims: { sub: "user_01MOCKSUBJECT", email: "you@example.com", scope: "bots:read bots:write" },
  });

  Object.assign(api, {
    me: () => delay(me),
    signup: () => delay({ status: "existing", user_id: me.user_id, vip_level: me.vip_level }),
    overview: () =>
      delay({ bots: bots.map((b) => ({ ...summary(b), config: b.config, returns: b.phase === null ? null : fakeSeries(b) })) }),
    accounts: () =>
      delay({
        accounts: bots.map((b, i) => ({
          bot_id: b.bot_id,
          account:
            b.phase === null
              ? null
              : {
                  saved_ms: Date.now() - (i === 1 ? 5400_000 : 130_000),
                  balance: 1012.48,
                  positions:
                    i === 3
                      ? []
                      : [
                          { symbol: "SOLUSDT", position_side: "long", qty: 3.2 + i, entry_price: 121.07 },
                          { symbol: "BTCUSDT", position_side: i === 2 ? "long" : "short", qty: 0.004, entry_price: 87650.2 },
                        ],
                  orders: i === 3 ? null : fakeOrders("SOLUSDT", 121.07, 3.2 + i),
                  source: b.paper ? "rs" : "bybit",
                },
          realized:
            b.phase === null
              ? null
              : { net: 14.2 - i * 9, since_ms: b.paper ? null : (now() - 86400 * (i === 1 ? 40 : 6)) * 1000, switched: i !== 0, refunded: i === 0, ...realBehind(b, 14.2 - i * 9) },
        })),
      }),
    listBots: () => delay({ bots: bots.map(summary) }),
    getBot: (id: string) => delay({ ...find(id) }),
    addBot: (body: { name: string; exchange?: string; overwrite?: boolean }) => {
      const existing = bots.find((b) => b.name === body.name);
      if (existing && !body.overwrite) {
        return Promise.reject(
          new ApiError(409, { status: "already_exists", bot: summary(existing) }, "already exists"),
        );
      }
      if (existing) return delay({ status: "overwritten", bot: summary(existing) });
      const b: BotDetail = {
        bot_id: `b-${body.name.toLowerCase().replace(/\W+/g, "-")}`,
        name: body.name,
        exchange: body.exchange ?? "bybit",
        enabled: false,
        runtime: "py",
        paper: false,
        phase: null,
        created_at: now(),
        updated_at: now(),
        task_id: null,
        observed_at: null,
        restarts: null,
        config: null,
      };
      bots.push(b);
      return delay({ status: "added", bot: summary(b) });
    },
    goLive: (id: string, body: GoLiveBody) => {
      const paper = find(id);
      if ("bot_id" in body) {
        const live = find(body.bot_id);
        if (live.phase !== null && live.phase !== "stopped") {
          const message = `bot "${live.name}" is not stopped; stop it first`;
          return Promise.reject(new ApiError(409, { error: "target_not_stopped", message }, message));
        }
        live.enabled = false;
        live.runtime = paper.runtime;
        live.updated_at = now();
        live.config = paper.config && { ...paper.config, updated_at: now() };
        return delay({ status: "replaced", bot: summary(live) });
      }
      const taken = bots.find((b) => b.name === body.name);
      if (taken) return Promise.reject(new ApiError(409, { status: "already_exists", bot: summary(taken) }, ""));
      const b: BotDetail = {
        ...paper,
        bot_id: `b-${body.name.toLowerCase().replace(/\W+/g, "-")}`,
        name: body.name,
        enabled: false,
        paper: false,
        phase: null,
        created_at: now(),
        updated_at: now(),
        task_id: null,
        observed_at: null,
        restarts: null,
        config: paper.config && { ...paper.config, updated_at: now() },
      };
      bots.push(b);
      return delay({ status: "created", bot: summary(b) });
    },
    deleteBot: (id: string) => {
      find(id);
      bots = bots.filter((b) => b.bot_id !== id);
      return delay({ status: "deleted" });
    },
    startBot: (id: string) => {
      const b = find(id);
      if (b.phase === "running") return delay({ status: "already_running" });
      if (b.phase === "stopping") return Promise.reject(new ApiError(409, { status: "stopping", retry: true }, ""));
      b.enabled = true;
      b.phase = "starting";
      settle(b, "running", 20_000);
      return delay({ status: "started", task_id: "arn:task/new" });
    },
    stopBot: (id: string) => {
      const b = find(id);
      b.enabled = false;
      if (b.phase === "stopped" || b.phase === null) return delay({ status: "not_running" });
      b.phase = "stopping";
      settle(b, "stopped", 20_000);
      return delay({ status: "stopped", task_id: b.task_id });
    },
    restartBot: (id: string) => {
      const b = find(id);
      if (b.phase === "stopping") return Promise.reject(new ApiError(409, { status: "stopping", retry: true }, ""));
      b.enabled = true;
      if (b.phase === "stopped" || b.phase === null) {
        b.phase = "starting";
        settle(b, "running", 20_000);
        return delay({ status: "started", task_id: "arn:task/new" });
      }
      // The wind-down, then the Lambda's relaunch.
      b.phase = "stopping";
      settle(b, "starting", 10_000);
      settle(b, "running", 25_000);
      return delay({ status: "restarting", task_id: b.task_id });
    },
    setSide: (id: string, side: "long" | "short", enabled: boolean) => {
      const b = find(id);
      if (b.config) b.config.sides[side] = enabled;
      return delay({ status: "updated" });
    },
    setRuntime: (id: string, runtime: "py" | "rs") => {
      const b = find(id);
      b.runtime = runtime;
      return delay({ status: "updated" });
    },
    setLeader: (id: string, url: string | null) => {
      find(id).leader_url = url;
      return delay({ status: "updated" });
    },
    applyTemplate: (id: string, name: string) => {
      const b = find(id);
      b.config = config(name, name.endsWith("v810") ? "8.1.0" : "7.12.0", ["SOL", "XRP", "DOGE"]);
      return delay({ status: "applied" });
    },
    botReturns: (id: string) => {
      const b = find(id);
      if (b.phase === null) return Promise.reject(new ApiError(404, { error: "not found" }, "not found"));
      return delay(fakeSeries(b));
    },
    paperFills: (id: string) => {
      const b = find(id);
      if (!b.paper) return Promise.reject(new ApiError(409, { error: "not_paper" }, "not_paper"));
      return delay(fakeFills(id));
    },
    liveFills: (id: string) => {
      const b = find(id);
      if (b.paper) return Promise.reject(new ApiError(409, { error: "paper" }, "paper"));
      const made = fakeFills(id);
      const fills = made.fills.map((f) => ({ ...f, source: "bybit", maker: null }));
      const since_ms = (now() - 86400 * 2) * 1000;
      const mine = fills.filter((f) => f.ts_ms >= since_ms);
      const trades = mine.filter((f) => f.reason !== "funding");
      const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);
      const current = {
        since_ms,
        switched: true,
        total: mine.length,
        trades: trades.length,
        fees: sum(trades.map((f) => f.fee)),
        funding: sum(mine.filter((f) => f.reason === "funding").map((f) => f.pnl ?? 0)),
        realized_pnl: sum(trades.map((f) => f.pnl ?? 0)),
      };
      return delay({ ...made, fills, current, through_ms: Date.now() - 140_000 });
    },
    paperAccount: (id: string) => {
      const b = find(id);
      if (!b.paper) return Promise.reject(new ApiError(409, { error: "not_paper" }, "not_paper"));
      return delay({
        bot_id: id,
        account: {
          saved_ms: Date.now() - 20_000,
          balance: 1012.48,
          positions: [
            { symbol: "BTC/USDT:USDT", position_side: "long", qty: 0.004, entry_price: 87650.2 },
            { symbol: "SOL/USDT:USDT", position_side: "long", qty: 3.2, entry_price: 121.07 },
            { symbol: "1000PEPE/USDT:USDT", position_side: "short", qty: 41000, entry_price: 0.0040213 },
          ],
          orders: fakeOrders("SOL/USDT:USDT", 121.07, 3.2),
          source: "rs",
        },
      });
    },
    klines: (symbol: string, interval: string, limit: number, end?: number) => {
      const klines = fakeKlines(symbol, interval, limit, end);
      return klines ? delay({ klines }) : Promise.reject(new ApiError(404, { error: "not found" }, "not found"));
    },
    ticker: (symbol: string): Promise<Ticker> => {
      const day = fakeKlines(symbol, "15", 96);
      if (!day) return Promise.reject(new ApiError(404, { error: "not found" }, "not found"));
      const sum = (i: number) => day.reduce((a, k) => a + k[i]!, 0);
      const last = day.at(-1)![4]!;
      const every = 8 * 3_600_000;
      return delay({
        last,
        mark: last,
        index: last * 1.0004,
        change_24h: last / day[0]![1]! - 1,
        high_24h: Math.max(...day.map((k) => k[2]!)),
        low_24h: Math.min(...day.map((k) => k[3]!)),
        volume_24h: sum(5),
        turnover_24h: sum(6),
        spot_turnover_24h: sum(6) / 5,
        open_interest: sum(5) / 3,
        open_interest_value: sum(6) / 3,
        bid: last * 0.9999,
        ask: last * 1.0001,
        funding: { rate: -0.0031, next_ms: (Math.floor(Date.now() / every) + 1) * every, interval_hours: 8 },
      });
    },
    alerts: () => delay({ alerts: [...alerts] }),
    confirmAlert: (id: string) => {
      alerts = alerts.filter((a) => a.id !== id);
      return delay({ status: "confirmed" });
    },
    showcaseCandidates: () =>
      delay({
        bots: bots.map((b) => ({
          bot_id: b.bot_id,
          name: b.name,
          exchange: b.exchange,
          public_url: showcase[b.bot_id]?.public_url ?? null,
          public: showcase[b.bot_id]?.public ?? false,
        })),
      }),
    setShowcase: (id: string, shown: boolean) => {
      find(id);
      const current = showcase[id] ?? { public_url: null, public: false };
      const status = current.public === shown ? "unchanged" : "updated";
      showcase[id] = { ...current, public: shown };
      return delay({ status, public: shown, published: shown });
    },
    listBacktests: () => delay({ backtests: [engineBacktest] }),
    backtest: (name: string) => delay(name === engineBacktest.name ? engineBacktest : null),
    listTemplates: () => delay({ templates: templates.map((tpl) => ({ ...tpl })) }),
    getTemplate: (name: string) => delay({ name, version: "8.1.0", description: null, min_vip_level: 0 }),
    setTemplateAudience: (name: string, audience: TemplateListing["audience"]) => {
      const tpl = templates.find((x) => x.name === name);
      if (!tpl) return Promise.reject(new ApiError(404, { error: "not found" }, "not found"));
      const status = tpl.audience === audience ? "unchanged" : "updated";
      tpl.audience = audience;
      return delay({ status, audience });
    },
    setTemplateLabels: (name: string, { label, notes }: { label: string; notes: string }) => {
      const own = templates.find((x) => x.name === name)?.internal;
      if (!own) return Promise.reject(new ApiError(404, { error: "not found" }, "not found"));
      Object.assign(own, { label: label.trim() || null, notes: notes.trim() || null });
      return delay({ label: own.label, notes: own.notes });
    },
  });
}
