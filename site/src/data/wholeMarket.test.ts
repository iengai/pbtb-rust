import { afterEach, describe, expect, it, vi } from "vitest";
import { readWholeMarket, spotOf } from "./wholeMarket";

/** Answers by a part of the address; any other address is refused. */
const answer = (bodies: Record<string, unknown>) =>
  vi.stubGlobal("fetch", async (url: string) => {
    const hit = Object.keys(bodies).find((part) => url.includes(part));
    return hit ? new Response(JSON.stringify(bodies[hit])) : new Response("{}", { status: 400 });
  });

describe("readWholeMarket", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("adds up the exchanges that list the coin", async () => {
    answer({
      "symbols=red&": [{ current_price: 0.122, total_volume: 170 }],
      "symbol=REDUSDT&productType": { data: [{ lastPr: "0.1203", quoteVolume: "30" }] },
      "24hr?symbol=REDUSDT": { lastPrice: "0.1201", quoteVolume: "500" },
      "instId=RED-USDT": { code: "51001", data: [] },
      "contract=RED_USDT": [{ last: "0.1202", volume_24h_quote: "10" }],
    });
    expect(await readWholeMarket("REDUSDT", 0.12, 80, null)).toEqual({
      spot: 170,
      futures: 620,
      venues: [
        { name: "Bybit", turnover: 80 },
        { name: "Binance", turnover: 500 },
        { name: "Bitget", turnover: 30 },
        { name: "Gate", turnover: 10 },
      ],
    });
  });

  it("finds a coin counted by the thousand elsewhere, and OKX's volume in coins", async () => {
    answer({
      "24hr?symbol=1000PEPEUSDT": { lastPrice: "0.004", quoteVolume: "500" },
      "instId=PEPE-USDT": { data: [{ last: "0.000004", volCcy24h: "1000000" }] },
    });
    const got = await readWholeMarket("1000PEPEUSDT", 0.004, 50, null);
    expect(got.venues.map((v) => v.name)).toEqual(["Bybit", "Binance", "OKX"]);
    expect(got.futures).toBeCloseTo(554);
    expect(got.spot).toBeNull();
  });

  it("asks for the coin counted as Bybit does", async () => {
    answer({ "24hr?symbol=1000000MOGUSDT": { lastPrice: "0.2", quoteVolume: "9" } });
    expect((await readWholeMarket("1000000MOGUSDT", 0.2, 1, null)).futures).toBe(10);
  });

  it("keeps the figures of sites that were not read, and calls no part the whole", async () => {
    vi.stubGlobal("fetch", async () => new Response("", { status: 429 }));
    const before = { spot: 7, futures: 90, venues: [{ name: "Bybit", turnover: 60 }, { name: "Gate", turnover: 30 }] };
    expect(await readWholeMarket("REDUSDT", 0.12, 80, before)).toEqual({
      spot: 7,
      futures: 110,
      venues: [{ name: "Bybit", turnover: 80 }, { name: "Gate", turnover: 30 }],
    });
    expect(await readWholeMarket("REDUSDT", 0.12, 80, null)).toEqual({ spot: null, futures: null, venues: [] });
  });

  it("leaves out another coin of the same name", async () => {
    answer({ "24hr?symbol=REDUSDT": { lastPrice: "3", quoteVolume: "500" } });
    expect(await readWholeMarket("REDUSDT", 0.12, 80, null)).toEqual({ spot: null, futures: 80, venues: [{ name: "Bybit", turnover: 80 }] });
    expect(spotOf([{ current_price: 3, total_volume: 900 }, { current_price: 0.121, total_volume: 7 }], 0.12)).toBe(7);
    expect(spotOf([{ current_price: null, total_volume: 900 }], 0.12)).toBeNull();
  });
});
