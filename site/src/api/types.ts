// Response shapes of `/api/v1` (docs/web-api.md). No route carries a
// strategy's parameters or exchange keys, but for `rules` of the operator's own
// bots, sent to the operator's account alone.

import type { BotReturnSeries } from "../chart/returnCurve";

export type Phase = "starting" | "running" | "stopping" | "stopped";
export type Runtime = "py" | "rs";

export type BotSummary = {
  bot_id: string;
  name: string;
  exchange: string;
  enabled: boolean;
  runtime: Runtime;
  /** A paper bot: simulated fills on public market data, no exchange account behind it. */
  paper: boolean;
  /** The exchange page of the leader a paper bot replicates; read through `exchangeLink` before it is an href. */
  leader_url?: string | null;
  phase: Phase | null;
  created_at: number;
  updated_at: number;
};

export type ExposureCap = {
  side: "long" | "short";
  /** A multiple of the account. */
  limit: number | null;
  /** In USDT, where the account's size is not known. Null along with `limit` where no cap can be worked out. */
  usdt?: number | null;
  /** The config states no cap: the figure is every slot open with every add filled. */
  implied?: boolean;
};

/** The blocks of a self-built engine's `entry.spike` strategy that decide when it opens, how much and when it closes, as its config holds them. */
export type SpikeRules = {
  side: "long" | "short";
  spike: Record<string, unknown>;
  market_gates: unknown[] | null;
  universe: Record<string, unknown> | null;
  ladder: Record<string, unknown> | null;
  /** Settings of single coins, by symbol. */
  symbols: Record<string, unknown> | null;
  exit: Record<string, unknown> | null;
  risk: Record<string, unknown> | null;
};

export type ConfigDescription = {
  template_name: string;
  title: string | null;
  title_zh: string | null;
  style: string | null;
  generation: number | null;
  template_version: string | null;
  description: string | null;
  tuned_on: string | null;
  config_version: number | string | null;
  /** The engine line the config launches on: `v8`, `v9`, or `pbtb1` for the self-built engine; null on an unreadable stamp. */
  engine?: string | null;
  strategies: { name: string; side: string }[];
  sides: { long: boolean; short: boolean };
  risk: { long: number; short: number } | null;
  /** The most each traded side may hold. */
  exposure_caps?: ExposureCap[] | null;
  /** Sent to the operator's account alone; null on a strategy that is not a spike one. */
  rules?: SpikeRules | null;
  /** Equal to the template's `internal.fingerprint` while neither was changed. The operator's account alone. */
  fingerprint?: string;
  leverage: number | null;
  coins: { long: string[]; short: string[] } | null;
  updated_at: number;
};

/** Where a paper bot's strategy goes: an existing bot by its id, or a new one with its key. */
export type GoLiveBody = ({ bot_id: string } | { name: string; api_key: string; secret_key: string }) & {
  leverage?: number;
};

export type BotDetail = BotSummary & {
  task_id: string | null;
  observed_at: number | null;
  restarts: number | null;
  config: ConfigDescription | null;
};

export type BotOverview = BotSummary & {
  /** Null on a bot with no config, or whose config could not be read. */
  config: ConfigDescription | null;
  /** Null until the collector has written a series, or when it could not be read. */
  returns: BotReturnSeries | null;
};

/** What stays at the top of every page until it is confirmed (`GET /alerts`). Times are Unix seconds; a day is its first second, UTC. */
export type Alert =
  | {
      kind: "btc_above_average";
      id: string;
      /** Enough closes in a row to decide what the bots that short should do. */
      review: boolean;
      since: number;
      days: number;
      /** The last close is below the average again. */
      ended: boolean;
      close: number;
      average: number;
    }
  /** Ends by itself once the check runs, so it carries no id to confirm. */
  | { kind: "check_missing"; id: null; last_day: number | null }
  | { kind: "bot_down"; id: string; bot_id: string; name: string; paper: boolean; since: number };

export type Me = {
  user_id: string;
  vip_level: number;
  /** `operator` may apply and is listed the operator-only templates; every other account is a member. */
  role: "member" | "operator";
  scopes: string[];
  /** The bound Telegram user id, or null. */
  telegram: string | null;
  identities: { provider: string; subject: string }[];
};

/** A template as the chooser lists it: `min_vip_level` is the lowest level that may apply it,
 *  `audience` says whether everyone or the operator's account alone is offered it. */
export type TemplateListing = {
  name: string;
  title: string | null;
  title_zh?: string | null;
  /** The engine major line, `v8`; null on an unreadable stamp. */
  engine?: string | null;
  exchange: string;
  min_vip_level: number;
  audience: "everyone" | "operator";
  /** The operator's own record of it; no other account is sent one. */
  internal?: TemplateRecord;
};

/** Where a template comes from: an experiment (`variant`) on its parent, or the main line's `next` version. */
export type Fork = {
  parent: string;
  kind: "variant" | "next";
  at: number;
  /** The parent was named after the fact. */
  adopted?: boolean;
  /** The experiment whose change a main-line version took in. */
  merged_from?: string | null;
};

export type TemplateRecord = {
  label: string | null;
  notes: string | null;
  fork: Fork | null;
  fingerprint: string;
  /** The parent's trading content is not what it was at the fork. */
  parent_moved: boolean;
  /** The parent is not in the catalogue. */
  parent_missing: boolean;
  /** Against the parent as it is now; null without one. `from` is absent on a new path, `to` on a removed one. */
  changes: { path: string; from?: unknown; to?: unknown }[] | null;
  rules: SpikeRules | null;
};

/** One of the operator's own bots as the showcase switchboard lists it: the link the public
 *  page carries (null without one) and whether the bot is on that page. */
