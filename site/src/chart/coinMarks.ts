import type { AccountOrder, PaperFill } from "../api/types";
import { bybitSymbol } from "../data/positions";
import { type Interval, INTERVAL_MS } from "../data/klines";
import { type FillKind, fillKind } from "../pages/fillKind";

/** The trades of one kind and side inside one candle, drawn as one mark. */
export type FillMark = { start_ms: number; buy: boolean; kind: FillKind | null; count: number };

/** A symbol's trades as marks on candles from `from_ms` on, oldest first; funding trades nothing. */
export function fillMarks(fills: PaperFill[], symbol: string, interval: Interval, from_ms: number): FillMark[] {
  const marks = new Map<string, FillMark>();
  for (const f of fills) {
    const kind = fillKind(f);
    if (kind === "funding" || bybitSymbol(f.symbol) !== symbol) continue;
    const start_ms = f.ts_ms - (f.ts_ms % INTERVAL_MS[interval]);
    if (start_ms < from_ms) continue;
    const buy = f.side === "buy";
    const key = `${start_ms}:${buy}:${kind}`;
    const mark = marks.get(key);
    if (mark) mark.count++;
    else marks.set(key, { start_ms, buy, kind, count: 1 });
  }
  return [...marks.values()].sort((a, b) => a.start_ms - b.start_ms);
}

/** A symbol's waiting orders, the highest price first, as a ladder is read. */
export const ordersOf = (orders: AccountOrder[], symbol: string) =>
  orders.filter((o) => bybitSymbol(o.symbol) === symbol).sort((a, b) => b.price - a.price);

/**
 * The price range to draw: the candles' own, stretched to the levels no farther from it than its own height. A
 * stop at twice the price would otherwise press the candles flat.
 */
export function rangeWith(range: { min: number; max: number }, levels: number[]): { min: number; max: number } {
  const reach = range.max - range.min;
  const near = levels.filter((v) => v >= range.min - reach && v <= range.max + reach);
  return { min: Math.min(range.min, ...near), max: Math.max(range.max, ...near) };
}
