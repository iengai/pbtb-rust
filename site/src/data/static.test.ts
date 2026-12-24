import { afterEach, describe, expect, it, vi } from "vitest";
import { exchangeLink } from "./exchange";
import { compareEngineLines, engineLine, isRetired, parseOverlay, parsePublished, staticData } from "./static";

describe("exchangeLink", () => {
  const bybitLink = (url: string | null | undefined) => exchangeLink(url, "bybit");

  it("keeps an https link on bybit.com or a subdomain of it", () => {
    const url = "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=abc";
    expect(bybitLink(url)).toBe(url);
    expect(bybitLink("https://bybit.com/x")).toBe("https://bybit.com/x");
  });

  it("drops a link with another scheme", () => {
    expect(bybitLink("javascript:alert(1)")).toBeNull();
    expect(bybitLink("http://www.bybit.com/x")).toBeNull();
    expect(bybitLink("data:text/html,<script>alert(1)</script>")).toBeNull();
  });

  it("drops a link on a host that only looks like bybit.com", () => {
    expect(bybitLink("https://evilbybit.com/x")).toBeNull();
    expect(bybitLink("https://bybit.com.example.org/x")).toBeNull();
    expect(bybitLink("https://example.org/?to=bybit.com")).toBeNull();
  });

  it("drops a missing or unparseable link", () => {
    expect(bybitLink(null)).toBeNull();
    expect(bybitLink(undefined)).toBeNull();
    expect(bybitLink("")).toBeNull();
    expect(bybitLink("www.bybit.com/x")).toBeNull();
  });

  it("holds a link to the bot's own exchange", () => {
    const vault = "https://app.hyperliquid.xyz/vaults/0x1111111111111111111111111111111111111111";
    expect(exchangeLink(vault, "hyperliquid")).toBe(vault);
    expect(exchangeLink(vault, "bybit")).toBeNull();
    expect(exchangeLink("https://www.bybit.com/x", "hyperliquid")).toBeNull();
    expect(exchangeLink("https://evilhyperliquid.xyz/x", "hyperliquid")).toBeNull();
    expect(exchangeLink("https://www.bybit.com/x", "binance")).toBeNull();
  });

  it("reads a bot without an exchange as Bybit's", () => {
    expect(exchangeLink("https://www.bybit.com/x", undefined)).toBe("https://www.bybit.com/x");
  });
});

describe("the template audience overlay", () => {
  const published = { name: "tpl-a", audience: null };
  const retired = { name: "tpl-b", audience: "operator" as const };

  it("marks a snapshot template published when the overlay names it and retired when it does not", () => {
    const overlay = parsePublished({ generated_at: 1, published: ["tpl-b"] });
    expect(isRetired(published, overlay)).toBe(true);
    expect(isRetired(retired, overlay)).toBe(false);
  });

  it("leaves every template on the snapshot's mark without an overlay", () => {
    expect(isRetired(published, null)).toBe(false);
    expect(isRetired(retired, null)).toBe(true);
  });

  it("reads a malformed overlay as none", () => {
    for (const value of [null, "x", [], {}, { published: "tpl-a" }, { published: ["tpl-a", 1] }]) {
      expect(parsePublished(value)).toBeNull();
    }
    expect(parsePublished({ published: [] })).toEqual(new Set());
  });
});

describe("the overlay's templates", () => {
  const nine = { name: "tpl-9", title: "Nine", title_zh: null, engine: "v9", exchange: "bybit" };

  it("describes each published template", () => {
    const overlay = parseOverlay({ published: ["tpl-9"], templates: [nine] });
    expect(overlay).toEqual({ published: new Set(["tpl-9"]), templates: [nine] });
  });

  it("drops an entry of another shape and reads a missing field as null", () => {
    const overlay = parseOverlay({
      published: ["tpl-9", "tpl-x"],
      templates: [{ name: "tpl-9", exchange: "bybit" }, { name: "tpl-x" }, "tpl-y", { ...nine, title: 3 }],
    });
    expect(overlay?.templates).toEqual([{ name: "tpl-9", title: null, title_zh: null, engine: null, exchange: "bybit" }]);
  });

  it("lists nothing beyond the snapshot from an overlay that describes no template", () => {
    expect(parseOverlay({ published: ["tpl-a"], templates: "x" })?.templates).toEqual([]);
    expect(parseOverlay({ templates: [nine] })).toBeNull();
  });
});

describe("engineLine", () => {
  it("reads the major line from a version or a line", () => {
    expect(engineLine("v8.1.0")).toBe("v8");
    expect(engineLine("7.12.0")).toBe("v7");
    expect(engineLine("v9")).toBe("v9");
    expect(engineLine(" V10.0.1 ")).toBe("v10");
  });

  it("reads the self-built engine's line and lists it after passivbot's", () => {
    expect(engineLine("pbtb1")).toBe("pbtb1");
    expect(["pbtb1", "v10", "v9"].sort(compareEngineLines)).toEqual(["v9", "v10", "pbtb1"]);
  });

  it("gives null with nothing to read", () => {
    for (const v of [null, undefined, "", "nine"]) expect(engineLine(v)).toBeNull();
  });
});

describe("staticData.templatesOverlay", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("reads the overlay's ids", async () => {
    vi.stubGlobal("fetch", async () => new Response(JSON.stringify({ generated_at: 1, published: ["tpl-a"] })));
    expect(await staticData.templatesOverlay()).toEqual({ published: new Set(["tpl-a"]), templates: [] });
  });

  it("gives null for a missing, failed or malformed overlay", async () => {
    for (const reply of [
      async () => new Response("not found", { status: 404 }),
      async () => {
        throw new TypeError("network down");
      },
      async () => new Response("{not json"),
    ]) {
      vi.stubGlobal("fetch", reply);
      expect(await staticData.templatesOverlay()).toBeNull();
    }
  });

  it("gives null when the edge does not answer in time", async () => {
    vi.useFakeTimers();
    vi.stubGlobal(
      "fetch",
      (_url: string, init: RequestInit) =>
        new Promise((_resolve, reject) => {
          init.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")));
        }),
    );
    const pending = staticData.templatesOverlay();
    await vi.advanceTimersByTimeAsync(3000);
    expect(await pending).toBeNull();
  });
});
