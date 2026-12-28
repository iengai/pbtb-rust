import { describe, expect, it } from "vitest";
import type { BotAccount } from "../api/types";
import { withAccount } from "./livePoint";

const DAY = 86400;
const at = (day: number) => (day * DAY + 3600) * 1000;
const paper = (balance: number, net: number, day: number): BotAccount => ({
  bot_id: "b",
  account: { saved_ms: at(day), balance, positions: [], source: "pbtb1" },
  realized: { net, since_ms: null, switched: false },
});
const series = {
  points: [
    { ts: 9 * DAY, index: 101, return_pct: 1, realized_usdt: 2, cum_realized_usdt: 2 },
    { ts: 10 * DAY, index: 102, return_pct: 2, realized_usdt: 2, cum_realized_usdt: 4 },
  ],
};

describe("withAccount", () => {
  it("moves the day's point to what the paper account has made", () => {
    const s = withAccount(series, paper(210, 10, 10))!;
    expect(s.points).toHaveLength(2);
    expect(s.points![1]).toMatchObject({ ts: 10 * DAY, realized_usdt: 8, cum_realized_usdt: 10 });
    expect(s.points![1]!.index).toBeCloseTo(105);
  });

  it("adds the day the collector has not seen", () => {
    const s = withAccount(series, paper(210, 10, 11))!;
    expect(s.points!.map((p) => p.ts / DAY)).toEqual([9, 10, 11]);
    expect(s.points![2]!.realized_usdt).toBeCloseTo(6);
  });

  it("gives a bot without a series its first point", () => {
    expect(withAccount(null, paper(101, 1, 11))!.points).toMatchObject([{ ts: 11 * DAY, realized_usdt: 1 }]);
    expect(withAccount(null, paper(100, 0, 11))).toBeNull();
  });

  it("leaves a real account's series, and one with nothing new, as they are", () => {
    const real = { ...paper(210, 10, 11), realized: { net: 10, since_ms: 5, switched: true } };
    expect(withAccount(series, real)).toBe(series);
    expect(withAccount(series, paper(204, 4, 11))).toBe(series);
    expect(withAccount(series, undefined)).toBe(series);
  });

  it("does not stitch a started-over account onto the old one's curve", () => {
    const old = { points: [{ ts: 10 * DAY, index: 50, return_pct: -50, realized_usdt: -500, cum_realized_usdt: -500 }] };
    expect(withAccount(old, paper(201, 1, 11))).toBe(old);
  });
});
