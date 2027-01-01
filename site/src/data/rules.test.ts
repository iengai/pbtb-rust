import { expect, test } from "vitest";
import type { BotOverview, SpikeRules } from "../api/types";
import { compareRules, peersOf, rulesOf } from "./rules";

const config = (spike: Record<string, unknown> = {}, over: Partial<SpikeRules> = {}): SpikeRules => ({
  side: "short",
  spike: { rise: 0.5, window_seconds: 60, check_seconds: 1, ...spike },
  exit: { stop_loss: 2 },
  ladder: { initial: { quote: 10 }, max_legs: 1 },
  symbols: {},
  risk: { max_positions: 2 },
  market_gates: null,
  universe: {},
  ...over,
});
const ids = (c: SpikeRules) => rulesOf(c).map((r) => (r.id === "other" ? r.field : r.id));

test("only what the config switches on is a rule", () => {
  expect(ids(config())).toEqual(["trigger", "watch", "stop", "size"]);
  expect(ids(config({ copy_trading_only: false, min_change_24h: null, max_runup: { days: 1, limit: 2 } }))).toEqual([
    "trigger",
    "watch",
    "runup",
    "stop",
    "size",
  ]);
  expect(ids(config({}, { exit: null }))).toEqual(["trigger", "watch", "size"]);
});

test("a field without words is listed by its name, wherever it stands", () => {
  const guard = { max_index_discount: 0.5, new_a: 1 };
  expect(ids(config({ squeeze_guard: guard, new_b: 0.5 }, { exit: { trailing: { threshold: 1 }, timed: [] } }))).toEqual([
    "trigger",
    "watch",
    "squeeze",
    "squeeze_guard.new_a",
    "new_b",
    "trailing",
    "size",
  ]);
});

test("a zero that switches a field off is no rule", () => {
  expect(ids(config({ loss_cooldown_hours: 0 }, { universe: { min_age_days: 0 } }))).toEqual(ids(config()));
});

test("no block that decides a trade is left out", () => {
  const nested = {
    max_runup: { days: 1, limit: 1, new_a: 1 },
    squeeze_guard: { max_index_discount: 0.5, release: { min_funding: 0, max_wait_hours: 1, new_b: 1 } },
  };
  const c = config(nested, {
    exit: { scale_out: { step: 0.5, parts: 1, new_c: 1 } },
    risk: { max_positions: 2, max_symbol_loss: 1, max_total_exposure: 1, max_symbol_exposure: 1, new_d: 1 },
    universe: { min_age_days: 9, include: ["B", "A"], exclude: ["C"] },
    market_gates: [{ new_e: 1 }],
    ladder: { initial: { quote: 10 }, max_legs: 2, legs: [{ distance: 1 }] },
    symbols: { A: { take_profit: 1 } },
  });
  expect(ids(c)).toEqual([
    ...["trigger", "watch", "runup", "max_runup.new_a", "squeeze", "squeeze_guard.release.new_b"],
    ...["onlyCoins", "notCoins", "universe.min_age_days", "market_gates"],
    ...["scaleOut", "scale_out.new_c", "maxLoss", "size", "ladder.max_legs", "ladder.legs", "A"],
    ...["maxTotal", "maxSymbol", "risk.new_d"],
  ]);
  expect(rulesOf(c).find((r) => r.id === "onlyCoins")?.value).toEqual(["A", "B"]);
});

test("a rule differs when another bot lacks it or sets it otherwise", () => {
  const plain = rulesOf(config());
  const floor = rulesOf(config({ min_turnover_14d: 5 }));
  const differing = (c: ReturnType<typeof compareRules>) => c.rules.filter((r) => r.differs).map((r) => r.rule.id);

  expect(differing(compareRules(floor, [plain, plain]))).toEqual(["turnover"]);
  expect(differing(compareRules(floor, [rulesOf(config({ min_turnover_14d: 6 }))]))).toEqual(["turnover"]);
  expect(differing(compareRules(floor, [floor]))).toEqual([]);
  expect(differing(compareRules(floor, []))).toEqual([]);
});

test("a rule is a bot's own where most of the others are unlike it", () => {
  const plain = rulesOf(config());
  const floor = rulesOf(config({ min_turnover_14d: 5 }));
  const own = (c: ReturnType<typeof compareRules>) => c.rules.filter((r) => r.own).map((r) => r.rule.id);
  expect(own(compareRules(floor, [plain, plain, floor]))).toEqual(["turnover"]);
  expect(own(compareRules(floor, [plain, floor, floor]))).toEqual([]);
  expect(own(compareRules(floor, []))).toEqual([]);
});

test("a rule is missing only where most of the others have it", () => {
  const plain = rulesOf(config());
  const floor = rulesOf(config({ min_turnover_14d: 5 }));
  expect(compareRules(plain, [floor, floor, plain]).missing.map((r) => r.id)).toEqual(["turnover"]);
  expect(compareRules(plain, [floor, plain]).missing).toEqual([]);
  expect(compareRules(plain, []).missing).toEqual([]);
});

test("a bot is compared with the switched-on bots of its strategy and side", () => {
  const bot = (bot_id: string, rules: SpikeRules | null, enabled = true) =>
    ({ bot_id, enabled, phase: enabled ? "running" : "stopped", config: { rules } }) as unknown as BotOverview;
  const all = [
    bot("me", config()),
    bot("like", config()),
    bot("off", config(), false),
    bot("long", config({}, { side: "long" })),
    bot("grid", null),
  ];
  expect(peersOf(all[0]!, all).map((b) => b.bot_id)).toEqual(["like"]);
});
