// The geometry behind the water pictures: 0% is the surface, a gain stands
// above it and a loss sinks below. Pure and language-free; the drawing lives in
// components/Sea.tsx and the pages. X runs from 0 to 1000 (`VIEW_W`) whatever
// the drawn width, because the pictures stretch sideways; y is in CSS pixels.

import { type BotReturnSeries, type ChartWindow, type DailyPoint, type DayMade, type Period, type ViewPoint, withOpening } from "./returnCurve";

const DAY = 86400;
export const VIEW_W = 1000;

export type Pt = { ts: number; v: number };

/** A gain or a loss as the pages headline it: signed, with one decimal below a hundred. */
export function signed(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return "—";
  const digits = Math.abs(v) >= 100 ? 0 : 1;
  const text = Math.abs(v).toFixed(digits);
  // A value that rounds to nothing has no sign to show.
  if (Number(text) === 0) return `${text}%`;
  return `${v > 0 ? "+" : "−"}${text}%`;
}

export type Range = { lo: number; hi: number };

/** The values' range, always holding 0 and at least `min` on either side of it. */
export function rangeOf(values: number[], min: number): Range {
  let lo = -min,
    hi = min;
  for (const v of values) {
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  return { lo, hi };
}

/** Maps a value to its height in a picture whose highest value sits at `top` and lowest at `bottom`. */
export function yOf({ lo, hi }: Range, top: number, bottom: number): (v: number) => number {
  return (v) => top + ((hi - v) / (hi - lo)) * (bottom - top);
}

/** Round grid values inside a range, about five of them, 0 among them. */
export function niceTicks({ lo, hi }: Range): number[] {
  const rough = (hi - lo) / 5;
  const mag = 10 ** Math.floor(Math.log10(rough));
  const step = ([1, 2, 5, 10].find((k) => k * mag >= rough) ?? 10) * mag;
  const out: number[] = [];
  for (let i = Math.ceil(lo / step); i * step <= hi; i++) out.push(i === 0 ? 0 : Number((i * step).toPrecision(12)));
  return out;
}

/** The value at a time, interpolated between points; null outside the curve. */
export function at(pts: Pt[], ts: number): number | null {
  const n = pts.length;
  if (n === 0 || ts < pts[0]!.ts || ts > pts[n - 1]!.ts) return null;
  // Binary search for the first point at or after `ts`.
  let a = 0,
    b = n - 1;
  while (a < b) {
    const m = (a + b) >> 1;
    if (pts[m]!.ts < ts) a = m + 1;
    else b = m;
  }
  const q = pts[a]!;
  if (a === 0 || q.ts === ts) return q.v;
  const p = pts[a - 1]!;
  return p.v + ((ts - p.ts) / (q.ts - p.ts)) * (q.v - p.v);
}

/** The curve up to a time, ending exactly there. */
export function until(pts: Pt[], ts: number): Pt[] {
  const out = pts.filter((p) => p.ts <= ts);
  const last = out[out.length - 1];
  if (!last || last.ts === ts) return out;
  const v = at(pts, ts);
  if (v != null) out.push({ ts, v });
  return out;
}

export type Span = { from: number; to: number };

/** The time covered by every curve together; null when none has two points. */
export function spanOf(curves: Pt[][]): Span | null {
  let from = Infinity,
    to = -Infinity;
  for (const c of curves) {
    if (c.length < 2) continue;
    from = Math.min(from, c[0]!.ts);
    to = Math.max(to, c[c.length - 1]!.ts);
  }
  return from < to ? { from, to } : null;
}

export const xOf =
  ({ from, to }: Span) =>
  (ts: number): number =>
    ((ts - from) / (to - from)) * VIEW_W;

/** What the day ending at `ts` made of the account by itself, in percent; null on a curve's first point. */
export function dayOf(pts: Pt[], ts: number): number | null {
  const i = pts.findIndex((p) => p.ts === ts);
  return i > 0 ? grew(pts[i - 1]!.v, pts[i]!.v) : null;
}

/** What a day made of the equity it traded with, in percent; null on none. */
export const shareOf = (day: DayMade): number | null => (day.base > 0 ? (day.usdt / day.base) * 100 : null);

/** The return between two readings of one curve, all in percent; null when nothing was left at the first. */
const grew = (from: number, to: number): number | null =>
  from > -100 ? ((100 + to) / (100 + from) - 1) * 100 : null;

/** The curve as an SVG path. */
export function trail(pts: Pt[], x: (ts: number) => number, y: (v: number) => number): string {
  return pts.map((p, i) => `${i ? "L" : "M"}${x(p.ts).toFixed(1)} ${y(p.v).toFixed(1)}`).join("");
}

// The curve with a point added wherever it crosses the surface, so the area
// above and the area below meet exactly on it.
function crossed(pts: Pt[]): Pt[] {
  const out: Pt[] = [];
  pts.forEach((p, i) => {
    const prev = pts[i - 1];
    if (prev && prev.v * p.v < 0) {
      out.push({ ts: prev.ts + (prev.v / (prev.v - p.v)) * (p.ts - prev.ts), v: 0 });
    }
    out.push(p);
  });
  return out;
}

/** The area between the curve and the surface, on one side of it. */
export function pool(pts: Pt[], x: (ts: number) => number, y: (v: number) => number, side: "up" | "down"): string {
  if (pts.length < 2) return "";
  const cut = side === "up" ? (v: number) => Math.max(v, 0) : (v: number) => Math.min(v, 0);
  const zero = y(0).toFixed(1);
  const first = x(pts[0]!.ts).toFixed(1);
  const last = x(pts[pts.length - 1]!.ts).toFixed(1);
  const edge = trail(
    crossed(pts).map((p) => ({ ts: p.ts, v: cut(p.v) })),
    x,
    y,
  );
  return `M${first} ${zero}${edge.replace("M", "L")}L${last} ${zero}Z`;
}

export type Label = { y: number; h: number };

/** Labels wanted at `y` (their middle), each `h` tall, moved apart so none overlap and all stay above
 *  `bottom`. Returns the middles, in the order given. */
export function spread(labels: Label[], bottom: number): number[] {
  const order = labels.map((l, i) => ({ ...l, i })).sort((a, b) => a.y - b.y);
  order.forEach((l, k) => {
    const prev = order[k - 1];
    if (prev) l.y = Math.max(l.y, prev.y + (prev.h + l.h) / 2);
  });
  let limit = bottom;
  for (let k = order.length - 1; k >= 0; k--) {
    const l = order[k]!;
    l.y = Math.min(l.y, limit - l.h / 2);
    limit = l.y - l.h / 2;
  }
  const out: number[] = [];
  for (const l of order) out[l.i] = l.y;
  return out;
}

export type Month = { year: number; month: number; ret: number };

/** The return of each calendar month (UTC), oldest first, at most `count` of them. A month's base is
 *  the last close before it, the account's opening when the series starts inside it, or where
 *  the index restarted when a re-funding falls inside it: nothing is measured across a re-funding, which replaced
 *  the capital. */
export function monthlyReturns(series: BotReturnSeries, count: number): Month[] {
  const points = withOpening(series.points, series.paid_since);
  const resets = series.capital_resets ?? [];
  const months: (Month & { base: number })[] = [];
  if (series.paid_since != null) return paidInMonths(points.slice(1), count);
  points.forEach((p, i) => {
    // The opening is the first day's base; its own date may fall in the month before.
    if (i === 0 && points.length > (series.points ?? []).length) return;
    const d = new Date(p.ts * 1000);
    const year = d.getUTCFullYear(),
      month = d.getUTCMonth();
    const prev = points[i - 1];
    // The index restarts at a re-funding, so that day's own return is what stands between its point and its base.
    const restart = p.index - (p.return_pct ?? 0);
    const refunded = prev != null && resets.some((r) => r > prev.ts && r <= p.ts);
    let cur = months[months.length - 1];
    if (!cur || cur.year !== year || cur.month !== month) {
      cur = { year, month, ret: 0, base: refunded ? restart : (prev ?? p).index };
      months.push(cur);
    } else if (refunded) {
      cur.base = restart;
    }
    cur.ret = cur.base > 0 ? (p.index / cur.base - 1) * 100 : 0;
  });
  return months.slice(-count).map(({ year, month, ret }) => ({ year, month, ret }));
}

// The months of a curve on the money put in: what each made, over the equity it opened with and what was paid in during it.
function paidInMonths(points: DailyPoint[], count: number): Month[] {
  const months: (Month & { base: number; from: number })[] = [];
  let made = 0;
  for (const p of points) {
    const { base, paid, total } = p.day!;
    const d = new Date(p.ts * 1000);
    const year = d.getUTCFullYear(),
      month = d.getUTCMonth();
    let cur = months[months.length - 1];
    if (cur?.year !== year || cur.month !== month) months.push((cur = { year, month, ret: 0, base, from: made }));
    else cur.base += paid;
    cur.ret = cur.base > 0 ? ((total - cur.from) / cur.base) * 100 : 0;
    made = total;
  }
  return months.slice(-count).map(({ year, month, ret }) => ({ year, month, ret }));
}

/** How far an account's multiple stands from the surface: a doubling rises exactly as far as a halving
 *  sinks, so a backtest's gain and its drawdown share one ruler. `floor` is the least multiple drawn:
 *  a wiped account rests there. */
export function depth(multiple: number, floor = 0.02): number {
  return Math.log2(Math.max(multiple, floor));
}

/** The config that was active at a time; at a switch the later one. */
export function periodAt(periods: Period[], ts: number): number {
  for (let i = periods.length - 1; i >= 0; i--) {
    if (ts >= periods[i]!.start && ts <= periods[i]!.end) return i;
  }
  return -1;
}

/** The config the pointer's reading falls on, or the current one. */
export function periodUnder(win: Extract<ChartWindow, { kind: "ok" }>, at: number | null): number {
  if (at == null) return win.periods.length - 1;
  const { from, to } = win.axis;
  const ts = from + at * (to - from);
  // The periods are the running account's, none of an earlier one's days.
  if (win.earlier.length > 0 && ts < win.view[0]!.ts) return -1;
  // In an empty stretch the picture reads its first point, and so does this.
  return periodAt(win.periods, Math.min(win.view.at(-1)!.ts, Math.max(win.view[0]!.ts, ts)));
}

/** Whole days between two times. */
export const daysBetween = (from: number, to: number): number => Math.round((to - from) / DAY);

/** What each day after a window's first point brought: its realized PnL when every day has one,
 *  else its return in percent. `realizedDays` is that PnL where the points leave days out. */
export function dailyOf(view: ViewPoint[], realizedDays?: { ts: number; usdt: number }[] | null): { bars: Pt[]; money: boolean } {
  if (realizedDays) return { bars: realizedDays.map((d) => ({ ts: d.ts, v: d.usdt })), money: true };
  const days = view.slice(1);
  if (days.every((p) => p.realized_usdt != null)) {
    return { bars: days.map((p) => ({ ts: p.ts, v: p.realized_usdt! })), money: true };
  }
  return {
    bars: days.map((p, i) => ({ ts: p.ts, v: grew(view[i]!.return_pct, p.return_pct) ?? 0 })),
    money: false,
  };
}
