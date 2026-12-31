import { describe, expect, it } from "vitest";
import { selectWindow } from "./returnCurve";
import {
  VIEW_W,
  at,
  dailyOf,
  dayOf,
  depth,
  monthlyReturns,
  niceTicks,
  periodAt,
  periodUnder,
  pool,
  rangeOf,
  signed,
  spanOf,
  spread,
  trail,
  until,
  xOf,
  yOf,
} from "./water";

const DAY = 86400;
const pt = (d: number, v: number) => ({ ts: d * DAY, v });

const series = (index: number[], start: number, capital_resets: number[] = []) => ({
  id: "b",
  name: "b",
  exchange: "bybit",
  generated_at: 0,
  points: index.map((v, i) => ({ ts: start + i * DAY, index: v, return_pct: v - 100 })),
  capital_resets,
});

describe("signed", () => {
  it("carries the sign, drops decimals from a hundred up, and gives zero none", () => {
    expect([signed(5.62), signed(-12), signed(4656.4), signed(-0.04), signed(null)]).toEqual([
      "+5.6%",
      "−12.0%",
      "+4656%",
      "0.0%",
      "—",
    ]);
  });
});

describe("the picture's scale", () => {
  it("always holds the surface, with room on both sides", () => {
    expect(rangeOf([3, 9], 2)).toEqual({ lo: -2, hi: 9 });
    expect(rangeOf([], 2)).toEqual({ lo: -2, hi: 2 });
  });

  it("puts the highest value at the top and the lowest at the bottom", () => {
    const y = yOf({ lo: -10, hi: 30 }, 100, 500);
    expect([y(30), y(0), y(-10)]).toEqual([100, 400, 500]);
  });

  it("ticks round values, zero among them", () => {
    expect(niceTicks({ lo: -7, hi: 22 })).toEqual([0, 10, 20]);
    expect(niceTicks({ lo: -0.32, hi: 0.17 })).toEqual([-0.3, -0.2, -0.1, 0, 0.1]);
  });

  it("raises a doubling as far as it sinks a halving, and stops at a floor", () => {
    expect(depth(2)).toBe(1);
    expect(depth(0.5)).toBe(-1);
    expect(depth(0)).toBe(depth(0.001));
  });
});

describe("reading a curve", () => {
  const pts = [pt(0, 0), pt(2, 10), pt(3, 4)];

  it("interpolates between points and is null outside them", () => {
    expect(at(pts, 1 * DAY)).toBe(5);
    expect(at(pts, 3 * DAY)).toBe(4);
    expect(at(pts, 4 * DAY)).toBeNull();
    expect(at([], 0)).toBeNull();
  });

  it("cuts the curve exactly at a time", () => {
    expect(until(pts, 1 * DAY)).toEqual([pt(0, 0), pt(1, 5)]);
    expect(until(pts, 2 * DAY)).toEqual([pt(0, 0), pt(2, 10)]);
  });

  it("tells one day's own return from the curve's", () => {
    expect(dayOf(pts, 2 * DAY)).toBeCloseTo(10);
    expect(dayOf(pts, 3 * DAY)).toBeCloseTo(-5.4545, 3);
    expect(dayOf(pts, 0)).toBeNull();
    expect(dayOf([pt(0, -100), pt(1, 5)], DAY)).toBeNull();
  });

  it("spans the curves that have two points", () => {
    expect(spanOf([pts, [pt(1, 0), pt(9, 1)], [pt(50, 1)]])).toEqual({ from: 0, to: 9 * DAY });
    expect(spanOf([[pt(1, 0)]])).toBeNull();
  });
});

