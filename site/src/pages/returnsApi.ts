import { api, ApiError } from "../api/client";
import type { LiveFills, PaperAccount, PaperFills } from "../api/types";
import type { BotReturnSeries } from "../chart/returnCurve";

// A bot's return series, or null when the collector has not written one yet:
// the API answers 404 for that, which to a page is "no data", not an error.
export async function loadReturns(botId: string): Promise<BotReturnSeries | null> {
  try {
    return await api.botReturns(botId);
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return null;
    throw e;
  }
}

// A paper bot's simulated trades, or null for a bot on a real key: the API
// refuses that one with 409, which to a page that asked before it knew the
// bot's kind is "nothing to list", not an error.
export async function loadPaperFills(botId: string): Promise<PaperFills | null> {
  try {
    return await api.paperFills(botId);
  } catch (e) {
    if (e instanceof ApiError && e.status === 409 && e.body.error === "not_paper") return null;
    throw e;
  }
}

// A real account's trades, or null where there is no list to show: a paper bot
// (409), a bot not found, which the page already says from the bot itself, or
// an API that keeps none (501).
export async function loadLiveFills(botId: string): Promise<LiveFills | null> {
  try {
    return await api.liveFills(botId);
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501 || (e.status === 409 && e.body.error === "paper")))
      return null;
    throw e;
  }
}

// A paper bot's account, or null when there is none to show: a bot on a real
// key (409), one that has never run, or one not found, which the page already
// says from the bot itself.
export async function loadPaperAccount(botId: string): Promise<PaperAccount | null> {
  try {
    return (await api.paperAccount(botId)).account;
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || (e.status === 409 && e.body.error === "not_paper"))) return null;
    throw e;
  }
}

// A real bot's account, out of the one answer the API gives for all of the
// caller's bots; null when it holds none of this bot.
export async function loadRealAccount(botId: string): Promise<PaperAccount | null> {
  return (await api.accounts()).accounts.find((a) => a.bot_id === botId)?.account ?? null;
}
