import type { Phase } from "../api/types";

export type Status = "running" | "starting" | "stopping" | "alarm" | "leaving" | "off" | "unknown";

// A bot's state in one word, from what was asked for (`enabled`) and what its
// task last reported (`phase`). `alarm` is a bot that should be running and is
// not; `leaving` one that runs while set to off, so nothing would bring it back
// after its task ends. No phase means no task was ever seen: nothing is wrong yet with a bot
// that is new.
export function statusOf(bot: { enabled: boolean; phase: Phase | null }): Status {
  if (bot.phase === "stopped") return bot.enabled ? "alarm" : "off";
  if (bot.phase === "running" && !bot.enabled) return "leaving";
  if (bot.phase) return bot.phase;
  return bot.enabled ? "unknown" : "off";
}
