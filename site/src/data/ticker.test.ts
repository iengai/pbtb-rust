import { afterEach, describe, expect, it, vi } from "vitest";
import { tickerOf } from "./ticker";

vi.mock("../api/client", () => ({ api: {}, ApiError: class extends Error {} }));
const { readCandles } = await import("./candleSource");

const row = {
  lastPrice: "0.135",
  markPrice: "0.134",
  indexPrice: "0.1345",
  price24hPcnt: "-0.35",
  highPrice24h: "0.14",
  lowPrice24h: "0.09",
  volume24h: "2000",
  turnover24h: "250.5",
  openInterest: "1000",
  openInterestValue: "134",
  bid1Price: "0.1349",
  ask1Price: "0.1351",
  fundingRate: "-0.031",
  nextFundingTime: "1798646400000",
  fundingIntervalHour: "8",
};

describe("tickerOf", () => {
  it("reads Bybit's figures", () => {
    expect(tickerOf(row)).toEqual({
      last: 0.135,
      mark: 0.134,
      index: 0.1345,
      change_24h: -0.35,
      high_24h: 0.14,
      low_24h: 0.09,
      volume_24h: 2000,
      turnover_24h: 250.5,
      open_interest: 1000,
      open_interest_value: 134,
      bid: 0.1349,
      ask: 0.1351,
      funding: { rate: -0.031, next_ms: 1_798_646_400_000, interval_hours: 8 },
    });
  });
  it("tells an absent figure from a zero", () => {
    const t = tickerOf({ ...row, bid1Price: "", openInterest: "0", fundingRate: "" });
    expect([t.bid, t.open_interest, t.funding]).toEqual([null, 0, null]);
  });
});

const answer = (list: string[][]) =>
  vi.stubGlobal("fetch", async () => new Response(JSON.stringify({ retCode: 0, retMsg: "OK", result: { list } })));

describe("readCandles", () => {
  afterEach(() => vi.unstubAllGlobals());
  it("reads a row oldest first, and one without a turnover as having none", async () => {
    answer([
      ["120000", "2", "3", "1", "2.5", "10", "25"],
      ["60000", "1", "2", "0.5", "2", "4"],
    ]);
    expect(await readCandles("local", "SOLUSDT", "1", 2)).toEqual([
      { start_ms: 60_000, open: 1, high: 2, low: 0.5, close: 2, volume: 4, turnover: null },
      { start_ms: 120_000, open: 2, high: 3, low: 1, close: 2.5, volume: 10, turnover: 25 },
    ]);
  });
});
