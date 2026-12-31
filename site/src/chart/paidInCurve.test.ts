import cases from "../../../tests/fixtures/paid_in_curve.json";
import { describe, expect, it } from "vitest";
import type { BotAccount } from "../api/types";
import { onPaidIn } from "../data/positions";
import { withPaidIn } from "./paidInCurve";
import { type BotReturnSeries, selectWindow } from "./returnCurve";
import { monthlyReturns, shareOf } from "./water";

const DAY = 86400;
const point = (day: number, cum: number, open_usdt?: number) => ({ ts: day * DAY, index: 100, return_pct: 0, cum_realized_usdt: cum, open_usdt });
// 1000 held when the config began on day 10, 50 of it earned before; 2000 paid in on day 12.
const series: BotReturnSeries = {
  points: [point(9, 50, 5), point(10, 60, -20), point(11, 60), point(12, 100, 30)],
  paid_in: [
    { ts: 0, usdt: 950 },
    { ts: 12 * DAY, usdt: 2950 },
  ],
  capital_resets: [3 * DAY],
};
const row = (day: number, net: number, qty = 1): BotAccount => ({
  bot_id: "a",
  account: {
    saved_ms: (day * DAY + 60) * 1000,
    balance: 3000 + net,
    positions: qty ? [{ symbol: "SOLUSDT", position_side: "long", qty, entry_price: 100 }] : [],
    source: "bybit",
  },
  realized: { net, since_ms: (10 * DAY + 7200) * 1000, switched: true, put_in: 3000, before: 50 },
});
const marks = { SOLUSDT: 40 };

describe("withPaidIn", () => {
  const drawn = withPaidIn(series, row(13, 80), marks)!;

  it("counts each close from the stake's first day, open PnL included, over what was put in by then", () => {
    expect(drawn.points!.map((p) => [p.ts / DAY, p.return_pct])).toEqual([
      [10, -1],
      [12, (80 / 3000) * 100],
      [13, (20 / 3000) * 100],
    ]);
  });

  // The collector's `Capital::curve` draws the public curves; the same file holds it to this rule.
  it.each(cases)("draws what the showcase publishes: $name", (c) => {
    const { net, now } = c;
    const before = c.realized - net;
    const levels = c.paid_in.map(([day, usdt]) => ({ ts: day! * DAY, usdt: usdt! }));
    const opening = Math.max(0, levels.filter((l) => l.ts <= c.since * DAY).length - 1);
    const paid = levels.slice(opening + 1).reduce((sum, l, i) => sum + Math.max(0, l.usdt - levels[opening + i]!.usdt), 0);
    const held: BotAccount = {
      bot_id: "a",
      account: {
        saved_ms: now.day * DAY * 1000,
        balance: now.balance,
        positions: now.open ? [{ symbol: "SOLUSDT", position_side: "long", qty: 1, entry_price: 100 }] : [],
        source: "bybit",
      },
      realized: { net, since_ms: c.since * DAY * 1000, switched: true, put_in: levels[opening]!.usdt + before + paid, before },
    };
    const points = c.closes.map(([day, cum, open]) => point(day!, cum!, open ?? undefined));
    const got = withPaidIn({ points, paid_in: levels }, held, { SOLUSDT: 100 + now.open })!.points!;
    expect(got.map((p) => p.ts / DAY)).toEqual(c.points.map(([day]) => day));
    got.forEach((p, i) => {
      const [, pct, own] = c.points[i]!;
      expect(p.return_pct).toBeCloseTo(pct!, 3);
      if (own == null) expect(p.day!.whole).toBe(false);
      else expect(shareOf(p.day!)).toBeCloseTo(own, 3);
    });
  });

  it("ends at the figure in large, whatever the range", () => {
    const pct = onPaidIn(row(13, 80), marks)!.pct;
    for (const range of [0, 1, 2]) {
      expect(selectWindow(drawn, range)).toMatchObject({ kind: "ok", paidSince: 10 * DAY, stats: { ret: expect.closeTo(pct) } });
    }
    // A window that opens after the stake is not re-based to its own first day.
    const long = { ...series, points: Array.from({ length: 60 }, (_, i) => point(10 + i, 50 + i, 0)) };
    expect(selectWindow(withPaidIn(long, row(70, 80), marks)!, 0)).toMatchObject({ stats: { ret: expect.closeTo(pct) }, view: { length: 31 } });
  });

  it("leaves out a close whose open PnL is not on record", () => {
    expect(drawn.points!.some((p) => p.ts === 11 * DAY)).toBe(false);
    // Its realized money still counts in the sum.
    expect(drawn.realized_days!.map((d) => [d.ts / DAY, d.usdt])).toEqual([
      [10, 10],
      [11, 0],
      [12, 40],
      [13, 30],
    ]);
    expect(selectWindow(drawn, 1)).toMatchObject({ stats: { pnl: 80 } });
  });

  it("opens before the day it counts from, also when that day has no point", () => {
    const late = { ...series, points: [point(10, 60), point(11, 60), point(12, 100, 30)] };
    const win = selectWindow(withPaidIn(late, row(13, 80), marks)!, 1);
    expect(win).toMatchObject({ since: 10 * DAY, view: [{ ts: 9 * DAY, return_pct: 0 }, { ts: 12 * DAY }, { ts: 13 * DAY }] });
  });

  it("tells a day's own money and what it was made on", () => {
    const [first, third, now] = drawn.points!.map((p) => p.day!);
    expect(first).toEqual({ usdt: -10, base: 1000, whole: true, paid: 0, total: -10 });
    // The close before had no open PnL on record: the realized money alone.
    expect(third).toEqual({ usdt: 40, base: 2990, whole: false, paid: 2000, total: 80 });
    expect(now).toEqual({ usdt: -60, base: 3080, whole: true, paid: 0, total: 20 });
    expect(shareOf(now!)).toBeCloseTo((-60 / 3080) * 100);
  });

  it("replaces the running day, and adds none to an account at rest", () => {
    expect(withPaidIn(series, row(12, 50), marks)!.points!.map((p) => p.ts / DAY)).toEqual([10, 12]);
    const rest = { ...series, points: [point(10, 60, 0), point(12, 100, 0)] };
    const drawnRest = withPaidIn(rest, row(20, 50, 0), marks)!;
    expect(drawnRest.points).toHaveLength(2);
    // 500 more has come in since its last trade, which no step tells yet.
    const more = row(20, 50, 0);
    more.account!.balance += 500;
    expect(withPaidIn(rest, more, marks)!.points!.at(-1)!.return_pct).toBeCloseTo((50 / 3500) * 100);
  });

  it("gives the month what it made over what it had", () => {
    // 20 made in all, on the 1000 it opened with and the 2000 paid in.
    const [month] = monthlyReturns(drawn, 6);
    expect(month!.ret).toBeCloseTo((20 / 3000) * 100);
  });

  it("leaves a series alone whose money is not on record", () => {
    expect(withPaidIn({ points: series.points }, row(13, 80), marks)!.paid_since).toBeUndefined();
    const paper = row(13, 80);
    paper.realized!.since_ms = null;
    expect(withPaidIn(series, paper, marks)).toBe(series);
  });
});
