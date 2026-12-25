import { describe, expect, it } from "vitest";
import { heldSides } from "./exposure";

const NOW = 1_800_000_000;
const read = (long: number, short: number, age = 60) => heldSides({ ts: NOW - age, long, short }, NOW * 1000);

describe("heldSides", () => {
  it("names each side held, and only those", () => {
    expect(read(1.254, 0)).toEqual([{ side: "long", times: "1.25" }]);
    expect(read(1.5, 0.25)).toEqual([
      { side: "long", times: "1.50" },
      { side: "short", times: "0.25" },
    ]);
  });

  it("tells a tiny position from none", () => {
    expect(read(0, 0.004)).toEqual([{ side: "short", times: "<0.01" }]);
    expect(read(0, 0)).toBe("flat");
  });

  it("does not know what was never read or was read too long ago", () => {
    expect(heldSides(null, NOW * 1000)).toBeNull();
    expect(heldSides(undefined, NOW * 1000)).toBeNull();
    expect(read(1, 0, 16 * 60)).toBeNull();
  });
});
