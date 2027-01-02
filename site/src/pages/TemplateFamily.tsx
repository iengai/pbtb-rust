import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotOverview, TemplateListing } from "../api/types";
import { Seg } from "../components/Sea";
import { AccountBadge, ErrorBanner, HolderBots, publicTitle, templateTitle } from "../components/ui";
import { type Branch, type Node, type Records, branchesOf, changedLines, changesFrom, familiesOf, familyOf, headOf, marksOf, motherOf, parentOf, recordsOf, unlisted } from "../data/family";
import { isPbtbEngine } from "../data/runtime";
import { statusOf } from "../data/status";
import { type Lang, useLang, useT } from "../i18n/locale";
import { Conditions, DiffLines } from "./BotRules";

const pageOf = (tpl: TemplateListing) => `/configs/${encodeURIComponent(tpl.name)}`;

/** A catalogue row with the operator's own name for it at hand. */
export const labelled = (tpl: TemplateListing) => ({ ...tpl, label: tpl.internal?.label });

/** The operator's name for a template, or its public one. */
export const recordName = (tpl: TemplateListing, lang: Lang) => templateTitle(labelled(tpl), lang);

/** The operator's catalogue; empty for any other account, whose bots carry no fingerprint and who is sent no record. */
export function useRecords(bots: BotOverview[] | null): Records {
  // A bot moved to another template, or one whose config changed, may be on a template made since.
  const configs = (bots ?? []).flatMap((b) => (b.config?.fingerprint ? [`${b.config.template_name}:${b.config.fingerprint}`] : []));
  const key = [...new Set(configs)].sort().join(" ");
  const list = useLoad(() => (key ? api.listTemplates() : Promise.resolve(null)), `templates:records:${key}`);
  return useMemo(() => recordsOf(list.data?.templates ?? []), [list.data]);
}

export function MarkTags({ tpl }: { tpl: TemplateListing }) {
  const t = useT().configs.family;
  const marks = marksOf(tpl);
  return (
    marks.length > 0 && (
      <div className="tags">
        {marks.map((m) => (
          <span key={m} className="tag">
            {t.marks[m]}
          </span>
        ))}
      </div>
    )
  );
}

// A family's first words, which its templates repeat in their names: "Mark S. · 246" and "Mark S. · 246, real".
const strategyOf = (name: string) => name.split(" · ")[0]!;

// A template's name under the heading of its family.
function nameIn(mother: TemplateListing, tpl: TemplateListing, lang: Lang) {
  const name = recordName(tpl, lang);
  const lead = `${strategyOf(recordName(mother, lang))} · `;
  return name.startsWith(lead) ? name.slice(lead.length) : name;
}

const isRunning = (b: BotOverview) => statusOf(b) !== "off";

// What sets a template apart from `from`, and nothing else.
function Differences({ tpl, from, name, records }: { tpl: TemplateListing; from: TemplateListing; name: string; records: Records }) {
  const t = useT().configs.family;
  const lines = changedLines(tpl, from) ?? [];
  const changes = changesFrom(tpl, from, records);
  const more = tpl.internal?.rules ? unlisted(changes) : 0;
  const told = lines.length > 0 || more > 0;
  return (
    <>
      <DiffLines lines={lines} />
      {more > 0 && <div className="diff-line changed">{t.outside(more)}</div>}
      {changes && !told && <div className="muted">{changes.length > 0 ? t.fields(changes.length) : t.same(name)}</div>}
    </>
  );
}

function BotsOn({ tpl, bots }: { tpl: TemplateListing; bots: BotOverview[] }) {
  const on = bots.filter((b) => b.config?.template_name === tpl.name);
  return (
    <div className="bots-on">
      {on.map((b) => (
        <span key={b.bot_id}>
          <HolderBots bots={[{ key: b.bot_id, name: b.name, to: `/bots/${encodeURIComponent(b.bot_id)}`, phase: b.phase, mine: true }]} />
          <AccountBadge paper={b.paper} />
        </span>
      ))}
    </div>
  );
}

