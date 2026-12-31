import type { BotAccount } from "../api/types";
import { onPaidIn } from "../data/positions";
import type { BotReturnSeries, DailyPoint } from "./returnCurve";

const DAY = 86400;
// Less than this has not moved a money figure the page shows.
const CENT = 0.005;

/**
 * A real account's series drawn the way Bybit draws an account's P&L: at the close of each day since the present config's
 * totals open, what was made by then, open PnL included, over what had been put in by then. The last point is now, and is
 * `onPaidIn`'s figure. A day whose open PnL is not on record stands on realized money alone and says so. Any other series, and one
 * whose money is not on record, comes back as it is.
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
    // Between a close with open PnL and one without, only the realized money can be told.
    const whole = known && open != null;
    out.push({
      ts,
      index: 100 + pct,
      return_pct: pct,
      realized_usdt: cum - realized,
      cum_realized_usdt: cum,
      day: { usdt: whole ? total - pnl : cum - realized, base: from + paidIn, whole, paid: paidIn, total },
    });
    pnl = total;
    realized = cum;
    known = open != null;
  };

  const today = Math.floor(row!.account!.saved_ms / 1000 / DAY) * DAY;
  for (const p of (series.points ?? []).slice().sort((a, b) => a.ts - b.ts)) {
    if (p.ts < start || p.ts >= today || p.cum_realized_usdt == null) continue;
    add(p.ts, p.cum_realized_usdt - before, p.open_usdt ?? null);
  }
  // An account at rest since its last day has no today to add.
  if (out.length === 0 || !known || Math.abs(now.gain - pnl) >= CENT) add(today, net, now.open ? now.gain - net : null, now.paid);
  return {
    ...series,
    generated_at: Math.max(series.generated_at ?? 0, Math.floor(row!.account!.saved_ms / 1000)),
    current_return_pct: now.pct,
    total_realized_usdt: net,
    points: out,
    capital_resets: [],
    earlier_accounts: [],
    paid_since: start,
  };
}
