// The per-bot return series written by the daily_pnl_snapshot Lambda, and the
// windowing and re-basing that turn it into the curve a page draws.
// A series (a BotReturnSeries) reaches the page through `GET
// /api/v1/bots/{id}/returns` or `/overview`, for the bot's owner, or as the showcase's
// public `bots/{id}.json`. It carries a time-weighted return
// index (cumulative return %, deposit-neutral), or on the public one the return on the money put in
// (`paid_since`), and, for the owner, the
// realized PnL per day, the net money paid in and a real Bybit account's open PnL at each close, in the exchange's settlement
// coin (the `usdt` fields hold USDC on Hyperliquid). The money fields are optional
// because a series written before they existed has none and the public one
// never does.

import { quoteOf } from "../data/exchange";
import { type Made, lastDays } from "./paidInCurve";

export type DailyPoint = {
  ts: number;
  index: number;
  return_pct?: number;
  realized_usdt?: number;
  cum_realized_usdt?: number;
  /** The open PnL at the day's close; left out where it is not known. */
  open_usdt?: number;
  day?: DayMade;
  /** On a public curve on the money put in: the day's own return in percent, without the money behind it. */
  day_pct?: number;
};
/** What a day of a curve on the money put in made: `base` is the equity it opened with and what was paid in on it. Not `whole`,
 *  `usdt` is the realized money alone, as the open PnL at one of the two closes is not known. `paid` is what was paid in that day,
 *  `total` what was made by its close on `put`, all that was put in by then, and `equity` what the account was worth at it. */
export type DayMade = { usdt: number; base: number; whole: boolean; paid: number; total: number; put: number; equity: number };
export type SwitchMarker = { ts: number; template_name: string };
export type BotReturnSeries = {
  id?: string;
  name?: string;
  exchange?: string;
  generated_at?: number;
  current_return_pct?: number;
  total_realized_usdt?: number;
  points?: DailyPoint[];
  config_switches?: SwitchMarker[];
  capital_resets?: number[];
  /** The net money paid in from the end of that day on, an entry for each change. */
  paid_in?: { ts: number; usdt: number }[];
  /** The curves of the accounts a paper bot had before it was started over,
   *  oldest first, each on an index of its own. */
  earlier_accounts?: { points?: DailyPoint[] }[];
  /** Set on a curve drawn over the money put in: the day it counts from. */
  paid_since?: number;
  /** Beside `paid_since` on a public curve: the presets that open after it, each counted from its own first point; none where there was no money. */
  windows?: { days: number; points: { ts: number; return_pct: number }[] }[];
  /** Beside `paid_since`: the money realized on each day, also on one the curve has no point for. */
  realized_days?: { ts: number; usdt: number }[];
};
export type ViewPoint = { ts: number; return_pct: number; realized_usdt?: number; day?: DayMade; day_pct?: number };

// The stretch of a window one config was active for. The first period may
// have opened before the window did (`startsInside` false): the config was
// already running when the view begins, so it starts at the view's edge and no
// switch marks it.
export type Period = { start: number; end: number; template_name: string; startsInside: boolean; run: ConfigRun };

/** One config's whole stay on a bot, whatever window is shown; `until` is null for the config it has now. */
export type ConfigRun = { template_name: string; since: number; until: number | null };

// Every config the bot was given, oldest first. Choosing the config it already
// has starts no new run.
export function configRuns(switches: SwitchMarker[] | undefined): ConfigRun[] {
  const runs: ConfigRun[] = [];
  for (const s of (switches ?? []).slice().sort((a, b) => a.ts - b.ts)) {
    const last = runs[runs.length - 1];
    if (last?.template_name === s.template_name) continue;
    if (last) last.until = s.ts;
    runs.push({ template_name: s.template_name, since: s.ts, until: null });
  }
  return runs;
}

/** Whole 24-hour days a config has been on its bot, downtime included. `now` closes a run still going;
 *  null where that end is not known, or lies before the run began. */
export function runDays(run: Pick<ConfigRun, "since" | "until">, now: number | null): number | null {
  const end = run.until ?? now;
  return end == null || end < run.since ? null : Math.floor((end - run.since) / 86400);
}

/** When the bot was given the config it has now, or null where no record tells. The series is collected
 *  daily, so a config saved after it is dated by its own save. */
export function currentSince(
  series: BotReturnSeries | null | undefined,
  config: { template_name: string; updated_at: number },
): number | null {
  const run = configRuns(series?.config_switches).pop();
  if (run?.template_name === config.template_name) return run.since;
  return config.updated_at > (series?.generated_at ?? Infinity) ? config.updated_at : null;
}