describe("pool", () => {
  it("meets the surface exactly where the curve crosses it", () => {
    const pts = [pt(0, 10), pt(2, -10)];
    const x = xOf({ from: 0, to: 2 * DAY });
    const y = (v: number) => 100 - v;
    expect(trail(pts, x, y)).toBe(`M0.0 90.0L${VIEW_W}.0 110.0`);
    expect(pool(pts, x, y, "up")).toBe("M0.0 100.0L0.0 90.0L500.0 100.0L1000.0 100.0L1000.0 100.0Z");
    expect(pool(pts, x, y, "down")).toBe("M0.0 100.0L0.0 100.0L500.0 100.0L1000.0 110.0L1000.0 100.0Z");
    expect(pool([pt(0, 1)], x, y, "up")).toBe("");
  });
});

describe("spread", () => {
  it("moves labels apart in their order, keeps them above the bottom, and answers in the order given", () => {
    expect(
      spread(
        [
          { y: 100, h: 20 },
          { y: 95, h: 20 },
          { y: 300, h: 20 },
        ],
        290,
      ),
    ).toEqual([115, 95, 280]);
  });
});

describe("monthlyReturns", () => {
  const start = Date.UTC(2026, 0, 30) / 1000;

  it("measures a month from the last close before it", () => {
    const months = monthlyReturns(series([100, 110, 121, 132], start), 6);
    expect(months.map((m) => [m.month, Math.round(m.ret)])).toEqual([
      [0, 10],
      [1, 20],
    ]);
    expect(monthlyReturns(series([100, 110, 121], start), 1).map((m) => m.month)).toEqual([1]);
  });

  it("counts the first day of a series, also on the first of a month", () => {
    const first = Date.UTC(2026, 1, 1) / 1000;
    expect(monthlyReturns(series([105], first), 6).map((m) => [m.month, Math.round(m.ret)])).toEqual([[1, 5]]);
  });

  it("starts afresh at a re-funding, inside a month or between two", () => {
    const wiped = [100, 1, 100, 120];
    expect(monthlyReturns(series(wiped, start, [start + 2 * DAY]), 6).map((m) => Math.round(m.ret))).toEqual([-99, 20]);
    const inside = Date.UTC(2026, 0, 10) / 1000;
    expect(monthlyReturns(series(wiped, inside, [inside + 2 * DAY]), 6).map((m) => Math.round(m.ret))).toEqual([20]);
  });
});

describe("periodAt", () => {
  it("gives a switch to the later config, and -1 outside every period", () => {
    const period = (start: number, end: number) => ({ start, end, template_name: "a", startsInside: false, run: { template_name: "a", since: start, until: null } });
    const periods = [period(10, 20), period(20, 30)];
    expect([periodAt(periods, 15), periodAt(periods, 20), periodAt(periods, 5)]).toEqual([0, 1, -1]);
  });
});

describe("dailyOf", () => {
  const point = (d: number, return_pct: number, realized_usdt?: number) => ({ ts: d * DAY, return_pct, realized_usdt });

  it("is each day's money when every day after the first has some", () => {
    expect(dailyOf([point(0, 0), point(1, 1, 5), point(2, 0, -2)])).toEqual({
      bars: [pt(1, 5), pt(2, -2)],
      money: true,
    });
  });

  it("falls back to each day's own return when a day has no money figure", () => {
    const { bars, money } = dailyOf([point(0, 0), point(1, 10, 5), point(2, 21), point(3, -100), point(4, -100)]);
    expect(money).toBe(false);
    expect(bars.map((b) => Math.round(b.v))).toEqual([10, 10, -100, 0]);
  });
});

describe("periodUnder", () => {
  it("reads the first config left of where the data begins", () => {
    const points = Array.from({ length: 8 }, (_, i) => ({ ts: (93 + i) * DAY, index: 1 }));
    const switches = [
      { ts: 92 * DAY, template_name: "a" },
      { ts: 97 * DAY, template_name: "b" },
    ];
    const win = selectWindow({ points, config_switches: switches }, 1);
    if (win.kind !== "ok") throw new Error(win.kind);
    expect([periodUnder(win, 0.1), periodUnder(win, 1), periodUnder(win, null)]).toEqual([0, 1, 1]);
  });
});
