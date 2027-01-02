import { expect, test } from "vitest";
import type { Fork, SpikeRules, TemplateListing, TemplateRecord } from "../api/types";
import { baseOf, branchesOf, groupsOf, membersOf, changed, changedLines, changesFrom, familiesOf, familyOf, marksOf, motherOf, recordsOf, unlisted } from "./family";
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
  expect(trees.map((nodes) => nodes.map((n) => n.tpl.name))).toEqual([
    ["lost"],
    ["v2", "x2", "v1", "x1"],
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

test("every template of a family is held against its latest main version", () => {
  const lines = (name: string) => changedLines(all.get(name)!, motherOf(all.get(name)!, all))?.map((l) => [l.id, l.rule != null]);
  expect(lines("x2")).toEqual([["oiRise4h", true]]);
  expect(lines("v2")).toEqual([]);
  // Made from the version before: what the main line took in since counts too.
  expect(lines("x1")).toEqual([["turnover", true], ["copyOnly", false]]);
  expect(lines("lost")).toBeUndefined();
  expect(marksOf(all.get("x2")!)).toEqual([]);
  expect(marksOf(all.get("lost")!)).toEqual(["parentArchived"]);
});

// A chain of templates, each with what it changes from the one it names.
const chain = (steps: [name: string, from: string | null, changes: TemplateRecord["changes"], kind?: Fork["kind"]][]) =>
  recordsOf(steps.map(([name, from, changes, kind]) => tpl(name, from ? [from, kind ?? "variant"] : undefined, {}, { changes })));
const rise = (from: number, to: number) => [{ path: "strategy.entry.spike.rise", from, to }];

test("a branch is read against its source, or against the parent where the source is out of sight", () => {
  const records = chain([
    ["m", null, null],
    ["a", "m", rise(1, 2)],
    ["b", "a", rise(2, 3)],
    ["hidden", "m", rise(1, 4)],
    ["c", "hidden", rise(4, 5)],
  ]);
  const mother = records.get("m")!;
  const groups = groupsOf(familyOf(mother, records), mother, records);
  const of = (...names: string[]) => groups.filter((g) => names.includes(g.tpl.name));
  const shape = (list: ReturnType<typeof branchesOf>): unknown[] => list.map((b) => [b.group.tpl.name, b.source.name, shape(b.branches)]);
  expect(shape(branchesOf(of("a", "b", "c"), of("m", "a", "b", "c"), mother, records))).toEqual([
    ["a", "m", [["b", "a", []]]],
    ["c", "m", []],
  ]);
  // Another list of the page may hold the source.
  expect(shape(branchesOf(of("b"), groups, mother, records))).toEqual([["b", "a", []]]);
});

test("templates of one strategy take one place, whatever account they are for", () => {
  const records = chain([
    ["old", null, null],
    ["m", "old", rise(1, 2), "next"],
    ["live", "m", [{ path: "paper", from: { warmup_hours: 1 } }]],
    ["a", "live", rise(2, 3)],
    ["back", "a", rise(3, 2)],
    ["b", "back", rise(2, 4)],
    ["as-old", "m", rise(2, 1)],
    ["c", "old", rise(1, 5)],
  ]);
  for (const t of records.values()) t.engine = "pbtb1";
  const mother = records.get("m")!;
  const groups = groupsOf(familyOf(mother, records), mother, records);
  const names = groups.map((g) => membersOf(g).map((m) => m.name));
  expect(names).toEqual([["m", "live", "back"], ["a"], ["b"], ["as-old", "old"], ["c"]]);
  const [head, ...rest] = groups;
  const branches = branchesOf(rest, [head!, ...rest], mother, records);
  expect(branches.map((b) => [b.group.tpl.name, b.source.name, b.branches.map((c) => c.group.tpl.name)])).toEqual([
    ["a", "m", []],
    ["b", "m", []],
    ["as-old", "m", ["c"]],
  ]);
});

test("a passivbot template that trades otherwise stays on its own, wherever its config says so", () => {
  const records = chain([
    ["m", null, null],
    ["a", "m", [{ path: "bot.long.risk.n_positions", from: 1, to: 2 }]],
    ["b", "m", [{ path: "live.leverage", from: 1, to: 2 }]],
  ]);
  for (const t of records.values()) t.engine = "v9";
  const mother = records.get("m")!;
  expect(groupsOf(familyOf(mother, records), mother, records).map((g) => g.same.length)).toEqual([0, 0, 0]);
});

test("a family whose main line is not in the catalogue is held against its first template", () => {
  const records = recordsOf([tpl("c", ["gone", "variant"]), tpl("d", ["c", "variant"], { max_oi_rise_240m: 1 })]);
  expect(motherOf(records.get("d")!, records)?.name).toBe("c");
  expect(baseOf(config("d"), records)?.tpl.name).toBe("c");
});

test("changes are netted over the steps between two templates", () => {
  const guard = "strategy.entry.spike.squeeze_guard";
  const from = (name: string, parent: string | null, kind: Fork["kind"], changes: TemplateRecord["changes"]) =>
    tpl(name, parent ? [parent, kind] : undefined, {}, { changes });
  const records = recordsOf([
    from("old", null, "next", null),
    from("main", "old", "next", [{ path: guard, to: { max: 1, index: "now" } }, { path: "live.leverage", from: 3, to: 5 }]),
    from("c", "main", "variant", [{ path: guard, from: { max: 1, index: "now" } }]),
    from("d", "c", "variant", [{ path: guard, to: { max: 1 } }]),
    from("e", "d", "variant", [{ path: `${guard}.index`, to: "now" }]),
    from("side", "old", "variant", [{ path: "live.leverage", from: 3, to: 4 }]),
  ]);
  const net = (name: string) => changesFrom(records.get(name)!, records.get("main"), records);
  expect(net("e")).toEqual([]);
  expect(net("main")).toEqual([]);
  expect(net("d")).toEqual([{ path: `${guard}.index`, from: "now", to: undefined }]);
  expect(net("side")).toEqual([
    { path: "live.leverage", from: 5, to: 4 },
    { path: `${guard}.index`, from: "now", to: undefined },
    { path: `${guard}.max`, from: 1, to: undefined },
  ]);
  expect(changesFrom(records.get("e")!, tpl("stranger"), records)).toBeNull();
});

test("a change the checklist has no line for is counted", () => {
  const changes = ["strategy.entry.spike.rise", "strategy.exit", "strategy.risk.max_positions", "live.leverage", "strategy.exits"];
  expect(unlisted(changes.map((path) => ({ path, to: 1 })))).toHaveLength(2);
  expect(unlisted(null)).toHaveLength(0);
});

test("a bot is held against the parent of its template's family, and one on the parent against that itself", () => {
  const child = baseOf(config("x2"), all)!;
  expect([child.tpl.name, child.own.tpl.name, child.own.main]).toEqual(["v2", "x2", false]);
  // By what the bot's own config says, whatever most of the others do.
  const own = rulesOf(rules({ copy_trading_only: true, max_oi_rise_240m: 1 }));
  const others = [own, own];
  expect(changed(checklist(own, others, child.rules)).map((l) => l.id)).toEqual(["oiRise4h"]);
  expect(changed(checklist(own, others))).toEqual([]);

  const mother = baseOf(config("v2"), recordsOf([tpl("v2"), tpl("x2", ["v2", "variant"])]))!;
  expect([mother.tpl.name, mother.own.tpl.name, mother.own.main]).toEqual(["v2", "v2", true]);
  expect(baseOf(config("single"), all)).toBeNull();
  expect(baseOf(config("unknown"), all)).toBeNull();
});

test("the lines of the list do not depend on the base", () => {
  const own = rulesOf(rules());
  const other = rulesOf(rules({ new_b: 1 }));
  const keys = (l: ReturnType<typeof checklist>) => [...l.filters, ...l.settings].map((x) => x.key);
  expect(keys(checklist(own, [other], own))).toEqual(keys(checklist(own, [other])));
});
