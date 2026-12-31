import { describe, expect, it } from "vitest";
import { fmtBig } from "./paperFormat";

describe("fmtBig", () => {
  it("counts in the reader's own units", () => {
    expect(fmtBig(123_456_789, "zh")).toBe("1.23亿");
    expect(fmtBig(45_678, "zh")).toBe("4.57万");
    expect(fmtBig(123_456_789, "en")).toBe("123.46M");
    expect(fmtBig(12.5, "en")).toBe("12.5");
  });
});
