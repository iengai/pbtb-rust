import { describe, expect, it } from "vitest";
import type { BotAccount, PaperAccount } from "../api/types";
import { bybitSymbol, fundingDue, onPaidIn, priceAccount } from "./positions";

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

describe("onPaidIn", () => {
  const row = (realized: BotAccount["realized"]): BotAccount => ({ bot_id: "a", account, realized });
  const real = { net: 200, since_ms: 1, switched: true };
  const marks = { SOLUSDT: 110, HYPEUSDT: 75 };

  it("measures equity against what was paid in", () => {
    // 800 paid in, 200 realized, 230 of open loss.
    expect(onPaidIn(row(real), marks)).toEqual({ paid: 800, out: 0, since_ms: 1, gain: -30, pct: -3.75, open: true });
  });
  it("falls back to the realized gain while a price is missing", () => {
    expect(onPaidIn(row(real), { SOLUSDT: 110 })).toEqual({ paid: 800, out: 0, since_ms: 1, gain: 200, pct: 25, open: false });
  });
  it("measures an account that money was taken out of on the most paid in", () => {
    const empty = { ...row({ net: -100, since_ms: 1, switched: true, most_paid_in: 400 }), account: { ...account, balance: 0, positions: [] } };
    expect(onPaidIn(empty, marks)).toEqual({ paid: 400, out: 300, since_ms: 1, gain: -100, pct: -25, open: true });
    // Two records of the same money, a little apart.
    expect(onPaidIn(row({ ...real, most_paid_in: 805 }), marks)).toMatchObject({ paid: 800, out: 0 });
    // Before the collector has recorded it, an emptied account would read as lost to the last coin.
    expect(onPaidIn({ ...empty, realized: { ...real, net: -100 } }, marks)).toBeNull();
  });
  it("has none for a paper bot, or with more taken out than paid in", () => {
    expect(onPaidIn(row({ ...real, since_ms: null }), marks)).toBeNull();
    expect(onPaidIn(row({ ...real, net: 1000 }), marks)).toBeNull();
    expect(onPaidIn(undefined, marks)).toBeNull();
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
    const short = { symbol: "REDUSDT", position_side: "short", qty: 2000, entry_price: 0.085 };
    expect(fundingDue([short], -0.031, 0.134)).toBeCloseTo(-8.308);
    expect(fundingDue([{ ...short, position_side: "long" }], -0.031, 0.134)).toBeCloseTo(8.308);
    expect(fundingDue([], -0.031, 0.134)).toBe(0);
  });
});
