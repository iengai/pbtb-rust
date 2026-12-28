import type { BotAccount } from "../api/types";
import type { BotReturnSeries } from "./returnCurve";

const DAY = 86400;
// Less than this has not moved a money figure the page shows.
const CENT = 0.005;
// How far a series may stand from the account's opening balance, as a share of it, by rounding alone.
const MISFIT = 0.005;

/**
 * A paper bot's series brought up to what its account has made by now; the collector rebuilds it once a day. No money
 * enters or leaves such an account, so its balance over the one it opened with is the index itself. Any other series
 * comes back as it is: a real account's depends on its deposits, which only the collector knows.
 */
export function withAccount(series: BotReturnSeries | null, row: BotAccount | undefined): BotReturnSeries | null {
  if (!row?.account || !row.realized || row.realized.since_ms != null) return series;
  const { balance, saved_ms } = row.account;
  const net = row.realized.net;
  const opened = balance - net;
  const points = series?.points ?? [];
  const last = points[points.length - 1];
  if (!(opened > 0) || (last && last.cum_realized_usdt == null)) return series;
  // A series drawn from another opening balance is that of an account since started over.
  if (last && Math.abs((opened * last.index) / 100 - opened - last.cum_realized_usdt!) > opened * MISFIT) return series;
  const earned = net - (last?.cum_realized_usdt ?? 0);
  if (Math.abs(earned) < CENT) return series;

  const today = Math.floor(saved_ms / 1000 / DAY) * DAY;
  const sameDay = last != null && last.ts >= today;
  const index = (100 * balance) / opened;
  const point = {
    ts: sameDay ? last.ts : today,
    index,
    return_pct: index - 100,
    realized_usdt: (sameDay ? (last.realized_usdt ?? 0) : 0) + earned,
    cum_realized_usdt: net,
  };
  return {
    ...series,
    generated_at: Math.floor(saved_ms / 1000),
    current_return_pct: point.return_pct,
    total_realized_usdt: net,
    points: [...(sameDay ? points.slice(0, -1) : points), point],
  };
}