export const fmtSignedPct = (v: number): string =>
  Number.isFinite(v) ? `${v > 0 ? "+" : ""}${v.toFixed(2)}%` : "—";
// Money is signed, rounded to cents and named in its coin; a missing figure
// is a dash, not a zero.
export const fmtMoney = (v: number | null | undefined, quote: string): string =>
  v != null && Number.isFinite(v)
    ? `${v > 0 ? "+" : v < 0 ? "−" : ""}${Math.abs(v).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })} ${quote}`
    : "—";
/** A UTC date and time, to the minute. */
export const fmtMinute = (sec: number): string => new Date(sec * 1000).toISOString().slice(0, 16).replace("T", " ");
export const fmtDate = (sec: number): string => new Date(sec * 1000).toISOString().slice(0, 10);

// An account can decay to an index of (effectively) zero — a real liquidation.
// Re-basing a window onto such a start has no meaningful denominator: 0/0, or a
// percentage measured against a stake that no longer exists. Report the state
// rather than a number that reads as performance.
const DEAD_EPS = 1e-9; // at or below this the account is wiped out

// Preset look-back windows, stock-chart style. `days: null` means all history.
export const RANGES: { k: string; days: number | null }[] = [
  { k: "30D", days: 30 },
  { k: "90D", days: 90 },
  { k: "180D", days: 180 },
];
export const DEFAULT_RANGE = 1; // 90D

// What the window is measuring: the era since the account was re-funded, all
// history, or one of the presets (named by its key, "90D"). The words belong to
// the reader's language, so the module names the case and the UI says it.
export type RangeLabel =
  | { kind: "sinceRefunding" }
  | { kind: "total" }
  | { kind: "range"; k: string };

export type WindowStats = {
  label: RangeLabel;
  ret: number;
  peak: number;
  maxDrawdown: number;
  days: number;
  /** Realized PnL earned inside the window, in USDT; null when the series
   *  predates the money fields. Summed over the days after the window's
   *  first point, the same days `ret` measures. */
  pnl: number | null;
  /** Realized PnL over the bot's whole recorded history, in USDT. */
  totalPnl: number | null;
};

// The provenance line under the chart, as fields: which exchange, how many
// daily points are drawn, the re-funding this era starts at (if any), and when
// the collector last published — all timestamps in seconds.
export type WindowCaption = {
  exchange: string;
  days: number;
  resetAt: number | null;
  updatedAt: number;
  /** Whether the returns are over the money put in, not time-weighted. */
  onPaidIn: boolean;
};

export type ChartWindow =
  | {
      kind: "ok";
      view: ViewPoint[];
      /** The earlier accounts' curves inside the window, oldest first, each
       *  re-based to its own first point there; no figure counts them. */
      earlier: ViewPoint[][];
      switches: SwitchMarker[];
      periods: Period[];
      reset: number | null;
      /** The time the picture spans: the whole preset, also where the bot has no data. */
      axis: { from: number; to: number };
      /** When the running account's data begins, if that is well inside the axis. */
      since: number | null;
      /** Whether the returns are over the money put in, not time-weighted. */
      onPaidIn: boolean;
      /** On such a window that reaches back to it: the day the present stake began, which the returns count from. */
      paidSince: number | null;
      /** On such a window that opens later, the money its return comes from; null where only percentages are known. */
      made: Made | null;
      /** The money realized on each day inside the window, where the series tells it apart from its points. */
      realizedDays: { ts: number; usdt: number }[] | null;
      stats: WindowStats;
      caption: WindowCaption | null;
      // The coin the money figures are in.
      quote: string;
    }
  | { kind: "empty"; reason: "noData" }
  | { kind: "empty"; reason: "resetAfterWindow"; resetAt: number }
  | { kind: "empty"; reason: "wipedOut"; label: RangeLabel };

// Worst peak-to-trough fall of a re-based curve, in percent (≤ 0).
export function maxDrawdownOf(view: ViewPoint[]): number {
  let runMax = -Infinity;
  let worst = 0;
  for (const p of view) {
    const idx = 1 + p.return_pct / 100;
    if (idx > runMax) runMax = idx;
    const dd = (idx / runMax - 1) * 100;
    if (dd < worst) worst = dd;
  }
  return worst;
}

