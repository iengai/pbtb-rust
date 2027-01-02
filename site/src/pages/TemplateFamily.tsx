import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotOverview, TemplateListing } from "../api/types";
import { AccountBadge, ErrorBanner, HolderBots, publicTitle, templateTitle } from "../components/ui";
import { type Node, type Records, changedLines, familiesOf, familyOf, marksOf, parentOf, recordsOf, unlisted } from "../data/family";
import { checklist, rulesOf, stageOf } from "../data/rules";
import { isPbtbEngine } from "../data/runtime";
import { statusOf } from "../data/status";
import { type Lang, useLang, useT } from "../i18n/locale";
import { Lines, TemplateTicks, useLineText } from "./BotRules";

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

export function MarkTags({ tpl, records }: { tpl: TemplateListing; records: Records }) {
  const t = useT().configs.family;
  const more = tpl.internal?.rules ? unlisted(tpl) : 0;
  return (
    <>
      {more > 0 && <span className="tag">{t.outside(more)}</span>}
      {marksOf(tpl, records).map((m) => (
        <span key={m} className="tag">
          {t.marks[m]}
        </span>
      ))}
    </>
  );
}

// What a template changes from its parent, in the checklist's words where both have one.
// `counted` leaves the lines themselves to the checklist beside it.
function ChangeTags({ tpl, records, counted }: { tpl: TemplateListing; records: Records; counted?: boolean }) {
  const t = useT();
  const text = useLineText();
  const lines = changedLines(tpl, records) ?? [];
  const fields = tpl.internal?.changes?.length ?? 0;
  return (
    <div className="tags">
      {counted && lines.length > 0 && <span className="tag solid on">{t.configs.family.variables(lines.length)}</span>}
      {!counted &&
        lines.map((l) => (
          <span key={l.key} className="tag solid on">
            {text.change(l)}
          </span>
        ))}
      {lines.length === 0 && tpl.internal?.changes && (fields === 0 || unlisted(tpl) === 0 || !tpl.internal.rules) && (
        <span className="muted">{fields > 0 ? t.configs.family.fields(fields) : t.configs.family.same}</span>
      )}
      {!counted && lines.length > 1 && tpl.internal?.fork?.kind === "variant" && <span className="tag">{t.bots.rules.apart(lines.length)}</span>}
      <MarkTags tpl={tpl} records={records} />
    </div>
  );
}

// A family as rows: what each template is to the others, what it changes, who runs it, and with `ticks` its checklist.
function FamilyRows({ nodes, records, bots, ticks, here }: { nodes: Node[]; records: Records; bots: BotOverview[]; ticks?: boolean; here?: string }) {
  const t = useT().configs.family;
  const { lang } = useLang();
  const running = bots.filter((b) => statusOf(b) !== "off");
  // The checklist over the lines the whole family uses; a template on a main line is what the others are held against.
  const list = ({ tpl, main }: Node) => {
    const rules = tpl.internal?.rules;
    if (!rules) return null;
    const own = rulesOf(rules);
    const family = nodes.flatMap((n) => (n.tpl.internal?.rules ? [rulesOf(n.tpl.internal.rules)] : []));
    const before = main ? undefined : parentOf(tpl, records)?.internal?.rules;
    const group = running.flatMap((b) =>
      b.config?.rules?.side === rules.side ? [{ paper: b.paper, rules: rulesOf(b.config.rules) }] : [],
    );
    return (
      <TemplateTicks
        list={checklist(own, family, before?.side === rules.side ? rulesOf(before) : own)}
        fork={main ? undefined : tpl.internal?.fork?.kind}
        stage={(l) => stageOf(l, group)}
      />
    );
  };
  const row = (node: Node) => {
    const { tpl, depth, main, no, old } = node;
    const parent = parentOf(tpl, records);
    const from = tpl.internal?.fork?.parent;
    const name = recordName(tpl, lang);
    const pub = publicTitle(labelled(tpl), lang);
    return (
      <div key={tpl.name} className="tr">
        <div style={depth > 0 ? { marginLeft: depth * 22 } : undefined} className={depth > 0 ? "branch" : undefined}>
          {tpl.name === here ? <strong aria-current="page">{name}</strong> : <Link to={pageOf(tpl)}>{name}</Link>}{" "}
          <span className={main && !old ? "badge live" : "badge"}>{!main ? t.child(no) : old ? t.earlier : t.parent}</span>
          <div className="hint">
            {[tpl.name === here && t.here, from && !main && t.against(parent ? recordName(parent, lang) : from), pub && t.publicTitle(pub)]
              .filter(Boolean)
              .join(" · ")}
          </div>
        </div>
        <div>
          {main && <div className="muted">{parent ? t.since : t.base}</div>}
          {(!main || parent) && <ChangeTags tpl={tpl} records={records} counted={ticks && !main} />}
        </div>
        <div className="tags">
          {bots
            .filter((b) => b.config?.template_name === tpl.name)
            .map((b) => (
              <span key={b.bot_id} className="on">
                <HolderBots bots={[{ key: b.bot_id, name: b.name, to: `/bots/${encodeURIComponent(b.bot_id)}`, phase: b.phase, mine: true }]} />
                <AccountBadge paper={b.paper} />
              </span>
            ))}
        </div>
        {ticks && list(node)}
      </div>
    );
  };
  return (
    <div className="rows family">
      <div className="th">
        <div>{t.template}</div>
        <div>{t.change}</div>
        <div>{t.bots}</div>
      </div>
      {nodes.map(row)}
    </div>
  );
}

