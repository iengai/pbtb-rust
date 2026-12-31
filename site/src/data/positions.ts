import type { PaperAccount, PaperPosition } from "../api/types";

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

/** What the next settlement brings these positions of one contract at the present funding rate; negative is paid. */
export const fundingDue = (positions: PaperPosition[], rate: number, mark: number) =>
  positions.reduce((sum, p) => sum + (p.position_side === "short" ? 1 : -1) * rate * mark * p.qty, 0);
