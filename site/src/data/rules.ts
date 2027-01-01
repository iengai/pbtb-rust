import type { BotOverview, SpikeRules } from "../api/types";
import { statusOf } from "./status";

/** One thing a spike strategy's config decides: which it is (`id`) and the config's figures for it. */
export type Rule =
  | { id: "trigger"; value: { rise: number; window_seconds: number; delay_seconds: number } }
  | { id: "watch"; value: { check_seconds: number; minute_lows_above: number | null } }
  | { id: "onlyCoins" | "notCoins"; value: string[] }
  | { id: "maxTotal" | "maxSymbol" | "maxLoss"; value: number }
  | { id: "change24h" | "belowAth" | "turnover" | "oiRise4h" | "cooldown" | "takeProfit" | "stop" | "hold"; value: number }
  | { id: "circulating"; value: { above: number; diluted: boolean } }
  | { id: "runup"; value: { days: number; limit: number } }
  | { id: "squeeze"; value: SqueezeGuard }
  | { id: "release"; value: Release }
  | { id: "copyOnly" | "cryptoOnly"; value: true }
  | { id: "scaleOut"; value: { step: number; parts: number; readd: number | null; rest_all: boolean } }
  | { id: "size"; value: { initial: Sizing | null; max_positions: number | null } }
  /** A field the console has no words for, by its name in the config. */
  | { id: "other"; field: string; filters: boolean; value: unknown };

export type RuleId = Rule["id"];
export type Release = { min_funding: number; max_wait_hours: number };
export type Sizing = { balance_fraction?: number; equity_fraction?: number; quote?: number };
export type SqueezeGuard = {
  max_index_discount: number;
  index: "before_minute" | "snapshot";
  min_oi_rise_30m: number | null;
};

type Block = Record<string, unknown>;

// The fields of each block that have words; any other is listed as `other`.
const SPIKE_READ = [
  ...["rise", "window_seconds", "delay_seconds", "check_seconds", "minute_lows_above", "min_change_24h"],
  ...["min_below_ath", "max_runup", "min_circulating_ratio", "circulating", "min_turnover_14d", "squeeze_guard"],
  ...["max_oi_rise_240m", "copy_trading_only", "crypto_only", "loss_cooldown_hours"],
];
const RUNUP_READ = ["days", "limit"];
const GUARD_READ = ["max_index_discount", "index", "min_oi_rise_30m", "release"];
const RELEASE_READ = ["min_funding", "max_wait_hours"];
const SCALE_READ = ["step", "parts", "readd", "rest_all"];
const EXIT_READ = ["take_profit", "scale_out", "stop_loss", "max_hold_hours"];
const UNIVERSE_READ = ["include", "exclude"];
const LADDER_READ = ["initial", "max_legs"];
const RISK_READ = ["max_positions", "max_total_exposure", "max_symbol_exposure", "max_symbol_loss"];

const num = (v: unknown): number | null => (typeof v === "number" ? v : null);
const block = (v: unknown): Block | null => (v && typeof v === "object" && !Array.isArray(v) ? (v as Block) : null);
const names = (v: unknown): string[] | null => (Array.isArray(v) ? v.map(String).sort() : null);
const isOff = (v: unknown) => v == null || v === false || (Array.isArray(v) && v.length === 0);

