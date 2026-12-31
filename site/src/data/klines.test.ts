import { describe, expect, it } from "vitest";
import { type Candle, decimalsOf, mergeCandles, missing } from "./klines";

const c = (start_ms: number, close = 1): Candle => ({ start_ms, open: 1, high: 1, low: 1, close, volume: 0, turnover: 0 });

describe("mergeCandles", () => {
  it("replaces the moving candle and adds the new one", () => {
    expect(mergeCandles([c(1), c(2)], [c(2, 5), c(3)])).toEqual([c(1), c(2, 5), c(3)]);
  });
  it("puts an older page in front", () => {
    expect(mergeCandles([c(3), c(4)], [c(1), c(2)])).toEqual([c(1), c(2), c(3), c(4)]);
  });
  it("keeps what it has when nothing came", () => {
    expect(mergeCandles([c(1)], [])).toEqual([c(1)]);
  });
});

describe("missing", () => {
  it("counts the moving candle and those opened since", () => {
    expect(missing(0, "1", 59_000)).toBe(1);
    expect(missing(0, "1", 180_000)).toBe(4);
    expect(missing(60_000, "1", 0)).toBe(1);
  });
});

describe("decimalsOf", () => {
  it("takes the finest price", () => {
    expect(decimalsOf([c(1, 0.1348), c(2, 0.13)])).toBe(4);
    expect(decimalsOf([c(1, 1.25e-7)])).toBe(9);
    expect(decimalsOf([c(1, 87000)])).toBe(0);
  });
});
