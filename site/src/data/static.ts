// The static JSON the pages read without a token, none of it tenant data:
// `templates/`, the backtests of the strategy templates (committed, published
// beside the app), and from `VITE_SHOWCASE_URL` (the showcase CDN over the
// chart bucket's `public/` prefix) the showcase, the operator's shown bots,
// and `templates/audience.json`, the templates published now. Unset, both are
// read from `data/` beside the app, where `npm run fixtures` copies the
// showcase sample and no overlay. A signed-in account's own return curves are
// not here: they come through the API.

import { exchangeLink } from "./exchange";

const BASE = import.meta.env.BASE_URL;
const SHOWCASE = (import.meta.env.VITE_SHOWCASE_URL || `${BASE}data/`).replace(/\/?$/, "/");

// One row of a backtest curve: equity and balance, each normalized to 100 at
// the backtest start.
export type EquityPoint = { ts: number; equity: number; balance: number };

export type TemplateSummary = {
  name: string;
  title?: string;
  title_zh?: string;
  style?: string | null;
  generation?: number | null;
  /** Whether it holds one position at a time or several: the list's first split. Null on a
   *  template that trades no side. */
  positions?: "single" | "multi" | null;
  engine: string;
  /** `operator`: offered to the operator's account only; the list leaves it out for anyone else,
   *  its page stays reachable by link. Absent or null: everyone. */
  audience?: "operator" | null;
  exchange: string;
  coins: string[];
  start: string;
  end: string;
  /** The balance the backtest started with: the least capital the template is offered for. */
  starting_balance?: number | null;
  /** The candle the backtest stepped by, in minutes: 60 on Hyperliquid's candles, which reach back
   *  about 208 days at 1 hour and not at all at 1 minute. Absent: 1. */
  candle_minutes?: number | null;
  description: string;
  metrics: Record<string, number>;
  /** The coins the backtest's fills went to, largest share first: for a template that holds one
   *  position, far fewer than `coins`. Absent until the template is next backtested. */
  traded?: CoinShare[] | null;
  /** The median and the worst drawdown over the template's capital profile; null without one. */
  capital_drawdown?: { median: number; worst: number } | null;
  /** The risk tier the strategy lab measured (`guard` … `extreme`); absent on an older artifact. */
  profile?: string | null;
};

/** One coin's share of a backtest's fills, in percent. */
export type CoinShare = { coin: string; share: number };

/** One balance of a capital profile: the same parameters and window, started from `balance`. */
export type CapitalRow = {
  balance: number;
  gain: number | null;
  drawdown_worst: number | null;
  coins: CoinShare[];
};

/** One reference run of a Hyperliquid copy: the same body, window and balance on another
 *  exchange's candles at `candle_minutes`. */
export type ReferenceRow = {
  exchange: string;
  candle_minutes: number;
  gain: number | null;
  drawdown_worst: number | null;
};

export type TemplateBacktest = TemplateSummary & {
  /** The Bybit template a Hyperliquid copy was made from, whose minute runs set its risk tier. */
  copied_from?: string | null;
  reference?: { rows: ReferenceRow[] } | null;
  /** What the template does from its own capital up. A template's capital is the least it is
   *  offered for, not a promise that a larger balance behaves the same. */
  capital_profile?: { rows: CapitalRow[] } | null;
  points: EquityPoint[];
  strategies: { name: string; side: string }[];
};

// One showcase bot in the showcase `index.json`: an opaque id (the collector's
// hash, stable across renames), its page on its exchange (null on a bot shown
// without one), and the last 30 daily returns as a sparkline.
export type ShowcaseEntry = {
  id: string;
  name: string;
  exchange: string;
  public_url: string | null;
  current_return_pct: number;
  spark: number[];
};

export type ShowcaseIndex = { generated_at: number; bots: ShowcaseEntry[] };

// The showcase `bots/{id}.json`: the curve per day, on the money put in from
// `paid_since` on or, without it, as a time-weighted index; the
// config switches and the capital resets, each with the capital the bot ran at
// rounded to a magnitude. Percentages only; no balance and no realized figure.
export type ShowcasePoint = {
  ts: number;
  index: number;
  return_pct: number;
  /** The day's own return, on a curve on the money put in; left out where it is not known. */
  day_pct?: number;
};
/** One config on one stake, its return counted from the run's own start; `end` is null while it lasts. */
export type ShowcaseRun = {
  template_name: string;
  cap_usdt: number;
  start: number;
  end: number | null;
  points: { ts: number; return_pct: number }[];
};
export type ShowcaseSwitch = { ts: number; template_name: string; cap_usdt: number };
export type ShowcaseReset = { ts: number; cap_usdt: number };
export type ShowcaseBot = {
  id: string;
  name: string;
  exchange: string;
  public_url: string | null;
  generated_at: number;
  current_return_pct: number;
  paid_since?: number;
  points: ShowcasePoint[];
  /** The look-backs that open after `paid_since`, each counted from its own first point. */
  windows?: { days: number; points: { ts: number; return_pct: number }[] }[];
  config_switches: ShowcaseSwitch[];
  capital_resets: ShowcaseReset[];
  /** Newest first; beside `paid_since` alone, and left out when there is none. */
  runs?: ShowcaseRun[];
};

function withExchangeLink<T extends { public_url: string | null; exchange: string }>(item: T): T {
  return { ...item, public_url: exchangeLink(item.public_url, item.exchange) };
}

