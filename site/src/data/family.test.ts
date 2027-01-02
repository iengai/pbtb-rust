import { expect, test } from "vitest";
import type { Fork, SpikeRules, TemplateListing, TemplateRecord } from "../api/types";
import { baseOf, changed, changedLines, familiesOf, familyOf, marksOf, recordsOf, unlisted } from "./family";
import { checklist, rulesOf } from "./rules";

const rules = (spike: Record<string, unknown> = {}): SpikeRules => ({
  ...{ side: "short", spike: { rise: 0.5, ...spike }, exit: null, ladder: null },
  ...{ symbols: null, risk: null, market_gates: null, universe: null },
});
const tpl = (name: string, from?: [string, Fork["kind"]], spike = {}, over: Partial<TemplateRecord> = {}): TemplateListing => ({
  ...{ name, title: name, exchange: "bybit", min_vip_level: 0, audience: "operator" },
  internal: {
    ...{ label: null, notes: null, fingerprint: name, parent_moved: false, parent_missing: false, changes: null },
    fork: from ? { parent: from[0], kind: from[1], at: 0 } : null,
    rules: rules(spike),
    ...over,
  },
});
const config = (template_name: string, spike = {}) => ({ template_name, rules: rules(spike) }) as never;

const all = recordsOf([
  tpl("x1", ["v1", "variant"], { min_turnover_14d: 5 }),
  tpl("v2", ["v1", "next"], { copy_trading_only: true }),
  tpl("lost", ["gone", "variant"], {}, { parent_missing: true }),
  tpl("v1"),
  tpl("x2", ["v2", "variant"], { copy_trading_only: true, max_oi_rise_240m: 1 }),
  tpl("single"),
  { ...tpl("someone"), internal: undefined },
]);

test("a family reads from the last version of its main line to the first, experiments under the version they were made from", () => {
  const { trees, alone } = familiesOf(all);
  expect(trees.map((nodes) => nodes.map((n) => [n.tpl.name, n.depth, n.no]))).toEqual([
    [["lost", 0, 1]],
    [
      ["v2", 0, 0],
      ["x2", 1, 1],
      ["v1", 0, 0],
      ["x1", 1, 2],
    ],
  ]);
  expect(trees[1]!.filter((n) => n.old).map((n) => n.tpl.name)).toEqual(["v1"]);
  expect(alone.map((a) => a.name)).toEqual(["single"]);
  expect(familyOf(all.get("x2")!, all).map((n) => n.tpl.name)).toEqual(["v2", "x2", "v1", "x1"]);
  expect(familyOf(all.get("single")!, all).map((n) => n.tpl.name)).toEqual(["single"]);
});

test("templates that name each other as parent are still listed", () => {
  const { trees, alone } = familiesOf(recordsOf([tpl("a", ["b", "variant"]), tpl("b", ["a", "variant"])]));
  expect(trees).toEqual([]);
  expect(alone.map((a) => a.name)).toEqual(["a", "b"]);
});

test("an experiment changes the one line, and is marked where its main line has moved on", () => {
  expect(changedLines(all.get("x2")!, all)!.map((l) => [l.id, l.before])).toEqual([["oiRise4h", null]]);
  expect(changedLines(all.get("v1")!, all)).toBeNull();
  expect(marksOf(all.get("x1")!, all)).toEqual(["behind"]);
  expect(marksOf(all.get("x2")!, all)).toEqual([]);
  expect(marksOf(all.get("lost")!, all)).toEqual(["parentArchived"]);
});

test("a change the checklist has no line for is counted", () => {
  const changes = ["strategy.entry.spike.rise", "strategy.exit", "strategy.risk.max_positions", "live.leverage", "strategy.exits"];
  expect(unlisted(tpl("x", undefined, {}, { changes: changes.map((path) => ({ path, to: 1 })) }))).toBe(2);
  expect(unlisted(tpl("x"))).toBe(0);
});

test("a bot is held against its template's parent, and one on the parent against that itself", () => {
  const child = baseOf(config("x2"), all)!;
  expect([child.tpl.name, child.parent]).toEqual(["v2", true]);
  // By what the bot's own config says, whatever most of the others do.
  const own = rulesOf(rules({ copy_trading_only: true, max_oi_rise_240m: 1 }));
  const others = [own, own];
  expect(changed(checklist(own, others, child.rules)).map((l) => l.id)).toEqual(["oiRise4h"]);
  expect(changed(checklist(own, others))).toEqual([]);

  const mother = baseOf(config("v2"), recordsOf([tpl("v2"), tpl("x2", ["v2", "variant"])]))!;
  expect([mother.tpl.name, mother.parent]).toEqual(["v2", false]);
  expect(baseOf(config("single"), all)).toBeNull();
  expect(baseOf(config("unknown"), all)).toBeNull();
});

test("the lines of the list do not depend on the base", () => {
  const own = rulesOf(rules());
  const other = rulesOf(rules({ new_b: 1 }));
  const keys = (l: ReturnType<typeof checklist>) => [...l.filters, ...l.settings].map((x) => x.key);
  expect(keys(checklist(own, [other], own))).toEqual(keys(checklist(own, [other])));
});
