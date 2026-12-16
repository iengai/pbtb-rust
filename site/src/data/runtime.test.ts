import { describe, expect, it } from "vitest";
import { isPbtbEngine, runtimeLabel, shortDigest } from "./runtime";

describe("runtimeLabel", () => {
  it("names the passivbot image from the bot's runtime", () => {
    expect(runtimeLabel("py")).toBe("py · passivbot");
    expect(runtimeLabel("py", null)).toBe("py · passivbot");
  });

  it("prefixes a passivbot image with its engine line", () => {
    expect(runtimeLabel("rs", "v9")).toBe("v9 · rs · pb-runner");
    expect(runtimeLabel("py", "v8")).toBe("v8 · py · passivbot");
  });

  it("names the self-built engine whatever the stored runtime", () => {
    expect(runtimeLabel("py", "pbtb1")).toBe("pbtb1 · pbtb-engine");
    expect(runtimeLabel("rs", "pbtb1")).toBe("pbtb1 · pbtb-engine");
  });

  it("recognises only pbtb lines as the self-built engine", () => {
    expect(isPbtbEngine("pbtb1")).toBe(true);
    expect(isPbtbEngine("v8")).toBe(false);
    expect(isPbtbEngine(undefined)).toBe(false);
  });
});

describe("shortDigest", () => {
  it("keeps the first 12 hex digits", () => {
    expect(shortDigest("sha256:0123456789abcdef")).toBe("0123456789ab");
    expect(shortDigest("0123456789abcdef")).toBe("0123456789ab");
    expect(shortDigest(null)).toBeNull();
  });
});
