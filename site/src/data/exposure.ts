import type { Exposure } from "../api/types";

// Three runs of the collector's five-minute schedule: past it the collector has stopped, and
// the figure says nothing about what the bot holds now.
const STALE_S = 15 * 60;

/** The sides a bot holds, or `flat` when it holds nothing; null when that is not known. */
export function heldSides(
  e: Exposure | null | undefined,
  nowMs: number,
): "flat" | { side: "long" | "short"; times: string }[] | null {
  if (!e || nowMs / 1000 - e.ts > STALE_S) return null;
  const held = (["long", "short"] as const).filter((side) => e[side] > 0);
  if (held.length === 0) return "flat";
  // A position too small for two decimals is still one.
  return held.map((side) => ({ side, times: e[side] < 0.01 ? "<0.01" : e[side].toFixed(2) }));
}