/** The rules in the order a reader goes through them: when it opens, what it skips, how it closes, how much. */
export function rulesOf(config: SpikeRules): Rule[] {
  const { spike } = config;
  const exit = config.exit ?? {};
  const risk = config.risk ?? {};
  const ladder = config.ladder ?? {};
  const universe = config.universe ?? {};
  const out: Rule[] = [];
  const number = (id: Extract<Rule, { value: number }>["id"], v: unknown) => {
    const value = num(v);
    // A pause of no time is none; a limit of zero is a limit.
    if (value != null && !(id === "cooldown" && value === 0)) out.push({ id, value });
  };
  const others = (filters: boolean, fields: Block, read: string[], prefix = "") => {
    for (const [field, value] of Object.entries(fields)) {
      if (!read.includes(field) && !isOff(value)) out.push({ id: "other", field: prefix + field, filters, value });
    }
  };

  out.push({
    id: "trigger",
    value: {
      rise: num(spike.rise) ?? 0,
      window_seconds: num(spike.window_seconds) ?? 0,
      delay_seconds: num(spike.delay_seconds) ?? 0,
    },
  });
  out.push({ id: "watch", value: { check_seconds: num(spike.check_seconds) ?? 0, minute_lows_above: num(spike.minute_lows_above) } });
  number("change24h", spike.min_change_24h);
  number("belowAth", spike.min_below_ath);
  const runup = block(spike.max_runup);
  if (runup) {
    out.push({ id: "runup", value: { days: num(runup.days) ?? 0, limit: num(runup.limit) ?? 0 } });
    others(true, runup, RUNUP_READ, "max_runup.");
  }
  const above = num(spike.min_circulating_ratio);
  if (above != null) out.push({ id: "circulating", value: { above, diluted: spike.circulating === "circ_fd" } });
  number("turnover", spike.min_turnover_14d);
  const guard = block(spike.squeeze_guard);
  if (guard) {
    const release = block(guard.release);
    out.push({
      id: "squeeze",
      value: {
        max_index_discount: num(guard.max_index_discount) ?? 0,
        index: guard.index === "snapshot" ? "snapshot" : "before_minute",
        min_oi_rise_30m: num(guard.min_oi_rise_30m),
      },
    });
    others(true, guard, GUARD_READ, "squeeze_guard.");
    if (release) {
      out.push({
        id: "release",
        value: { min_funding: num(release.min_funding) ?? 0, max_wait_hours: num(release.max_wait_hours) ?? 0 },
      });
      others(true, release, RELEASE_READ, "squeeze_guard.release.");
    }
  }
  number("oiRise4h", spike.max_oi_rise_240m);
  others(true, spike, SPIKE_READ);
  if (spike.copy_trading_only === true) out.push({ id: "copyOnly", value: true });
  if (spike.crypto_only === true) out.push({ id: "cryptoOnly", value: true });
  const only = names(universe.include);
  if (only) out.push({ id: "onlyCoins", value: only });
  const not = names(universe.exclude);
  if (not?.length) out.push({ id: "notCoins", value: not });
  // The engine takes no minimum age but 0 beside a spike.
  others(true, { ...universe, min_age_days: universe.min_age_days || null }, UNIVERSE_READ, "universe.");
  if (!isOff(config.market_gates)) out.push({ id: "other", field: "market_gates", filters: true, value: config.market_gates });
  number("cooldown", spike.loss_cooldown_hours);

  number("takeProfit", exit.take_profit);
  const scale = block(exit.scale_out);
  if (scale) {
    out.push({
      id: "scaleOut",
      value: { step: num(scale.step) ?? 0, parts: num(scale.parts) ?? 0, readd: num(scale.readd), rest_all: scale.rest_all === true },
    });
    others(false, scale, SCALE_READ, "scale_out.");
  }
  number("stop", exit.stop_loss);
  number("hold", exit.max_hold_hours);
  others(false, exit, EXIT_READ);
  number("maxLoss", risk.max_symbol_loss);
  out.push({ id: "size", value: { initial: block(ladder.initial), max_positions: num(risk.max_positions) } });
  // One leg is the opening order alone.
  const legs = num(ladder.max_legs);
  if (legs != null && legs > 1) out.push({ id: "other", field: "ladder.max_legs", filters: false, value: legs });
  others(false, ladder, LADDER_READ, "ladder.");
  for (const [symbol, value] of Object.entries(config.symbols ?? {})) out.push({ id: "other", field: symbol, filters: false, value });
  number("maxTotal", risk.max_total_exposure);
  number("maxSymbol", risk.max_symbol_exposure);
  others(false, risk, RISK_READ, "risk.");
  return out;
}

// What can keep a jump from being opened, in the order every bot's list has them, in use or not.
const FILTERS = [
  ...["change24h", "belowAth", "runup", "circulating", "turnover", "copyOnly", "cryptoOnly"],
  ...["onlyCoins", "notCoins", "squeeze", "release", "oiRise4h", "cooldown"],
] as Exclude<RuleId, "other">[];

