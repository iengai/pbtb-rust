import type { BotAccount } from "../api/types";
import { NOT_TAKEN_OUT, onPaidIn } from "../data/positions";
import type { BotReturnSeries, DailyPoint } from "./returnCurve";

const DAY = 86400;
// Less than this has not moved a money figure the page shows.
const CENT = 0.005;

/**
 * A real account's series drawn the way Bybit draws an account's P&L: at the close of each day since the present config's
 * totals open, what was made by then, open PnL included, over what had been put in by then. The last point is now, and is
 * `onPaidIn`'s figure; `lastDays` counts a shorter stretch of it by itself. A past close whose open PnL is not on record has no point, and the next one tells its day's realized money alone.
 * The collector works the showcase's percentages out by the same rule (`Capital::curve`, `src/domain/returncurve.rs`).
 * Any other series, and one whose money is not on record, comes back as it is.
 */
export function withPaidIn(series: BotReturnSeries | null, row: BotAccount | undefined, marks: Record<string, number>): BotReturnSeries | null {
  const now = onPaidIn(row, marks);
  const before = row?.realized?.before;
  const levels = series?.paid_in;
  if (!series || !now || before == null || !levels?.length) return series;
  const { net } = row!.realized!;
  const start = Math.floor(now.since_ms / 1000 / DAY) * DAY;
  const opening = Math.max(0, levels.filter((l) => l.ts <= start).length - 1);
  const held = levels[opening]!.usdt + before;

  const out: DailyPoint[] = [];
  let step = opening + 1;
  let level = held;
  let put = held;
  let pnl = 0;
  let realized = 0;
  // What was realized by the last close, and whether that close has a point.
  let closed = 0;
  let known = true;
  const add = (ts: number, cum: number, open: number | null, paid?: number) => {
    const from = level + pnl;
    let paidIn = 0;
    for (; step < levels.length && levels[step]!.ts <= ts; step++) {
      paidIn += Math.max(0, levels[step]!.usdt - levels[step - 1]!.usdt);
      level = levels[step]!.usdt + before;
    }
    put += paidIn;
    const total = cum + (open ?? 0);
    const base = paid ?? put;
    const pct = base > 0 ? (total / base) * 100 : 0;
    // From a close without open PnL, or to one, only the realized money can be told.
    const whole = known && open != null;
    out.push({
      ts,
      index: 100 + pct,
      return_pct: pct,
      realized_usdt: cum - realized,
      cum_realized_usdt: cum,
      day: { usdt: whole ? total - pnl : cum - closed, base: from + paidIn, whole, paid: paidIn, total, put: paid == null ? put : withUnrecorded(put, paid), equity: level + total },
    });
    pnl = total;
    realized = closed = cum;
    known = open != null;
  };

  const days: { ts: number; usdt: number }[] = [];
  const today = Math.floor(row!.account!.saved_ms / 1000 / DAY) * DAY;
  for (const p of (series.points ?? []).slice().sort((a, b) => a.ts - b.ts)) {
    if (p.ts < start || p.ts >= today || p.cum_realized_usdt == null) continue;
    const cum = p.cum_realized_usdt - before;
    days.push({ ts: p.ts, usdt: cum - closed });
    if (p.open_usdt != null) add(p.ts, cum, p.open_usdt);
    else {
      closed = cum;
      known = false;
    }
  }
  const last = out[out.length - 1];
  if (!last || !known || Math.abs(now.gain - pnl) >= CENT) {
    days.push({ ts: today, usdt: net - closed });
    add(today, net, now.open ? now.gain - net : null, now.paid);
  } else {
    // An account at rest since its last day has no today to add, but money may have come in since.
    out[out.length - 1] = { ...last, index: 100 + now.pct, return_pct: now.pct, day: { ...last.day!, total: now.gain, put: withUnrecorded(put, now.paid) } };
  }
  return {
    ...series,
    generated_at: Math.max(series.generated_at ?? 0, Math.floor(row!.account!.saved_ms / 1000)),
    current_return_pct: now.pct,
    total_realized_usdt: net,
    points: out,
    capital_resets: [],
    earlier_accounts: [],
    paid_since: start,
    realized_days: days,
  };
}

/** The deposits on record, or the present stake where it holds one not recorded yet. A smaller gap is no money that moved. */
const withUnrecorded = (put: number, stake: number) => (stake - put > NOT_TAKEN_OUT * put ? stake : put);

/** What a stretch of days made, on the equity it opened with and what was paid in during it. */
export type Made = { usdt: number; equity: number; paid: number };

/**
 * Days of a curve on the money put in counted by themselves: at each close what was made since the first of them, over the
 * equity at that close and what was paid in since. Null where there was no money to measure on. The collector works the
 * showcase's out by the same rule (`last_days`, `src/domain/returncurve.rs`).
 */
export function lastDays(points: DailyPoint[]): { pct: number[]; made: Made } | null {
  const base = points[0]!.day!;
  const since = (p: DailyPoint): Made => ({ usdt: p.day!.total - base.total, equity: base.equity, paid: p.day!.put - base.put });
  const share = ({ usdt, equity, paid }: Made) => (equity + paid > 0 ? (usdt / (equity + paid)) * 100 : 0);
  const made = since(points[points.length - 1]!);
  return made.equity + made.paid > 0 ? { pct: points.map((p) => share(since(p))), made } : null;
}
