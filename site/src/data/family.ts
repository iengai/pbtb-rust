import type { BotOverview, TemplateListing, TemplateRecord } from "../api/types";
import { isPbtbEngine } from "./runtime";
import { type Line, type Rule, checklist, rulesOf } from "./rules";

/** The operator's catalogue by template id: the rows that carry the operator's own record (`internal`). */
export type Records = Map<string, TemplateListing>;

export const recordsOf = (templates: TemplateListing[]): Records =>
  new Map(templates.filter((tpl) => tpl.internal).map((tpl) => [tpl.name, tpl]));

export const parentOf = (tpl: TemplateListing | undefined, records: Records) =>
  records.get(tpl?.internal?.fork?.parent ?? "");

export const childrenOf = (name: string, records: Records) =>
  [...records.values()].filter((tpl) => tpl.internal?.fork?.parent === name);

/** A template in its family; `main` is one on a main line. */
export type Node = {
  tpl: TemplateListing;
  main: boolean;
  /** A later version has taken its place. */
  old: boolean;
};

/**
 * The templates as trees: a main line from its last version to its first, under each version the experiments made from
 * it. `alone` are those with neither parent nor child. A parent that is not in the catalogue leaves its child a root.
 */
export function familiesOf(records: Records): { trees: Node[][]; alone: TemplateListing[] } {
  const drawn = new Set<string>();
  const walk = (tpl: TemplateListing, main: boolean): Node[] => {
    if (drawn.has(tpl.name)) return [];
    drawn.add(tpl.name);
    const children = childrenOf(tpl.name, records);
    const made = (c: TemplateListing) => c.internal?.fork?.at ?? 0;
    const experiments = children.filter((c) => c.internal?.fork?.kind !== "next").sort((a, b) => made(a) - made(b));
    const next = children.filter((c) => c.internal?.fork?.kind === "next");
    return [
      ...next.flatMap((c) => walk(c, main)),
      { tpl, main, old: next.length > 0 },
      ...experiments.flatMap((c) => walk(c, false)),
    ];
  };
  const all = [...records.values()];
  const roots = all.filter((tpl) => !parentOf(tpl, records));
  const trees = roots.map((tpl) => walk(tpl, tpl.internal?.fork?.kind !== "variant"));
  // Two records that name each other hang under no root.
  const loose = all.filter((tpl) => !drawn.has(tpl.name));
  const inFamily = (nodes: Node[]) => nodes.length > 1 || nodes[0]!.tpl.internal?.fork != null;
  return {
    trees: trees.filter(inFamily),
    alone: [...trees.filter((nodes) => !inFamily(nodes)).map((nodes) => nodes[0]!.tpl), ...loose],
  };
}

/** The family a template stands in, or itself alone. */
export function familyOf(tpl: TemplateListing, records: Records): Node[] {
  const own = familiesOf(records).trees.find((nodes) => nodes.some((n) => n.tpl.name === tpl.name));
  return own ?? [{ tpl, main: true, old: false }];
}

/** What a reader has to know about where a template comes from before taking its difference at its word. */
export type Mark = "parentEdited" | "parentArchived" | "untested";

export function marksOf(tpl: TemplateListing): Mark[] {
  const own = tpl.internal;
  if (!own?.fork) return [];
  const marks: Mark[] = [];
  if (own.parent_moved) marks.push("parentEdited");
  if (own.parent_missing) marks.push("parentArchived");
  if (own.fork.merged_from) marks.push("untested");
  return marks;
}

/**
 * The parent of a whole family, which every other template of it is held against: the last version of its main line, or
 * the first template where the main line is not in the catalogue. None on a lone experiment.
 */
export const headOf = (family: Node[]) => family.find((n) => n.main)?.tpl ?? (family.length > 1 ? family[0]!.tpl : undefined);

export const motherOf = (tpl: TemplateListing, records: Records) => headOf(familyOf(tpl, records));

/** A template and the others of its family that trade the same strategy: one place on the branch diagram. */
export type Group = Node & { same: Node[] };

// The blocks of a self-built engine's config that say how one account runs a strategy: leverage, leave to trade real
// money, a paper bot's start. Passivbot keeps trading settings in its `live` block, so all of its config counts.
const ACCOUNT = /^(live|paper)(\.|$)/;

/** What sets a template's strategy apart from that of `base`; empty where the two trade the same. */
export const strategyChanges = (tpl: TemplateListing, base: TemplateListing, records: Records) =>
  changesFrom(tpl, base, records)?.filter((c) => !(isPbtbEngine(tpl.engine) && ACCOUNT.test(c.path))) ?? null;

/** A family with the templates of one strategy put together, its parent `mother` first. */
export function groupsOf(family: Node[], mother: TemplateListing, records: Records): Group[] {
  const groups: Group[] = [];
  for (const node of [...family].sort((a, b) => Number(b.tpl === mother) - Number(a.tpl === mother))) {
    const twin = groups.find((g) => strategyChanges(node.tpl, g.tpl, records)?.length === 0);
    if (twin) twin.same.push(node);
    else groups.push({ ...node, same: [] });
  }
  return groups;
}

