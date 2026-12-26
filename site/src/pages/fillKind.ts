import type { PaperFill } from "../api/types";
import { coinOf } from "./paperFormat";

/** What a row of the history is: what a fill did to its position, or a funding settlement, across passivbot's order types and the self-built engine's reasons. */
export type FillKind =
  | "first"
  | "add"
  | "takeProfit"
  | "stopLoss"
  | "trailing"
  | "unstuck"
  | "reduce"
  | "panic"
  | "timed"
  | "signal"
  | "risk"
  | "liquidation"
  | "funding"
  | "close";

// The engine's `Reason` (engine-core `domain/order.rs`).
const ENGINE: Record<string, FillKind> = {
  entry: "first",
  add: "add",
  take_profit: "takeProfit",
  stop_loss: "stopLoss",
  trailing_exit: "trailing",
  signal_exit: "signal",
  time_exit: "timed",
  risk_close: "risk",
};

// The reasons the `rs` and `pbtb1` paper accounts share.
const PAPER: Record<string, FillKind> = { funding: "funding", liquidation: "liquidation" };

// passivbot's `OrderType`, by the part before the size variant and the side.
const PASSIVBOT: [prefix: string, kind: FillKind][] = [
  ["entry_initial_", "first"],
  ["entry_grid_", "add"],
  ["entry_trailing_", "add"],
  ["close_grid_", "takeProfit"],
  ["close_trailing_", "trailing"],
  ["close_unstuck_", "unstuck"],
  ["close_auto_reduce_", "reduce"],
  ["close_panic_", "panic"],
];

/** The kind a fill's `reason` names; null where it names none the page has a word for. */
export function fillKind({ reason, pnl }: Pick<PaperFill, "reason" | "pnl">): FillKind | null {
  if (Object.hasOwn(PAPER, reason)) return PAPER[reason]!;
  const kind = Object.hasOwn(ENGINE, reason)
    ? ENGINE[reason]!
    : (PASSIVBOT.find(([prefix]) => reason.startsWith(prefix))?.[1] ?? null);
  // A profit order can still fill at a loss, and the label must not say otherwise.
  return kind === "takeProfit" && pnl != null && pnl < 0 ? "close" : kind;
}

export type FillAction = "openLong" | "closeLong" | "openShort" | "closeShort" | "buy" | "sell";

/** The order as an exchange names it, by side and position; the bare side where no position is recorded. */
export function fillAction({ side, position_side }: Pick<PaperFill, "side" | "position_side">): FillAction {
  const buy = side === "buy";
  if (position_side === "long") return buy ? "openLong" : "closeLong";
  if (position_side === "short") return buy ? "closeShort" : "openShort";
  return buy ? "buy" : "sell";
}

/** A kind as the type filter names it; `other` gathers the rows the page has no word for. */
export type KindChoice = FillKind | "other";
export type FillFilter = { coin: string | null; kind: KindChoice | null };

const choiceOf = (f: PaperFill): KindChoice => fillKind(f) ?? "other";

// The order the type filter lists them in.
const KIND_ORDER: KindChoice[] = [
  "first",
  "add",
  "takeProfit",
  "trailing",
  "signal",
  "timed",
  "close",
  "stopLoss",
  "unstuck",
  "reduce",
  "risk",
  "panic",
  "liquidation",
  "funding",
  "other",
];

/** The coins and kinds the history holds: a filter offers no choice that finds nothing. */
export function filterChoices(fills: PaperFill[]): { coins: string[]; kinds: KindChoice[] } {
  const kinds = new Set(fills.map(choiceOf));
  return {
    coins: [...new Set(fills.map((f) => coinOf(f.symbol)))].sort(),
    kinds: KIND_ORDER.filter((k) => kinds.has(k)),
  };
}

/** The history without its funding settlements. */
export const withoutFunding = (fills: PaperFill[]) => fills.filter((f) => fillKind(f) !== "funding");

/** The rows both filters keep, in the order given. */
export function filterFills(fills: PaperFill[], { coin, kind }: FillFilter): PaperFill[] {
  return fills.filter((f) => (coin == null || coinOf(f.symbol) === coin) && (kind == null || choiceOf(f) === kind));
}
