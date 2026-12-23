import type { PaperFill } from "../api/types";

/** What a fill did to its position, across passivbot's order types and the self-built engine's reasons. */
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