export type ShowcaseCandidate = {
  bot_id: string;
  name: string;
  exchange: string;
  public_url: string | null;
  public: boolean;
};

export type TemplateDescription = {
  name: string;
  version: string | null;
  description: string | null;
  min_vip_level: number;
} & Partial<Omit<ConfigDescription, "risk" | "exposure_caps" | "rules" | "leverage" | "updated_at">>;

export type StartStatus = "started" | "already_running" | "already_starting";
export type StopStatus = "stopped" | "not_running" | "already_stopping";
/** `restarting`: the task stops and the reconcile Lambda relaunches it; `started`: nothing was running. */
export type RestartStatus = "restarting" | "started";

/**
 * One fill of a paper bot (`GET /bots/{id}/paper-fills`) or of a real account (`/live-fills`), or with `reason` `funding` one funding
 * settlement: `qty` the position it was paid on, `price` the price that valued it, `pnl` received (negative: paid).
 */
export type PaperFill = {
  ts_ms: number;
  symbol: string;
  /** Empty on a funding settlement. */
  side: "buy" | "sell" | string;
  position_side: "long" | "short" | string;
  qty: number;
  price: number;
  fee: number;
  /** Realized PnL of a closing fill before the fee; null where the runtime records none. */
  pnl: number | null;
  /** The rate of a funding settlement; null on a fill, absent from an API that predates it. */
  funding_rate?: number | null;
  /** passivbot's order type (`entry_grid_normal_long`) or the engine's reason (`take_profit`), `funding` or `liquidation`. */
  reason: string;
  maker: boolean | null;
  /** The runtime whose simulated account made it, `rs`, `py` or `pbtb1`, or `bybit` for a real account's. */
  source: string;
};

/** One open position of an account. */
export type PaperPosition = {
  symbol: string;
  position_side: "long" | "short" | string;
  qty: number;
  entry_price: number;
};

/** A contract's market figures now. A figure is null where the exchange has none. */
export type Ticker = {
  last: number;
  /** The price positions are valued at. */
  mark: number;
  index: number | null;
  /** A fraction: 0.05 is 5 % up. */
  change_24h: number | null;
  high_24h: number | null;
  low_24h: number | null;
  /** In the coin. */
  volume_24h: number | null;
  /** In USDT. */
  turnover_24h: number | null;
  /** The coin's own spot turnover on Bybit, in USDT; null too where it has no spot market there or that was not read. */
  spot_turnover_24h: number | null;
  /** In the coin. */
  open_interest: number | null;
  /** In USDT. */
  open_interest_value: number | null;
  bid: number | null;
  ask: number | null;
  /** Null on a contract that settles no funding. */
  funding: Funding | null;
};

/** Funding as the exchange estimates it now. */
export type Funding = {
  /** A fraction of the position's value: longs pay it to shorts while positive, shorts to longs while negative. */
  rate: number;
  next_ms: number;
  /** Hours between two settlements; null where the exchange does not say. */
  interval_hours: number | null;
};

/** An order of an account that waits for its price. */
export type AccountOrder = {
  symbol: string;
  side: "buy" | "sell" | string;
  position_side: "long" | "short" | string;
  /** Zero where the exchange closes the whole position whatever its size. */
  qty: number;
  /** The limit price, or of a conditional order the price that triggers it. */
  price: number;
  conditional: boolean;
  /** As in `PaperFill.reason`. */
  reason: string;
};

/** A bot's account: a paper one as its runtime last saved it (`GET /bots/{id}/paper-account`), a real one as the collector last read it (`GET /accounts` alone). It holds no market price. */
export type PaperAccount = {
  saved_ms: number;
  /** Starting balance plus realized PnL less fees and, on `rs` and `pbtb1`, net funding paid; of a real account, its worth in USDT without open PnL, other coins included. */
  balance: number;
  positions: PaperPosition[];
  /** Null where the last read missed them, absent from an API that predates them. */
  orders?: AccountOrder[] | null;
  source: string;
};

/**
 * The newest rows oldest first; the totals cover every recorded one. `total` counts rows, `trades` fills only;
 * `funding` is the net received (negative: paid), in no other total. An API that predates them sends neither.
 */
export type PaperFills = {
  bot_id: string;
  total: number;
  trades?: number;
  truncated: boolean;
  fees: number;
  funding?: number;
  realized_pnl: number | null;
  fills: PaperFill[];
};

/** A real account's trades as the collector last read them from the exchange, its rows shaped as a paper bot's. */
export type LiveFills = PaperFills & {
  /** Up to when the exchange was read; null before the first read. */
  through_ms: number | null;
  /**
   * The totals from one moment on: the last recorded switch to another config (`switched`), the day the account was re-funded where
   * that is later or up to 30 days before (`refunded`), or with neither recorded when the bot was added. Null before the first read, absent from an API that predates it.
   */
  current?: {
    since_ms: number;
    switched: boolean;
    refunded?: boolean;
    total: number;
    trades: number;
    fees: number;
    funding: number;
    realized_pnl: number | null;
  } | null;
};

/** One row of `GET /accounts`: what a bot holds and has made. */
export type BotAccount = {
  bot_id: string;
  /** Null before the first read, on an exchange that is not read, or when the read failed. */
  account: PaperAccount | null;
  /** Realized PnL after fees and funding: a real bot's since `since_ms`, as `LiveFills.current` counts it, a paper bot's over its whole account (`since_ms` null). */
  realized: {
    net: number;
    since_ms: number | null;
    switched: boolean;
    refunded?: boolean;
    /** What a real account held at `since_ms` and every deposit since; null until the collector has recorded it. */
    put_in?: number | null;
    /** What the account's return series counts as realized before `since_ms`; null like `put_in`. */
    before?: number | null;
  } | null;
};