// A family as a branch diagram: its parent with every condition it uses, and off it the templates with a running bot,
// each with only what it changes. Those without one are folded away.
function FamilyMap({ nodes, records, bots, here }: { nodes: Node[]; records: Records; bots: BotOverview[]; here?: string }) {
  const t = useT().configs.family;
  const { lang } = useLang();
  const [fromMother, setFromMother] = useState(false);
  const mother = headOf(nodes) ?? nodes[0]!.tpl;
  const runs = (n: Node) => bots.some((b) => b.config?.template_name === n.tpl.name && isRunning(b));
  const rest = nodes.filter((n) => n.tpl !== mother);
  // A family nobody runs has nothing to put before the others.
  const all = !nodes.some(runs);
  const shown = rest.filter((n) => all || runs(n) || n.tpl.name === here);
  const idle = rest.filter((n) => !shown.includes(n));
  const inSight = nodes.filter((n) => !idle.includes(n));
  const branches = branchesOf(shown, inSight, mother, records);
  const folded = branchesOf(idle, nodes, mother, records);
  const offAnother = (list: Branch[]): boolean => list.some((b) => b.source !== mother || offAnother(b.branches));
  const gone = mother.internal?.fork?.parent;
  const title = (tpl: TemplateListing) =>
    tpl.name === here ? <strong aria-current="page">{nameIn(mother, tpl, lang)}</strong> : <Link to={pageOf(tpl)}>{nameIn(mother, tpl, lang)}</Link>;
  // What stands under a template's name: where it comes from, and what other accounts would read for it.
  const said = (tpl: TemplateListing, parts: (string | false | null | undefined)[]) => {
    const pub = publicTitle(labelled(tpl), lang);
    const line = [...parts, pub && t.publicTitle(pub)].filter(Boolean).join(" · ");
    return line && <div className="hint">{line}</div>;
  };
  const branch = ({ node, source, branches: off }: Branch) => {
    const { tpl, old } = node;
    const against = fromMother ? mother : source;
    const name = nameIn(mother, against, lang);
    const from = tpl.internal?.fork?.parent;
    const parent = parentOf(tpl, records);
    return (
      <li key={tpl.name}>
        <article className={tpl.name === here ? "card here" : "card"}>
          <header>
            <div>
              {title(tpl)} {old && <span className="badge">{t.earlier}</span>}
            </div>
            <BotsOn tpl={tpl} bots={bots} />
          </header>
          {said(tpl, [t.against(name), from && parent !== against && t.origin(parent ? nameIn(mother, parent, lang) : from)])}
          <Differences tpl={tpl} from={against} name={name} records={records} />
          <MarkTags tpl={tpl} />
          {tpl.internal?.rules && (
            <details>
              <summary>{t.whole}</summary>
              <Conditions rules={tpl.internal.rules} />
            </details>
          )}
        </article>
        {off.length > 0 && <ul>{off.map(branch)}</ul>}
      </li>
    );
  };
  return (
    <div className="family">
      {offAnother([...branches, ...folded]) && (
        <Seg
          label={t.compare}
          options={[
            { v: "source", label: t.withSource },
            { v: "mother", label: t.withMother },
          ]}
          value={fromMother ? "mother" : "source"}
          onChange={(v) => setFromMother(v === "mother")}
        />
      )}
      <div className={branches.length > 0 ? "map" : "map lone"}>
        <article className={mother.name === here ? "card mother here" : "card mother"}>
          <header>
            <div>
              {title(mother)} <span className="badge live">{t.parent}</span>
            </div>
            <BotsOn tpl={mother} bots={bots} />
          </header>
          {said(mother, [gone && !records.has(gone) && t.origin(gone)])}
          <MarkTags tpl={mother} />
          {mother.internal?.rules && <Conditions rules={mother.internal.rules} />}
        </article>
        {branches.length > 0 && <ul className="branches">{branches.map(branch)}</ul>}
      </div>
      {idle.length > 0 && (
        <details className="idle">
          <summary>{t.resting(idle.length)}</summary>
          <ul className="branches loose">{folded.map(branch)}</ul>
        </details>
      )}
    </div>
  );
}

