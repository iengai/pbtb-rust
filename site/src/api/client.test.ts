import { afterEach, describe, expect, it, vi } from "vitest";
vi.mock("../auth/oauth", () => ({ API_URL: "https://api.test/" }));
import { api, setAuthHandlers, writing } from "./client";

afterEach(() => vi.unstubAllGlobals());

describe("writing", () => {
  it("covers a change from the wait for its token to its answer, also a failed one", async () => {
    let grant = (_: string) => {};
    setAuthHandlers({ token: () => new Promise((r) => (grant = r)), refuse: () => {} });
    vi.stubGlobal("fetch", () => Promise.reject(new Error("offline")));
    const start = api.startBot("b");
    expect(writing()).toBe(true);
    grant("t");
    await expect(start).rejects.toThrow();
    expect(writing()).toBe(false);
  });
  it("leaves reads out", async () => {
    setAuthHandlers({ token: async () => "t", refuse: () => {} });
    vi.stubGlobal("fetch", async () => new Response("{}"));
    const read = api.listBots();
    expect(writing()).toBe(false);
    await read;
  });
});