// The settings as read from the opening on; `other` is last.
const SETTINGS: RuleId[] = [
  ...(["trigger", "watch", "size", "takeProfit", "scaleOut"] as const),
  ...(["stop", "hold", "maxLoss", "maxTotal", "maxSymbol", "other"] as const),
];

const isFilter = (r: Rule) => (r.id === "other" ? r.filters : FILTERS.includes(r.id));
const keyOf = (r: Rule) => (r.id === "other" ? `other:${r.field}` : r.id);

/** A line of the checklist: `rule` is null where the bot does not use it. */
export type Line = {
  key: string;
  id: RuleId;
  /** The config's name of it, where `id` is `other`. */
  field: string | null;
  rule: Rule | null;
  /** Differs, in its figures or in being used at all, from the base's, or without a base from most of the others'. */
  unlike: boolean;
  /** The base's rule, null where the base does not use it; undefined without a base. */
  before?: Rule | null;
};

/**
 * A bot's rules on the list it shares with the others of its strategy. `filters` has every one of FILTERS and
 * any further filter a bot of the group has, `settings` every setting any of them has, so both read the same, line
 * by line, for each bot that is switched on. `base` is the one to hold this bot against, where there is one.
 */
export function checklist(own: Rule[], others: Rule[][], base?: Rule[]): { filters: Line[]; settings: Line[] } {
  const maps = others.map((rules) => new Map(rules.map((r) => [keyOf(r), r])));
  const mine = new Map(own.map((r) => [keyOf(r), r]));
  const held = base && new Map(base.map((r) => [keyOf(r), r]));
  const figures = (r: Rule | undefined) => (r ? JSON.stringify(r.value) : null);
  const line = (key: string, id: RuleId, field: string | null): Line => {
    const rule = mine.get(key);
    if (held) {
      const before = held.get(key);
      return { key, id, field, rule: rule ?? null, unlike: figures(before) !== figures(rule), before: before ?? null };
    }
    const unlike = maps.filter((m) => figures(m.get(key)) !== figures(rule)).length;
    return { key, id, field, rule: rule ?? null, unlike: unlike * 2 > others.length };
  };
  // Every bot of the group finds the same rules here, whichever of them is `own`; sorted, in the same order too.
  const found = new Map([own, ...others, base ?? []].flat().map((r) => [keyOf(r), r]));
  const rest = (filters: boolean) =>
    [...found.values()]
      .filter((r) => isFilter(r) === filters && !(FILTERS as RuleId[]).includes(r.id))
      .sort((a, b) => SETTINGS.indexOf(a.id) - SETTINGS.indexOf(b.id) || (keyOf(a) < keyOf(b) ? -1 : 1))
      .map((r) => line(keyOf(r), r.id, r.id === "other" ? r.field : null));
  return { filters: [...FILTERS.map((id) => line(id, id, null)), ...rest(true)], settings: rest(false) };
}

/**
 * Whether a filter trades real money or is being tried out. A figure of its own counts as another filter, so a line in
 * use is `live` where a live bot has the same one; a line not in use says what the others do with it, null for nobody.
 */
export function stageOf(line: Line, group: { paper: boolean; rules: Rule[] }[]): "live" | "trial" | null {
  const users = group.filter((b) =>
    b.rules.some((r) => keyOf(r) === line.key && (!line.rule || JSON.stringify(r.value) === JSON.stringify(line.rule.value))),
  );
  if (users.some((b) => !b.paper)) return "live";
  return users.length > 0 ? "trial" : null;
}

/**
 * The other bots on the same strategy and side that are not switched off: whose lines a bot's list shares, and whom it
 * is compared with where it has no base.
 */
export function peersOf(
  bot: { bot_id: string; config: { rules?: SpikeRules | null } | null },
  all: BotOverview[],
): BotOverview[] {
  const side = bot.config?.rules?.side;
  return all.filter((b) => b.bot_id !== bot.bot_id && b.config?.rules?.side === side && statusOf(b) !== "off");
}