// The self-built engine's templates, a category for each parent.
export function FamilyTree({ records, bots }: { records: Records; bots: BotOverview[] }) {
  const t = useT().configs.family;
  const { lang } = useLang();
  const categories = useMemo(() => {
    const { trees, alone } = familiesOf(records);
    return [...trees, ...alone.map((tpl) => familyOf(tpl, records))].filter((nodes) => isPbtbEngine(nodes[0]!.tpl.engine));
  }, [records]);
  const running = new Set(bots.filter(isRunning).map((b) => b.config?.template_name));
  const inUse = (nodes: Node[]) => nodes.some((n) => running.has(n.tpl.name));
  const idle = categories.filter((nodes) => !inUse(nodes));
  const category = (nodes: Node[]) => {
    const mother = headOf(nodes) ?? nodes[0]!.tpl;
    const others = nodes.filter((n) => n.tpl !== mother);
    return (
      <section key={nodes[0]!.tpl.name}>
        <div className="sec-head">
          <div>
            <h2>{strategyOf(recordName(mother, lang))}</h2>
            <span>{t.size(others.length, others.filter((n) => running.has(n.tpl.name)).length)}</span>
          </div>
        </div>
        <FamilyMap nodes={nodes} records={records} bots={bots} />
      </section>
    );
  };
  return (
    <>
      {categories.length === 0 && <p className="lede">{t.none}</p>}
      {categories.filter(inUse).map(category)}
      {idle.length > 0 && (
        <details>
          <summary>{t.idle(idle.length)}</summary>
          {idle.map(category)}
        </details>
      )}
    </>
  );
}

const written = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));

// The operator's part of a template's page: its family and the bots on each, and its internal name and notes.
type RecordProps = { tpl: TemplateListing; records: Records; bots: BotOverview[]; onSaved: () => void };

export function TemplateRecord({ tpl, records, bots, onSaved }: RecordProps) {
  const t = useT();
  const f = t.configs.family;
  const { lang } = useLang();
  const own = tpl.internal!;
  const [label, setLabel] = useState(own.label ?? "");
  const [notes, setNotes] = useState(own.notes ?? "");
  const [saved, setSaved] = useState(false);
  const action = useAction();
  const family = familyOf(tpl, records);
  const mother = motherOf(tpl, records);
  const changes = changesFrom(tpl, mother, records) ?? own.changes;
  return (
    <section className="record">
      <h2>{f.relatives}</h2>
      <FamilyMap nodes={family} records={records} bots={bots} here={tpl.name} />
      <h2>{f.record}</h2>
      <p className="lede">{f.onlyYou}</p>
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void action.run(async () => {
            await api.setTemplateLabels(tpl.name, { label, notes });
            setSaved(true);
            onSaved();
          });
        }}
      >
        <div className="field">
          <label htmlFor="template-label">{f.label}</label>
          <input id="template-label" className="input" value={label} onChange={(e) => (setLabel(e.target.value), setSaved(false))} />
        </div>
        <div className="field">
          <label htmlFor="template-notes">{f.notes}</label>
          <textarea id="template-notes" className="input" value={notes} onChange={(e) => (setNotes(e.target.value), setSaved(false))} />
        </div>
        <div className="btn-row">
          <button type="submit" className="btn" disabled={action.busy || (label === (own.label ?? "") && notes === (own.notes ?? ""))}>
            {f.save}
          </button>
          {saved && <span className="hint">{f.saved}</span>}
        </div>
      </form>
      <div className="kv">
        <div className="k">{f.publicName}</div>
        <div>{templateTitle(tpl, lang)}</div>
      </div>
      {changes && changes.length > 0 && (
        <details className="diff">
          <summary>{f.all(changes.length)}</summary>
          <ul>
            {changes.map((c) => (
              <li key={c.path}>
                <span className="mono">{c.path}</span>: {c.from === undefined ? f.absent : written(c.from)} → {c.to === undefined ? f.absent : written(c.to)}
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
