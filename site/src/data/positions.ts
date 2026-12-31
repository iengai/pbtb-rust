import type { BotAccount, PaperAccount, PaperPosition } from "../api/types";

/** Bybit's symbol for either runtime's spelling: `SOL/USDT:USDT` and `SOLUSDT` are both `SOLUSDT`. */
export const bybitSymbol = (symbol: string) => symbol.split(":")[0]!.replace("/", "");

export type PricedPosition = PaperPosition & {
  /** Null until a price has arrived, as is all that follows from it. */
  mark: number | null;
  value: number | null;
  pnl: number | null;
  /** PnL over the entry value, without leverage. */
  pnlPct: number | null;
};

export type PricedAccount = {
  positions: PricedPosition[];
  balance: number;
  /** The totals are null while any position lacks a price, never a partial sum. */
  value: number | null;
  pnl: number | null;
  equity: number | null;
};

const total = (xs: (number | null)[]) =>
  xs.reduce<number | null>((sum, x) => (sum == null || x == null ? null : sum + x), 0);

/** The account at `marks` (by Bybit symbol), the largest position first. */
export function priceAccount(account: PaperAccount, marks: Record<string, number>): PricedAccount {
  const positions = account.positions.map((p): PricedPosition => {
    const mark = marks[bybitSymbol(p.symbol)] ?? null;
    if (mark == null) return { ...p, mark, value: null, pnl: null, pnlPct: null };
    const pnl = (p.position_side === "short" ? p.entry_price - mark : mark - p.entry_price) * p.qty;
    const cost = p.entry_price * p.qty;
    return { ...p, mark, value: mark * p.qty, pnl, pnlPct: cost > 0 ? (pnl / cost) * 100 : null };
  });
  // Ordered by entry value, which does not move with the price, so rows keep their place.
  positions.sort((a, b) => b.entry_price * b.qty - a.entry_price * a.qty);
  const pnl = total(positions.map((p) => p.pnl));
  return {
    positions,
    balance: account.balance,
    value: total(positions.map((p) => p.value)),
    pnl,
    equity: pnl == null ? null : account.balance + pnl,
  };
}

export type PaidIn = {
  /** The account's balance at `since_ms`, without the PnL open then, and what was paid in since: at its highest where money was taken out again. */
  paid: number;
  /** What was taken out of that. */
  out: number;
  since_ms: number;
  gain: number;
  /** The gain over what was paid in. */
  pct: number;
  /** Whether the gain holds the open PnL; without prices it is the realized one alone. */
  open: boolean;
};

/** A gap between the two readings of the money paid in, as a share of it, that is no withdrawal: they come from two records. */
const NOT_TAKEN_OUT = 0.01;

/**
 * A real account's gain on the money its present config was given, from the moment its totals open at. Null on a paper
 * bot, before the account is read, and on an account emptied before what was paid in is on record. Money taken out does
 * not shrink what the gain is measured on: an account emptied by a transfer lost what it lost, not everything. Balance and
 * trades are read moments apart, so a position closed in between is counted twice until the next read,
 * and what was paid in is recorded after the trades, so a loss booked in between shows as money taken out until then. The curve's return
 * differs, as it weighs a day on a small stake like one on a large stake.
 */
export function onPaidIn(row: BotAccount | undefined, marks: Record<string, number>): PaidIn | null {
  if (!row?.account || row.realized?.since_ms == null) return null;
  const { net, since_ms, most_paid_in: most } = row.realized;
  const { balance, pnl } = priceAccount(row.account, marks);
  if (most == null && balance < 0.01) return null;
  const left = balance - net;
  const out = most != null && most - left > NOT_TAKEN_OUT * most ? most - left : 0;
  const paid = left + out;
  if (!(paid > 0)) return null;
  const gain = net + (pnl ?? 0);
  return { paid, out, since_ms, gain, pct: (gain / paid) * 100, open: pnl != null };
}

/** What the next settlement brings these positions of one contract at the present funding rate; negative is paid. */
export const fundingDue = (positions: PaperPosition[], rate: number, mark: number) =>
  positions.reduce((sum, p) => sum + (p.position_side === "short" ? 1 : -1) * rate * mark * p.qty, 0);