export const membersOf = (group: Group) => [group.tpl, ...group.same.map((n) => n.tpl)];

/** `source` is the template a branch is read against, `branches` those drawn off it. */
export type Branch = { group: Group; source: TemplateListing; branches: Branch[] };

/**
 * The `drawn` groups of a family as branches off its parent `mother`. Each is read against the template it was made
 * from, or against `mother` where that one is not in `known`, the groups a reader can find on the page. An earlier main
 * version is read against `mother`, which took its place.
 */
export function branchesOf(drawn: Group[], known: Group[], mother: TemplateListing, records: Records): Branch[] {
  const made = (g: Group) => {
    let from = g.main ? undefined : parentOf(g.tpl, records);
    while (from && membersOf(g).includes(from)) from = parentOf(from, records);
    return from && known.find((k) => membersOf(k).includes(from));
  };
  const grow = (groups: Group[]): Branch[] =>
    groups.map((group) => ({ group, source: made(group)?.tpl ?? mother, branches: grow(drawn.filter((g) => made(g)?.tpl === group.tpl)) }));
  return grow(drawn.filter((g) => !drawn.some((d) => d.tpl === made(g)?.tpl)));
}

/** The template a bot's rules are read against: its family's parent. Null on a template with no relatives. */
export type Base = { tpl: TemplateListing; own: Node; rules: Rule[] };

export function baseOf(config: BotOverview["config"], records: Records): Base | null {
  const tpl = records.get(config?.template_name ?? "");
  const family = tpl ? familyOf(tpl, records) : [];
  const own = family.find((n) => n.tpl.name === tpl?.name);
  const mother = headOf(family);
  const rules = mother?.internal?.rules;
  if (!own || !mother || family.length < 2 || !rules || rules.side !== config?.rules?.side) return null;
  return { tpl: mother, own, rules: rulesOf(rules) };
}

/** The checklist lines a template changes from `base`; null where either has no checklist to compare. */
export function changedLines(tpl: TemplateListing, base: TemplateListing | undefined): Line[] | null {
  const own = tpl.internal?.rules;
  const before = base?.internal?.rules;
  if (!own || !before || own.side !== before.side) return null;
  return changed(checklist(rulesOf(own), [], rulesOf(before)));
}

export type Change = NonNullable<TemplateRecord["changes"]>[number];

// A template, what it was made from, and so on up.
function lineOf(tpl: TemplateListing, records: Records): TemplateListing[] {
  const line: TemplateListing[] = [];
  for (let at: TemplateListing | undefined = tpl; at && !line.includes(at); at = parentOf(at, records)) line.push(at);
  return line;
}

// A change as its single values, so that one step's whole block and the next step's field inside it meet on one path.
function leavesOf({ path, from, to }: Change): Change[] {
  const walk = (at: string, v: unknown): [string, unknown][] =>
    v && typeof v === "object" && !Array.isArray(v) && Object.keys(v).length > 0
      ? Object.entries(v).flatMap(([k, inner]) => walk(`${at}.${k}`, inner))
      : v === undefined
        ? []
        : [[at, v]];
  const before = new Map(walk(path, from));
  const after = new Map(walk(path, to));
  return [...new Set([...before.keys(), ...after.keys()])].map((p) => ({ path: p, from: before.get(p), to: after.get(p) }));
}

/**
 * What a template changes from `base`, any other of its family; null where the two share no ancestor. The server sends
 * each template's changes from its own parent, so both are followed up to the ancestor they share. By single values.
 */
export function changesFrom(tpl: TemplateListing, base: TemplateListing | undefined, records: Records): Change[] | null {
  if (!base) return null;
  const mine = lineOf(tpl, records);
  const theirs = lineOf(base, records);
  const shared = mine.find((a) => theirs.includes(a));
  if (!shared) return null;
  const since = (line: TemplateListing[]) => {
    const net = new Map<string, Change>();
    const steps = line.slice(0, line.indexOf(shared)).reverse();
    for (const c of steps.flatMap((s) => (s.internal?.changes ?? []).flatMap(leavesOf))) {
      net.set(c.path, { path: c.path, from: (net.get(c.path) ?? c).from, to: c.to });
    }
    return net;
  };
  const a = since(mine);
  const b = since(theirs);
  return [...new Set([...a.keys(), ...b.keys()])].sort().flatMap((path) => {
    const origin = (a.get(path) ?? b.get(path))!.from;
    const from = b.has(path) ? b.get(path)!.to : origin;
    const to = a.has(path) ? a.get(path)!.to : origin;
    return JSON.stringify(from) === JSON.stringify(to) ? [] : [{ path, from, to }];
  });
}

// The blocks of a config `rules` carries.
const LISTED = /^strategy\.(side|universe|ladder|symbols|exit|risk|entry\.(spike|market_gates))(\.|$)/;

/** The changes of a template no checklist line can show. */
export const unlisted = (changes: Change[] | null) => (changes ?? []).filter((c) => !LISTED.test(c.path));

export const changed = (list: { filters: Line[]; settings: Line[] }) =>
  [...list.filters, ...list.settings].filter((l) => l.unlike);
