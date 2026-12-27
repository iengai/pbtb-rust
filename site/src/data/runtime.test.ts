import { describe, expect, it } from "vitest";
import { messages } from "../i18n/messages";
import { isPbtbEngine, runtimeLabel } from "./runtime";

const en = messages.en.bots.engine;
const zh = messages.zh.bots.engine;

describe("runtimeLabel", () => {
  it("names the passivbot build from the bot's runtime", () => {
    expect(runtimeLabel(en, "py")).toBe("passivbot (Python)");
    expect(runtimeLabel(zh, "py", null)).toBe("passivbot（Python 版）");
  });

  it("shows a passivbot config's engine line", () => {
    expect(runtimeLabel(en, "rs", "v9")).toBe("passivbot v9 (Rust)");
    expect(runtimeLabel(zh, "rs", "v9")).toBe("passivbot v9（Rust 版）");
  });

  it("names the self-built engine whatever the stored runtime", () => {
    expect(runtimeLabel(zh, "py", "pbtb1")).toBe("自研引擎 pbtb1");
    expect(runtimeLabel(zh, "rs", "pbtb1")).toBe("自研引擎 pbtb1");
  });

  it("recognises only pbtb lines as the self-built engine", () => {
    expect(isPbtbEngine("pbtb1")).toBe(true);
    expect(isPbtbEngine("v8")).toBe(false);
    expect(isPbtbEngine(undefined)).toBe(false);
  });
});
