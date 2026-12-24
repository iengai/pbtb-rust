import { expect, test } from "vitest";
import type { BotSummary } from "../api/types";
import { liveCandidates } from "./goLive";

const bot = (bot_id: string, over: Partial<BotSummary>): BotSummary => ({
  bot_id,
  name: bot_id,
  exchange: "bybit",
  enabled: false,
  runtime: "rs",
  paper: false,
  phase: "stopped",
  created_at: 0,
  updated_at: 0,
  ...over,
});

test("stopped live bots of the exchange are usable, the ones with a task are not", () => {
  const { usable, busy } = liveCandidates(
    [
      bot("off", {}),
      bot("died", { enabled: true }),
      bot("never-run", { phase: null }),
      bot("running", { phase: "running" }),
      bot("starting", { phase: "starting" }),
      bot("stopping", { phase: "stopping" }),
      bot("paper", { paper: true }),
      bot("elsewhere", { exchange: "hyperliquid" }),
    ],
    "bybit",
  );
  expect(usable.map((b) => b.bot_id)).toEqual(["off", "died", "never-run"]);
  expect(busy.map((b) => b.bot_id)).toEqual(["running", "starting", "stopping"]);
});