// The self-built engine's templates, a category for each parent: its own checklist as the baseline, and under it the
// templates tried against it.
export function FamilyTree({ records, bots }: { records: Records; bots: BotOverview[] }) {
  const t = useT().configs.family;
  const { lang } = useLang();
  const categories = useMemo(() => {
    const { trees, alone } = familiesOf(records);
    return [...trees, ...alone.map((tpl) => familyOf(tpl, records))].filter((nodes) => isPbtbEngine(nodes[0]!.tpl.engine));
  }, [records]);
  const inUse = (nodes: Node[]) => nodes.some((n) => bots.some((b) => b.config?.template_name === n.tpl.name));
  const idle = categories.filter((nodes) => !inUse(nodes));
  const category = (nodes: Node[]) => (
    <section key={nodes[0]!.tpl.name}>
      <div className="sec-head">
        <div>
          <h2>{recordName(nodes.find((n) => n.main)?.tpl ?? nodes[0]!.tpl, lang)}</h2>
          <span>{t.size(nodes.filter((n) => !n.main).length)}</span>
        </div>
      </div>
      <FamilyRows nodes={nodes} records={records} bots={bots} ticks />
    </section>
  );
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

// The operator's part of a template's page: its relatives and the bots on each, its internal name and
// notes, and its checklist against its parent.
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
  const parent = parentOf(tpl, records);
  const before = parent?.internal?.rules;
  const list = own.rules && checklist(rulesOf(own.rules), [], before ? rulesOf(before) : rulesOf(own.rules));
  return (
    <section className="record">
      <h2>{f.relatives}</h2>
      <FamilyRows nodes={familyOf(tpl, records)} records={records} bots={bots} here={tpl.name} />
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
      {list && own.rules && (
        <div className="rule-list">
          <Lines title={t.bots.rules.filters(t.bots.rules.strategy[own.rules.side])} lines={list.filters} fork={own.fork?.kind} />
          <Lines title={t.bots.rules.settings} lines={list.settings} fork={own.fork?.kind} />
        </div>
      )}
      {own.changes && own.changes.length > 0 && (
        <details className="diff">
          <summary>{f.all(own.changes.length)}</summary>
          <ul>
            {own.changes.map((c) => (
              <li key={c.path}>
                <span className="mono">{c.path}</span>: {"from" in c ? written(c.from) : f.absent} → {"to" in c ? written(c.to) : f.absent}
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
