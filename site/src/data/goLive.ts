import type { BotSummary } from "../api/types";

/** The live bots a paper bot's strategy can move onto: `usable` have no task, `busy` have to be stopped first. */
export function liveCandidates(bots: BotSummary[], exchange: string): { usable: BotSummary[]; busy: BotSummary[] } {
  const live = bots.filter((b) => !b.paper && b.exchange === exchange);
  const idle = (b: BotSummary) => b.phase === null || b.phase === "stopped";
  return { usable: live.filter(idle), busy: live.filter((b) => !idle(b)) };
}