// A series' daily points, oldest first, led by the account's opening: a point is
// its day's close, so the balance the first day started from stands a day
// before it. With it a history of one day has a curve, and the first day's
// return and money count. Points that begin later than the day they count from, `since`, are led from there. An index without its return has no opening to derive.
export function withOpening(points: DailyPoint[] | undefined, since = Infinity): DailyPoint[] {
  const days = (points ?? []).slice().sort((a, b) => a.ts - b.ts);
  const first = days[0];
  if (first?.return_pct == null) return days;
  return [{ ts: Math.min(first.ts, since) - 86400, index: first.index - first.return_pct, return_pct: 0 }, ...days];
}

// Each earlier account's curve from `from` on, ending where the next account
// opens. The day of a reset has a close in both accounts: the closed one's last
// figure stands at the opening of the next, in place of the day before's close.
function earlierViews(accounts: { points?: DailyPoint[] }[], from: number, opening: number): ViewPoint[][] {
  const views: ViewPoint[][] = [];
  let end = opening;
  for (const { points } of [...accounts].reverse()) {
    const inside = withOpening(points).filter((p) => p.ts >= from);
    const before = inside.filter((p) => p.ts < end);
    const base = before[0];
    if (!base || !(base.index > DEAD_EPS)) continue;
    const pct = (p: DailyPoint) => (p.index / base.index - 1) * 100;
    const view: ViewPoint[] = before.map((p) => ({ ts: p.ts, return_pct: pct(p), realized_usdt: p.realized_usdt }));
    if (inside.length > before.length) view.push({ ts: end, return_pct: pct(inside[inside.length - 1]!) });
    if (view.length < 2) continue;
    views.unshift(view);
    end = base.ts;
  }
  return views;
}

