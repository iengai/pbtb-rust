import { describe, expect, it } from "vitest";
import type { PaperFill } from "../api/types";
import { fillMarks, ordersOf, rangeWith } from "./coinMarks";

const fill = (ts_ms: number, over: Partial<PaperFill> = {}): PaperFill => ({
  ts_ms,
  symbol: "SOL/USDT:USDT",
  side: "buy",
  position_side: "short",
  qty: 1,
  price: 1,
  fee: 0,
  pnl: 1,
  reason: "take_profit",
  maker: null,
  source: "rs",
  ...over,
});

describe("fillMarks", () => {
  it("gathers one candle's trades of a kind and leaves the rest out", () => {
    const fills = [
      fill(59_000),
      fill(61_000),
      fill(119_000),
      fill(62_000, { side: "sell", reason: "entry", pnl: 0 }),
      fill(63_000, { reason: "funding", side: "" }),
      fill(64_000, { symbol: "BTCUSDT" }),
    ];
    expect(fillMarks(fills, "SOLUSDT", "1", 60_000)).toEqual([
      { start_ms: 60_000, buy: true, kind: "takeProfit", count: 2 },
      { start_ms: 60_000, buy: false, kind: "first", count: 1 },
    ]);
  });
});

describe("ordersOf", () => {
  it("lists one symbol's orders from the highest price down", () => {
    const order = (symbol: string, price: number) => ({
      symbol,
      side: "buy",
      position_side: "short",
      qty: 1,
      price,
      conditional: false,
      reason: "take_profit",
    });
    const orders = [order("SOLUSDT", 1), order("SOL/USDT:USDT", 3), order("BTCUSDT", 2)];
    expect(ordersOf(orders, "SOLUSDT").map((o) => o.price)).toEqual([3, 1]);
  });
});

describe("rangeWith", () => {
  it("reaches a near level and not a far one", () => {
    expect(rangeWith({ min: 10, max: 20 }, [5, 25, 40])).toEqual({ min: 5, max: 25 });
    expect(rangeWith({ min: 10, max: 20 }, [])).toEqual({ min: 10, max: 20 });
  });
});
