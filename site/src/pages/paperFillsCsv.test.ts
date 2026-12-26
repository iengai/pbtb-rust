import { describe, expect, it } from "vitest";
import type { PaperFill } from "../api/types";
import { paperFillsCsv } from "./paperFillsCsv";

const fill = (over: Partial<PaperFill> = {}): PaperFill => ({
  ts_ms: Date.UTC(2026, 11, 15, 8, 30),
  symbol: "BTC/USDT:USDT",
  side: "sell",
  position_side: "long",
  qty: 0.01,
  price: 100000,
  fee: 0.2,
  pnl: 12.5,
  reason: "close_grid_long",
  maker: true,
  source: "rs",
  ...over,
});

describe("paperFillsCsv", () => {
  it("writes a header and one UTC row per fill", () => {
    const lines = paperFillsCsv([fill()]).trimEnd().split("\r\n");
    expect(lines[0]).toBe("time_utc,ts_ms,symbol,side,position_side,qty,price,fee,pnl,reason,maker,source,funding_rate");
    expect(lines[1]).toBe(
      `2026-12-15T08:30:00.000Z,${Date.UTC(2026, 11, 15, 8, 30)},BTC/USDT:USDT,sell,long,0.01,100000,0.2,12.5,close_grid_long,true,rs,`,
    );
  });

  it("leaves unknown values empty and quotes a field that needs it", () => {
    const row = paperFillsCsv([fill({ pnl: null, maker: null, symbol: 'A,"B"' })]).split("\r\n")[1]!;
    expect(row).toContain(',"A,""B""",');
    expect(row).toMatch(/,0\.2,,close_grid_long,,rs,$/);
  });

  it("carries a settlement's rate", () => {
    const row = paperFillsCsv([fill({ reason: "funding", side: "", funding_rate: -0.0001 })]).split("\r\n")[1]!;
    expect(row).toMatch(/,rs,-0\.0001$/);
  });
});
