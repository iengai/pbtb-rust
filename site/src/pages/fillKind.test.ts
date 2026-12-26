import { describe, expect, it } from "vitest";
import type { PaperFill } from "../api/types";
import { fillAction, fillKind, filterChoices, filterFills, withoutFunding } from "./fillKind";

describe("fillKind", () => {
  it.each([
    ["entry_initial_partial_long", "first"],
    ["entry_grid_inflated_short", "add"],
    ["entry_trailing_cropped_long", "add"],
    ["close_grid_long", "takeProfit"],
    ["close_trailing_short", "trailing"],
    ["close_unstuck_long", "unstuck"],
    ["close_auto_reduce_twel_long", "reduce"],
    ["close_auto_reduce_wel_short", "reduce"],
    ["close_panic_short", "panic"],
    ["entry", "first"],
    ["add", "add"],
    ["take_profit", "takeProfit"],
    ["trailing_exit", "trailing"],
    ["signal_exit", "signal"],
    ["stop_loss", "stopLoss"],
    ["time_exit", "timed"],
    ["risk_close", "risk"],
    ["funding", "funding"],
    ["liquidation", "liquidation"],
  ])("reads %s as %s", (reason, kind) => {
    expect(fillKind({ reason, pnl: 1 })).toBe(kind);
  });

  it("does not call a losing close a take-profit", () => {
    expect(fillKind({ reason: "close_grid_long", pnl: -0.1 })).toBe("close");
    expect(fillKind({ reason: "take_profit", pnl: null })).toBe("takeProfit");
  });

  it("leaves a reason it has no word for unnamed", () => {
    for (const reason of ["unknown", "entry_ema_anchor_long", "toString", ""]) {
      expect(fillKind({ reason, pnl: 0 })).toBeNull();
    }
  });
});

describe("fillAction", () => {
  it("names the order by side and position", () => {
    expect(fillAction({ side: "buy", position_side: "long" })).toBe("openLong");
    expect(fillAction({ side: "sell", position_side: "long" })).toBe("closeLong");
    expect(fillAction({ side: "sell", position_side: "short" })).toBe("openShort");
    expect(fillAction({ side: "buy", position_side: "short" })).toBe("closeShort");
    expect(fillAction({ side: "sell", position_side: "" })).toBe("sell");
  });
});

describe("filters", () => {
  const row = (symbol: string, reason: string, pnl = 0) => ({ symbol, reason, pnl }) as PaperFill;
  const rows = [
    row("SOL/USDT:USDT", "entry_initial_normal_long"),
    row("ENAUSDT", "funding", 0.1),
    row("ENA/USDT:USDT", "funding", -0.1),
    row("ENA/USDT:USDT", "mystery"),
  ];

  it("offers only what the history holds", () => {
    expect(filterChoices(rows)).toEqual({ coins: ["ENA", "SOL"], kinds: ["first", "funding", "other"] });
  });

  it("leaves the funding out", () => {
    expect(withoutFunding(rows)).toEqual([rows[0], rows[3]]);
  });

  it("keeps the rows both filters accept", () => {
    expect(filterFills(rows, { coin: null, kind: null })).toHaveLength(4);
    expect(filterFills(rows, { coin: "ENA", kind: null })).toHaveLength(3);
    expect(filterFills(rows, { coin: "ENA", kind: "funding" })).toEqual([rows[1], rows[2]]);
    expect(filterFills(rows, { coin: "SOL", kind: "funding" })).toEqual([]);
    expect(filterFills(rows, { coin: null, kind: "other" })).toEqual([rows[3]]);
  });
});
