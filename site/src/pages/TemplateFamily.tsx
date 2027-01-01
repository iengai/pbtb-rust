import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotOverview, TemplateListing } from "../api/types";
import { Badge, ErrorBanner, HolderBots, AccountBadge, templateTitle } from "../components/ui";
import { type Node, type Records, changedLines, childrenOf, familiesOf, marksOf, parentOf, recordsOf, unlisted } from "../data/family";
import { checklist, rulesOf } from "../data/rules";
import { type Lang, useLang, useT } from "../i18n/locale";
import { Lines, useLineText } from "./BotRules";

const pageOf = (tpl: TemplateListing) => `/configs/${encodeURIComponent(tpl.name)}`;

/** The operator's name for a template, or its public one. */
export const recordName = (tpl: TemplateListing, lang: Lang) => templateTitle({ ...tpl, label: tpl.internal?.label }, lang);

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
function ChangeTags({ tpl, records }: { tpl: TemplateListing; records: Records }) {
  const t = useT();
  const text = useLineText();
  const lines = changedLines(tpl, records) ?? [];
  const fields = tpl.internal?.changes?.length ?? 0;
  return (
    <div className="tags">
      {lines.map((l) => (
        <span key={l.key} className="tag solid on">
          {text.change(l)}
        </span>
      ))}
      {lines.length === 0 && tpl.internal?.changes && (fields === 0 || unlisted(tpl) === 0 || !tpl.internal.rules) && (
        <span className="muted">{fields > 0 ? t.configs.family.fields(fields) : t.configs.family.same}</span>
      )}
      {lines.length > 1 && tpl.internal?.fork?.kind === "variant" && <span className="tag">{t.bots.rules.apart(lines.length)}</span>}
      <MarkTags tpl={tpl} records={records} />
    </div>
  );
}

// Every template by where it comes from, with what each changes and who runs it.
export function FamilyTree({ records, bots }: { records: Records; bots: BotOverview[] }) {
  const t = useT().configs.family;
  const { lang } = useLang();
  const { trees, alone } = useMemo(() => familiesOf(records), [records]);
  const row = ({ tpl, depth, main }: Node, inTree: boolean) => {
    const on = bots.filter((b) => b.config?.template_name === tpl.name);
    return (
      <div key={tpl.name} className="tr">
        <div style={depth > 0 ? { marginLeft: depth * 22 } : undefined} className={depth > 0 ? "branch" : undefined}>
          <Link to={pageOf(tpl)}>{recordName(tpl, lang)}</Link>
          <div className="hint">
            {[inTree && (main ? t.main : t.experiment), tpl.internal?.label && templateTitle(tpl, lang)].filter(Boolean).join(" · ")}
          </div>
        </div>
        <ChangeTags tpl={tpl} records={records} />
        <div className="tags">
          {on.map((b) => (
            <span key={b.bot_id} className="on">
              <HolderBots bots={[{ key: b.bot_id, name: b.name, to: `/bots/${encodeURIComponent(b.bot_id)}`, phase: b.phase, mine: true }]} />
              <AccountBadge paper={b.paper} />
            </span>
          ))}
        </div>
      </div>
    );
  };
  const head = (
    <div className="th">
      <div>{t.template}</div>
      <div>{t.change}</div>
      <div>{t.bots}</div>
    </div>
  );
  return (
    <>
      <section>
        <h2>{t.trees}</h2>
        {trees.length === 0 && <p className="lede">{t.none}</p>}
        {trees.map((nodes) => (
          <div key={nodes[0]!.tpl.name} className="rows family">
            {head}
            {nodes.map((n) => row(n, true))}
          </div>
        ))}
      </section>
      {alone.length > 0 && (
        <section>
          <h2>{t.alone}</h2>
          <div className="rows family">
            {head}
            {alone.map((tpl) => row({ tpl, depth: 0, main: true }, false))}
          </div>
        </section>
      )}
    </>
  );
}

const written = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));

// The operator's part of a template's page: its internal name and notes, its relatives, and its checklist against its parent.
export function TemplateRecord({ tpl, records, onSaved }: { tpl: TemplateListing; records: Records; onSaved: () => void }) {
  const t = useT();
  const f = t.configs.family;
  const { lang } = useLang();
  const own = tpl.internal!;
  const [label, setLabel] = useState(own.label ?? "");
  const [notes, setNotes] = useState(own.notes ?? "");
  const [saved, setSaved] = useState(false);
  const action = useAction();
  const parent = parentOf(tpl, records);
  const children = childrenOf(tpl.name, records);
  const before = parent?.internal?.rules;
  const list = own.rules && checklist(rulesOf(own.rules), [], before ? rulesOf(before) : rulesOf(own.rules));
  const link = (other: TemplateListing) => (
    <Link key={other.name} to={pageOf(other)}>
      {recordName(other, lang)}
    </Link>
  );
  return (
    <section className="record">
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
        {own.fork && (
          <>
            <div className="k">{f.parent}</div>
            <div className="chips">
              {parent ? link(parent) : <span className="mono">{own.fork.parent}</span>}
              <Badge>{own.fork.kind === "next" ? f.main : f.experiment}</Badge>
              {own.fork.adopted && <span className="hint">{f.adopted}</span>}
            </div>
            <div className="k">{f.change}</div>
            <ChangeTags tpl={tpl} records={records} />
          </>
        )}
        {children.length > 0 && (
          <>
            <div className="k">{f.children}</div>
            <div className="chips">{children.map(link)}</div>
          </>
        )}
      </div>
      {list && own.rules && (
        <div className="rule-list">
          <Lines title={t.bots.rules.filters(t.bots.rules.strategy[own.rules.side])} lines={list.filters} />
          <Lines title={t.bots.rules.settings} lines={list.settings} />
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
