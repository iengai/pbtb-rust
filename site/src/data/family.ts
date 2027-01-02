import type { BotOverview, TemplateListing } from "../api/types";
import { type Line, type Rule, checklist, rulesOf } from "./rules";

/** The operator's catalogue by template id: the rows that carry the operator's own record (`internal`). */
export type Records = Map<string, TemplateListing>;

export const recordsOf = (templates: TemplateListing[]): Records =>
  new Map(templates.filter((tpl) => tpl.internal).map((tpl) => [tpl.name, tpl]));

export const parentOf = (tpl: TemplateListing | undefined, records: Records) =>
  records.get(tpl?.internal?.fork?.parent ?? "");

export const childrenOf = (name: string, records: Records) =>
  [...records.values()].filter((tpl) => tpl.internal?.fork?.parent === name);

const nextOf = (name: string, records: Records) =>
  childrenOf(name, records).find((tpl) => tpl.internal?.fork?.kind === "next");

/** A template as the tree draws it: `main` is one on a main line, `depth` how many experiments deep it stands. */
export type Node = {
  tpl: TemplateListing;
  depth: number;
  main: boolean;
  /** An experiment's place in its family, from 1 in the order of the page; 0 on a main line. */
  no: number;
  /** A later version has taken its place. */
  old: boolean;
};

/**
 * The templates as trees: a main line from its last version to its first, under each version the experiments made from
 * it. `alone` are those with neither parent nor child. A parent that is not in the catalogue leaves its child a root.
 */
export function familiesOf(records: Records): { trees: Node[][]; alone: TemplateListing[] } {
  const drawn = new Set<string>();
  const walk = (tpl: TemplateListing, depth: number, main: boolean): Node[] => {
    if (drawn.has(tpl.name)) return [];
    drawn.add(tpl.name);
    const children = childrenOf(tpl.name, records);
    const made = (c: TemplateListing) => c.internal?.fork?.at ?? 0;
    const experiments = children.filter((c) => c.internal?.fork?.kind !== "next").sort((a, b) => made(a) - made(b));
    const next = children.filter((c) => c.internal?.fork?.kind === "next");
    return [
      ...next.flatMap((c) => walk(c, depth, main)),
      { tpl, depth, main, no: 0, old: next.length > 0 },
      ...experiments.flatMap((c) => walk(c, depth + 1, false)),
    ];
  };
  const all = [...records.values()];
  const roots = all.filter((tpl) => !parentOf(tpl, records));
  const numbered = (nodes: Node[]) => {
    let no = 0;
    return nodes.map((n) => (n.main ? n : { ...n, no: ++no }));
  };
  const trees = roots.map((tpl) => numbered(walk(tpl, 0, tpl.internal?.fork?.kind !== "variant")));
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
  return own ?? [{ tpl, depth: 0, main: true, no: 0, old: false }];
}

/** What a reader has to know before taking an experiment's difference from its parent at its word. */
export type Mark = "behind" | "parentEdited" | "parentArchived" | "untested";

export function marksOf(tpl: TemplateListing, records: Records): Mark[] {
  const own = tpl.internal;
  if (!own?.fork) return [];
  const marks: Mark[] = [];
  if (own.fork.kind === "variant" && nextOf(own.fork.parent, records)) marks.push("behind");
  if (own.parent_moved) marks.push("parentEdited");
  if (own.parent_missing) marks.push("parentArchived");
  if (own.fork.merged_from) marks.push("untested");
  return marks;
}

/** The template a bot's rules are read against: its template's parent, or the template itself where others come from it. */
export type Base = { tpl: TemplateListing; parent: boolean; rules: Rule[] };

export function baseOf(config: BotOverview["config"], records: Records): Base | null {
  const own = records.get(config?.template_name ?? "");
  const parent = parentOf(own, records);
  const tpl = parent ?? (own && childrenOf(own.name, records).length > 0 ? own : undefined);
  const rules = tpl?.internal?.rules;
  if (!tpl || !rules || rules.side !== config?.rules?.side) return null;
  return { tpl, parent: parent != null, rules: rulesOf(rules) };
}

/** The checklist lines a template changes from its parent; null where either has no checklist to compare. */
export function changedLines(tpl: TemplateListing, records: Records): Line[] | null {
  const own = tpl.internal?.rules;
  const parent = parentOf(tpl, records)?.internal?.rules;
  if (!own || !parent || own.side !== parent.side) return null;
  return changed(checklist(rulesOf(own), [], rulesOf(parent)));
}

// The blocks of a config `rules` carries.
const LISTED = /^strategy\.(side|universe|ladder|symbols|exit|risk|entry\.(spike|market_gates))(\.|$)/;

/** How many of a template's changes from its parent no checklist line can show. */
export const unlisted = (tpl: TemplateListing) => (tpl.internal?.changes ?? []).filter((c) => !LISTED.test(c.path)).length;

export const changed = (list: { filters: Line[]; settings: Line[] }) =>
  [...list.filters, ...list.settings].filter((l) => l.unlike);