async function getJSON<T>(url: string): Promise<T> {
  const r = await fetch(url, { cache: "no-cache" });
  if (!r.ok) throw new Error(`${url} -> HTTP ${r.status}`);
  return r.json() as Promise<T>;
}

// A file the publisher may legitimately not have written: no showcase yet, or
// a bot id that is not (or no longer) public. The host answers 404 for those,
// which to a page is "nothing here", not an error.
async function getJSONOrNull<T>(url: string): Promise<T | null> {
  const r = await fetch(url, { cache: "no-cache" });
  if (r.status === 404) return null;
  if (!r.ok) throw new Error(`${url} -> HTTP ${r.status}`);
  return r.json() as Promise<T>;
}

async function showcaseIndex(): Promise<ShowcaseIndex | null> {
  const index = await getJSONOrNull<ShowcaseIndex>(`${SHOWCASE}index.json`);
  return index && { ...index, bots: index.bots.map(withExchangeLink) };
}

async function showcaseBot(id: string): Promise<ShowcaseBot | null> {
  const bot = await getJSONOrNull<ShowcaseBot>(`${SHOWCASE}bots/${encodeURIComponent(id)}.json`);
  return bot && withExchangeLink(bot);
}

// The ids in the showcase CDN's `templates/audience.json`, the overlay the
// template switch and the template scripts rewrite: a set, or null when the
// value is not `{published: string[]}`.
export function parsePublished(value: unknown): Set<string> | null {
  if (typeof value !== "object" || value === null) return null;
  const published = (value as { published?: unknown }).published;
  if (!Array.isArray(published) || !published.every((id) => typeof id === "string")) return null;
  return new Set(published);
}

/** A published template as the overlay describes it: enough to list one the committed snapshot
 *  holds no backtest of. `engine` is the major line (`v9`). */
export type OverlayTemplate = {
  /** The operator's own name for it, added from the API; in no public file. */
  label?: string | null;
  name: string;
  title: string | null;
  title_zh: string | null;
  engine: string | null;
  exchange: string;
};

/** The overlay: which templates are published now, and each one described. */
export type Overlay = { published: Set<string>; templates: OverlayTemplate[] };

function optionalString(value: unknown): value is string | null | undefined {
  return value == null || typeof value === "string";
}

function isOverlayTemplate(value: unknown): value is OverlayTemplate {
  if (typeof value !== "object" || value === null) return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v.name === "string" &&
    typeof v.exchange === "string" &&
    optionalString(v.title) &&
    optionalString(v.title_zh) &&
    optionalString(v.engine)
  );
}

// The overlay, or null when its `published` is unreadable. A missing or
// non-array `templates`, or an entry of another shape, lists no template beyond
// the snapshot's.
export function parseOverlay(value: unknown): Overlay | null {
  const published = parsePublished(value);
  if (!published) return null;
  const raw = (value as { templates?: unknown }).templates;
  const templates = (Array.isArray(raw) ? raw.filter(isOverlayTemplate) : []).map((tpl) => ({
    name: tpl.name,
    title: tpl.title ?? null,
    title_zh: tpl.title_zh ?? null,
    engine: tpl.engine ?? null,
    exchange: tpl.exchange,
  }));
  return { published, templates };
}

// A template's engine major line, `v8`, from the version a backtest names
// (`v8.1.0`) or the line the API and the overlay name (`v8`, or `pbtb1` for
// the self-built engine); null when there is none to read.
export function engineLine(version: string | null | undefined): string | null {
  const [, name, major] = /^(pbtb|v)?(\d+)/i.exec(version?.trim() ?? "") ?? [];
  return major ? `${name?.toLowerCase() ?? "v"}${Number(major)}` : null;
}

// Engine lines in reading order: passivbot's by number, then our own.
export function compareEngineLines(a: string, b: string): number {
  const rank = (line: string) => (line.startsWith("v") ? 0 : 1000) + Number(line.replace(/\D/g, ""));
  return rank(a) - rank(b);
}

// Whether a template is retired: by the overlay when there is one, which names
// every published template, and by the committed snapshot's own mark when
// there is none.
export function isRetired(tpl: { name: string; audience?: "operator" | null }, published: Set<string> | null): boolean {
  return published ? !published.has(tpl.name) : tpl.audience === "operator";
}

// How long the catalogue waits on the showcase edge (the overlay, the showcase
// bots) before it draws without it: from the snapshot's audience marks, and
// with no showcase row.
export const SLOW_EDGE_MS = 3000;

async function templatesOverlay(): Promise<Overlay | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), SLOW_EDGE_MS);
  try {
    const r = await fetch(`${SHOWCASE}templates/audience.json`, { cache: "no-cache", signal: controller.signal });
    if (!r.ok) return null;
    return parseOverlay(await r.json());
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export const staticData = {
  templates: () => getJSON<TemplateSummary[]>(`${BASE}templates/index.json`),
  templatesOverlay,
  // Null for a template the snapshot holds no backtest of.
  template: (name: string) =>
    getJSONOrNull<TemplateBacktest>(`${BASE}templates/${encodeURIComponent(name)}.json`),
  showcase: showcaseIndex,
  showcaseBot,
  // Every showcase bot's full series, for the config page's live runs. A bot
  // listed in the index whose file is missing (a publish caught mid-run) is
  // left out rather than failing the page.
  showcaseBots: async (): Promise<ShowcaseBot[]> => {
    const index = await showcaseIndex();
    if (!index) return [];
    const bots = await Promise.all(index.bots.map((b) => showcaseBot(b.id)));
    return bots.filter((b): b is ShowcaseBot => b != null);
  },
};
