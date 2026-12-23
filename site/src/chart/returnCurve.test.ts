import { describe, expect, it } from "vitest";
import { selectWindow } from "./returnCurve";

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
});
