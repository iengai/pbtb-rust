import { describe, expect, it } from "vitest";
import { currentSince, runDays, selectWindow } from "./returnCurve";
import { periodUnder } from "./water";

const DAY = 86400;
const days = (from: number, to: number) =>
  Array.from({ length: to - from + 1 }, (_, i) => ({ ts: (from + i) * DAY, index: 1 + i / 100 }));

describe("selectWindow", () => {
  it("ends at the series' own last point by default", () => {
    const win = selectWindow({ points: days(0, 100) }, 0);
    expect(win.kind === "ok" && [win.view[0]!.ts, win.view.at(-1)!.ts]).toEqual([70 * DAY, 100 * DAY]);
  });

  it("measures back from a shared end, so a bot that stopped earlier shows only what falls inside", () => {
    const win = selectWindow({ points: days(0, 80) }, 0, 100 * DAY);
    expect(win.kind === "ok" && [win.view[0]!.ts, win.view.at(-1)!.ts]).toEqual([70 * DAY, 80 * DAY]);
  });

  it("has nothing to show for a bot that stopped before the shared window", () => {
    expect(selectWindow({ points: days(0, 50) }, 0, 100 * DAY)).toEqual({ kind: "empty", reason: "noData" });
  });

  it("spans the whole preset and says when the data begins, for a history shorter than it", () => {
    const at = (range: number) => {
      const win = selectWindow({ points: days(93, 100) }, range);
      return win.kind === "ok" && [win.axis.from / DAY, win.axis.to / DAY, win.since! / DAY];
    };
    expect(at(0)).toEqual([70, 100, 93]);
    expect(at(1)).toEqual([10, 100, 93]);
  });

  it("begins at the re-funding inside the window", () => {
    const win = selectWindow({ points: days(0, 200), capital_resets: [150 * DAY] }, 1);
    expect(win.kind === "ok" && [win.stats.label.kind, win.axis.from / DAY, win.since! / DAY]).toEqual([
      "sinceRefunding",
      110,
      150,
    ]);
  });

  it("reports no late start for a history that fills the window", () => {
    const win = selectWindow({ points: days(0, 400) }, 1);
    expect(win.kind === "ok" && win.since).toBeNull();
  });

  const traded = (day: number, return_pct: number, realized_usdt: number) => ({
    ts: day * DAY,
    index: 100 + return_pct,
    return_pct,
    realized_usdt,
  });

  it("draws a history of one day from the account's opening", () => {
    for (const end of [undefined, 100 * DAY]) {
      const win = selectWindow({ points: [traded(100, 2, 9)] }, 1, end);
      if (win.kind !== "ok") throw new Error(win.reason);
      expect(win.view.map((p) => [p.ts / DAY, Math.round(p.return_pct)])).toEqual([
        [99, 0],
        [100, 2],
      ]);
      expect([win.stats.days, win.stats.pnl, win.since! / DAY]).toEqual([1, 9, 100]);
    }
  });

  it("reads a config chosen before the first day traded as the opening one, not a switch", () => {
    const config_switches = [{ ts: 99 * DAY + 3600, template_name: "a" }];
    const win = selectWindow({ points: [traded(100, 2, 9)], config_switches }, 1);
    if (win.kind !== "ok") throw new Error(win.reason);
    expect(win.switches).toEqual([]);
    expect(win.periods).toEqual([{ start: 99 * DAY, end: 100 * DAY, template_name: "a", startsInside: false, run: { template_name: "a", since: 99 * DAY + 3600, until: null } }]);
  });

  it("leaves the opening out of a window that starts after it", () => {
    const points = Array.from({ length: 100 }, (_, i) => traded(i + 1, i + 1, 1));
    const win = selectWindow({ points }, 0);
    expect(win.kind === "ok" && [win.view[0]!.ts / DAY, win.stats.days, win.since]).toEqual([70, 31, null]);
  });

  it("does not measure a re-funded first day from the money it replaced", () => {
    const points = [traded(100, 0, 5)];
    expect(selectWindow({ points, capital_resets: [100 * DAY] }, 1)).toMatchObject({ reason: "resetAfterWindow" });
  });

  it("counts what the new capital made on the day of the re-funding", () => {
    const points = [traded(99, -80, -9), traded(100, 3, 3), traded(101, 5, 2)];
    const win = selectWindow({ points, capital_resets: [100 * DAY] }, 1);
    if (win.kind !== "ok") throw new Error(win.reason);
    expect([Math.round(win.stats.ret), win.stats.pnl, win.stats.days, win.since! / DAY]).toEqual([5, 5, 2, 100]);
  });

  it("ends an earlier account's curve where the running one opens, each on its own base", () => {
    const config_switches = [{ ts: 85 * DAY, template_name: "a" }];
    const earlier_accounts = [{ points: [traded(90, 1, 1), traded(95, 4, 3), traded(99, 7, 1), traded(100, 5, 1)] }];
    const win = selectWindow({ points: [traded(100, 2, 9), traded(101, 3, 1)], earlier_accounts, config_switches }, 0);
    if (win.kind !== "ok") throw new Error(win.reason);
    // Day 100 is the closed account's last and the running one's first: 5% stands at the opening, day 99.
    expect(win.earlier.map((v) => v.map((p) => [p.ts / DAY, Math.round(p.return_pct)]))).toEqual([
      [
        [89, 0],
        [90, 1],
        [95, 4],
        [99, 5],
      ],
    ]);
    expect([win.view[0]!.ts / DAY, win.stats.pnl, Math.round(win.stats.ret)]).toEqual([99, 10, 3]);
    expect([periodUnder(win, 0.1), periodUnder(win, 1)]).toEqual([-1, 0]);
  });

  it("shows no earlier account in a window that opens inside the running one's history", () => {
    const points = Array.from({ length: 60 }, (_, i) => traded(41 + i, i, 1));
    const win = selectWindow({ points, earlier_accounts: [{ points: [traded(38, 1, 1), traded(39, 2, 1)] }] }, 0);
    expect(win.kind === "ok" && win.earlier).toEqual([]);
  });
});

describe("config runs", () => {
  const points = Array.from({ length: 200 }, (_, i) => ({ ts: i * DAY, index: 100 + i }));
  const config_switches = [
    { ts: 20 * DAY, template_name: "a" },
    { ts: 60 * DAY, template_name: "a" },
    { ts: 180 * DAY, template_name: "b" },
  ];

  it("count the whole run whatever window is shown, and a config chosen again is one run", () => {
    for (const range of [0, 1, 2]) {
      const win = selectWindow({ points, config_switches }, range);
      if (win.kind !== "ok") throw new Error(win.reason);
      expect(win.periods.map((p) => [p.template_name, runDays(p.run, 199.5 * DAY)])).toEqual([["a", 160], ["b", 19]]);
    }
  });

  it("have no length without an end", () => {
    expect(runDays({ since: 5, until: null }, null)).toBeNull();
    expect(runDays({ since: 5, until: null }, 4)).toBeNull();
  });

  it("date the current config by the record, or by its save when the series is older", () => {
    const series = { config_switches, generated_at: 199 * DAY };
    expect(currentSince(series, { template_name: "b", updated_at: 190 * DAY })).toBe(180 * DAY);
    expect(currentSince(series, { template_name: "c", updated_at: 200 * DAY })).toBe(200 * DAY);
    expect(currentSince(series, { template_name: "c", updated_at: 190 * DAY })).toBeNull();
    expect(currentSince(null, { template_name: "c", updated_at: 190 * DAY })).toBeNull();
  });
});