// The selected look-back window of a series, re-based to its first point (0%
// at the window start), so every preset reads as "return over this period" —
// the way a stock chart shows 1M / 3M / 1Y. A return on the money put in is
// worked out anew from the money there at the window's start, as its
// percentages alone do not tell it. The window ends at the series' last
// point, or at `end` for curves drawn against one another, where a series with
// fewer than two points inside the window has nothing to show.
export function selectWindow(s: BotReturnSeries, rangeI: number, end?: number): ChartWindow {
  const all = withOpening(s.points, s.paid_since);

  if (all.length < 2) {
    return { kind: "empty", reason: "noData" };
  }

  const range = RANGES[rangeI] ?? RANGES[DEFAULT_RANGE]!;
  const lastPoint = all[all.length - 1]!;
  const lastTs = lastPoint.ts;
  const endTs = end ?? lastTs;
  let win = all;
  if (range.days != null) {
    const cutoff = endTs - range.days * 86400;
    win = all.filter((p) => p.ts >= cutoff);
    if (win.length < 2 && end != null) return { kind: "empty", reason: "noData" };
    if (win.length < 2) win = all.slice(-2); // window shorter than history: show what we have
  }

  // A capital reset separates two unrelated stakes: the account was wiped out
  // and re-funded, and the index restarts at 100 there. Re-basing across one
  // would report the deposit as a return, so the window shows the era it ends
  // in — never a curve stitched from before and after.
  const winStart = win[0]!.ts;
  const reset = (s.capital_resets || []).filter((t) => t >= winStart && t <= lastTs).pop();
  const refunded = reset == null ? undefined : all.find((p) => p.ts >= reset);
  if (reset != null) {
    win = win.filter((p) => p.ts >= reset);
    // What the new capital made on the day it arrived is measured from where the index restarted.
    if (refunded?.return_pct) win = [{ ts: refunded.ts - 86400, index: refunded.index - refunded.return_pct, return_pct: 0 }, ...win];
  }

  if (win.length < 2) {
    return { kind: "empty", reason: "resetAfterWindow", resetAt: reset! };
  }

  const onPaidIn = s.paid_since != null;
  let made: Made | null = null;
  let dead = false;
  const published = onPaidIn ? s.windows?.find((w) => w.days === range.days) : undefined;
  if (published) {
    dead = published.points.length === 0;
    const known = new Map(win.map((p) => [p.ts, p]));
    if (!dead) win = published.points.map((p) => ({ ...known.get(p.ts), ts: p.ts, index: 100 + p.return_pct }));
  } else if (onPaidIn && win[0]!.day) {
    const own = lastDays(win);
    dead = own == null;
    made = own?.made ?? null;
    win = win.map((p, i) => ({ ...p, index: 100 + (own?.pct[i] ?? 0) }));
  }
  const paidSince = onPaidIn && !published && !win[0]!.day ? s.paid_since! : null;

  // Re-base the cumulative index to the window start.
  const base = onPaidIn ? 100 : win[0]!.index;
  const label: RangeLabel =
    reset != null
      ? { kind: "sinceRefunding" }
      : range.days == null
        ? { kind: "total" }
        : { kind: "range", k: range.k };

  // Nothing left to measure against: the account was already at zero when this
  // window opened. Any percentage here would be invented.
  if (dead || !(base > DEAD_EPS)) {
    return { kind: "empty", reason: "wipedOut", label };
  }

  const view: ViewPoint[] = win.map((p) => ({
    ts: p.ts,
    return_pct: (p.index / base - 1) * 100,
    realized_usdt: p.realized_usdt,
    day: p.day,
    day_pct: p.day_pct,
  }));

  const last = view[view.length - 1]!;
  // The opening is a base, not a day of data.
  const opened = refunded?.return_pct ? true : win[0] === all[0] && all.length > (s.points ?? []).length;
  const days = opened ? view.length - 1 : view.length;
  const earned = view.slice(1);
  const realizedDays = s.realized_days?.filter((d) => d.ts > win[0]!.ts && d.ts <= last.ts) ?? null;
  const pnl = realizedDays ? realizedDays.reduce((sum, d) => sum + d.usdt, 0) : earned.every((p) => p.realized_usdt != null)
    ? earned.reduce((sum, p) => sum + p.realized_usdt!, 0)
    : null;
  const totalPnl = s.total_realized_usdt ?? null;
  const peak = view.reduce((m, p) => Math.max(m, p.return_pct), -Infinity);
  const maxDrawdown = maxDrawdownOf(view);

  // Without a collection timestamp there is nothing honest to say about how
  // fresh the curve is, so the caption is left out entirely.
  const caption: WindowCaption | null = s.generated_at
    ? {
        exchange: s.exchange || "bybit",
        days,
        resetAt: reset ?? null,
        updatedAt: s.generated_at,
        onPaidIn,
      }
    : null;

  const first = view[0]!.ts;
  const axis = { from: range.days == null ? first : Math.min(first, endTs - range.days * 86400), to: endTs };
  // The first day of data.
  const start = opened ? (s.paid_since ?? view[1]!.ts) : first;
  // Daily points do not fall on the window's edge: a day and a half is no gap.
  const since = first - axis.from > 1.5 * 86400 ? start : null;
  const sorted = (s.config_switches || []).slice().sort((a, b) => a.ts - b.ts);
  // A config chosen before the first day traded is the one it opened with, not a switch; so is one a stake began with, on that day.
  const begun = s.paid_since === start ? start + 86399 : start - 1;
  const switches = sorted.filter((c) => c.ts > begun && c.ts <= last.ts);

  // The config already running when the view opens, then every run that starts
  // inside it; each period runs to the next head or to the view's end.
  const runs = configRuns(sorted);
  const active = runs.filter((r) => r.since <= Math.max(start, begun)).pop();
  const heads = [
    ...(active ? [{ ts: first, run: active, startsInside: false }] : []),
    ...runs.filter((r) => r.since > Math.max(start, begun) && r.since <= last.ts).map((run) => ({ ts: run.since, run, startsInside: true })),
  ];
  const periods: Period[] = heads.map((h, i) => ({
    start: h.ts,
    end: heads[i + 1]?.ts ?? last.ts,
    template_name: h.run.template_name,
    startsInside: h.startsInside,
    run: h.run,
  }));

  return {
    kind: "ok",
    view,
    // A window that opens inside this account's history reaches no earlier one.
    earlier: opened && since != null ? earlierViews(s.earlier_accounts ?? [], axis.from, first) : [],
    switches,
    periods,
    reset: reset ?? null,
    axis,
    since,
    onPaidIn,
    paidSince,
    made,
    realizedDays,
    stats: { label, ret: last.return_pct, peak, maxDrawdown, days, pnl, totalPnl },
    caption,
    quote: quoteOf(s.exchange),
  };
}

// Puts a fixed tooltip beside the pointer and inside the viewport. Under a
// finger it goes above the touch point, where the finger does not cover it.
export function placeTip(tip: HTMLElement, x: number, y: number, touch: boolean): void {
  const w = tip.offsetWidth,
    h = tip.offsetHeight;
  const left = Math.max(8, Math.min(x + 14, window.innerWidth - w - 8));
  const top = touch && y - h - 16 >= 8 ? y - h - 16 : Math.max(8, Math.min(y + 14, window.innerHeight - h - 8));
  tip.style.left = left + "px";
  tip.style.top = top + "px";
}
