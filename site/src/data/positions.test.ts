import { describe, expect, it } from "vitest";
import type { PaperAccount } from "../api/types";
import { bybitSymbol, fundingDue, priceAccount } from "./positions";

const account: PaperAccount = {
  saved_ms: 1,
  balance: 1000,
  positions: [
    { symbol: "SOL/USDT:USDT", position_side: "long", qty: 2, entry_price: 100 },
    { symbol: "HYPEUSDT", position_side: "short", qty: 10, entry_price: 50 },
  ],
  source: "rs",
};

describe("bybitSymbol", () => {
  it("reads both runtimes' spellings", () => {
    expect(bybitSymbol("SOL/USDT:USDT")).toBe("SOLUSDT");
    expect(bybitSymbol("1000PEPEUSDT")).toBe("1000PEPEUSDT");
  });
});

describe("priceAccount", () => {
  it("values longs and shorts at the mark, the largest entry first", () => {
    const a = priceAccount(account, { SOLUSDT: 110, HYPEUSDT: 55 });
    expect(a.positions.map((p) => [p.symbol, p.value, p.pnl, p.pnlPct])).toEqual([
      ["HYPEUSDT", 550, -50, -10],
      ["SOL/USDT:USDT", 220, 20, 10],
    ]);
    expect([a.value, a.pnl, a.equity]).toEqual([770, -30, 970]);
  });

  it("gives no totals while a price is missing", () => {
    const a = priceAccount(account, { SOLUSDT: 110 });
    expect(a.positions.find((p) => p.symbol === "SOL/USDT:USDT")?.pnl).toBe(20);
    expect([a.value, a.pnl, a.equity]).toEqual([null, null, null]);
  });

  it("is worth its balance when flat", () => {
    const a = priceAccount({ ...account, positions: [] }, {});
    expect([a.value, a.pnl, a.equity]).toEqual([0, 0, 1000]);
  });
});

describe("fundingDue", () => {
  it("charges the side the rate is against", () => {
    const f = { rate: -0.031, next_ms: 0, interval_hours: 8, mark: 0.134 };
    const short = { symbol: "REDUSDT", position_side: "short", qty: 2000, entry_price: 0.085 };
    expect(fundingDue([short], f)).toBeCloseTo(-8.308);
    expect(fundingDue([{ ...short, position_side: "long" }], f)).toBeCloseTo(8.308);
    expect(fundingDue([], f)).toBe(0);
  });
});
