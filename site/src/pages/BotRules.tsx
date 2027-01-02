import type { BotOverview, ConfigDescription } from "../api/types";
import { Check } from "../components/icons";
import { type Change, type Records, baseOf, changed, strategyChanges, unlisted } from "../data/family";
import { type Line, type Rule, checklist, peersOf, rulesOf, stageOf } from "../data/rules";
import { statusOf } from "../data/status";
import { useLang, useT } from "../i18n/locale";
import { MarkTags, recordName } from "./TemplateFamily";

type Of = { bot_id: string; config: ConfigDescription | null };

// What the lists need: the bot, the fleet it stands in, and the operator's catalogue.
type Props = { bot: Of; all: BotOverview[] | null; records: Records };

function useChecklist({ bot, all, records }: Props) {
  const t = useT().bots.rules;
  const config = bot.config?.rules;
  if (!config) return null;
  const peers = peersOf(bot, all ?? []);
  const others = peers.flatMap((p) => (p.config?.rules ? [rulesOf(p.config.rules)] : []));
  const self = (all ?? []).filter((b) => b.bot_id === bot.bot_id && statusOf(b) !== "off");
  const group = [...self, ...peers].flatMap((b) => (b.config?.rules ? [{ paper: b.paper, rules: rulesOf(b.config.rules) }] : []));
  const stage = (l: Line) => stageOf(l, group);
  const base = baseOf(bot.config, records);
  const template = records.get(bot.config!.template_name);
  const edited = template?.internal != null && bot.config!.fingerprint != null && bot.config!.fingerprint !== template.internal.fingerprint;
  return { name: t.strategy[config.side], peers, stage, base, template, edited, ...checklist(rulesOf(config), others, base?.rules) };
}

const lineClass = (l: Line) => [l.rule ? "" : "unused", l.unlike ? "unlike" : ""].filter(Boolean).join(" ");

function Tick({ on }: { on: boolean }) {
  const t = useT().bots.rules;
  return (
    <span className="tick-box" role="img" aria-label={on ? t.used : t.unused}>
      {on && <Check size={14} />}
    </span>
  );
}

function Stage({ of }: { of: ReturnType<typeof stageOf> }) {
  const t = useT().bots.rules;
  return of && <span className={`stage ${of}`}>{t.stage[of]}</span>;
}

// The sentence a family is read for: what this bot changes from the parent of its template's family.
function Against({ of, bot, records }: { of: NonNullable<ReturnType<typeof useChecklist>>; bot: Of; records: Records }) {
  const t = useT().bots.rules;
  const { lang } = useLang();
  const { base, template, edited } = of;
  if (!base && !edited) return null;
  const lines = base ? changed(of) : [];
  const more = base && template ? unlisted(strategyChanges(template, base.tpl, records)) : [];
  const lead = () => {
    if (!base || base.own.tpl === base.tpl) return t.isParent;
    const parent = recordName(base.tpl, lang);
    if (lines.length === 0) return bot.config?.fingerprint === base.tpl.internal?.fingerprint ? t.identical(parent) : t.sameAsParent(parent);
    return base.own.main ? t.fromLast(parent) : t.fromParent(parent);
  };
  return (
    <div className="set">
      {base && <span className="muted">{lead()}</span>}
      {base && !base.own.main && lines.length > 1 && <span className="tag">{t.apart(lines.length)}</span>}
      {edited && <span className="tag">{t.edited}</span>}
      {template && <MarkTags tpl={template} />}
      <DiffLines lines={lines} />
      <SettingLines changes={more} />
    </div>
  );
}

// What sets a line apart from the base's: on an experiment (`variable`), the variable it controls.
function useDiffText(variable: boolean | undefined) {
  const t = useT().bots.rules;
  const text = useLineText();
  return (l: Line): string | null => {
    if (!l.unlike) return null;
    if (l.before === undefined) return t.unlike;
    const what = !l.before ? t.added : l.rule ? t.wasOther(text.words(l.before)) : t.removed(text.words(l.before));
    return variable ? t.variable(what) : what;
  };
}

/** What was done to a line of the base: put in, taken out, or set to another figure. */
export function DiffLines({ lines }: { lines: Line[] }) {
  const t = useT().bots.rules;
  const text = useLineText();
  return lines.map((l) => {
    const kind = !l.before ? "added" : l.rule ? "changed" : "removed";
    return (
      <div key={l.key} className={`diff-line ${kind}`}>
        <i>{t.sign[kind]}</i>
        <span>
          <strong>{text.name(l)}</strong> {l.before && <s>{text.detail({ ...l, rule: l.before })}</s>} {kind === "changed" && "→"}{" "}
          {l.rule && text.detail(l)}
        </span>
      </div>
    );
  });
}

// An order's size is one setting, whichever way it is given: a fraction on one side and an amount on the other is one
// change.
function sized(changes: Change[]): Change[] {
  const out = new Map<string, Change>();
  for (const c of changes) {
    const [, path, key] = /^(.*\.initial)\.(\w+)$/.exec(c.path) ?? [];
    if (!path || !key) {
      out.set(c.path, c);
      continue;
    }
    const at = out.get(path) ?? { path };
    const put = (side: unknown, v: unknown) => (v === undefined ? side : { ...(side as object), [key]: v });
    out.set(path, { path, from: put(at.from, c.from), to: put(at.to, c.to) });
  }
  return [...out.values()];
}

/** Differences that no checklist line has words for: the setting, and its value on either side. */
export function SettingLines({ changes }: { changes: Change[] }) {
  const t = useT().bots.rules;
  return sized(changes).map(({ path, from, to }) => {
    const kind = from === undefined ? "added" : to === undefined ? "removed" : "changed";
    return (
      <div key={path} className={`diff-line ${kind}`}>
        <i>{t.sign[kind]}</i>
        <span>
          <strong>{t.setting(path)}</strong> {from !== undefined && <s>{t.settingValue(path, from)}</s>} {kind === "changed" && "→"}{" "}
          {to !== undefined && t.settingValue(path, to)}
        </span>
      </div>
    );
  });
}

/** Every line a template uses, its name and what it says. */
export function Conditions({ rules }: { rules: NonNullable<ConfigDescription["rules"]> }) {
  const t = useT().bots.rules;
  const text = useLineText();
  const { filters, settings } = checklist(rulesOf(rules), []);
  const group = (title: string, lines: Line[]) => (
    <>
      <h3>{title}</h3>
      <dl>
        {lines
          .filter((l) => l.rule)
          .map((l) => (
            <div key={l.key}>
              <dt>{text.name(l)}</dt>
              <dd>{text.detail(l) || t.yes}</dd>
            </div>
          ))}
      </dl>
    </>
  );
  return (
    <div className="conditions">
      {group(t.filters(t.strategy[rules.side]), filters)}
      {group(t.settings, settings)}
    </div>
  );
}

// A bot's checklist on its own page, in full words.
export function RuleList(props: Props) {
  const t = useT().bots.rules;
  const of = useChecklist(props);
  if (!of) return null;
  const variable = of.base != null && !of.base.own.main;
  return (
    <div className="rule-list">
      <Against of={of} bot={props.bot} records={props.records} />
      <Lines title={t.filters(of.name)} lines={of.filters} stage={of.stage} variable={variable} />
      <div className="hint">{t.stages}</div>
      <Lines title={t.settings} lines={of.settings} variable={variable} />
      {/* Without the other bots at hand there is nothing to say about them. */}
      {!of.base && props.all && <div className="hint">{of.peers.length > 0 ? t.against(of.peers.map((p) => p.name)) : t.noPeers}</div>}
    </div>
  );
}

type LinesProps = { title: string; lines: Line[]; variable?: boolean; stage?: (l: Line) => ReturnType<typeof stageOf> };

function Lines({ title, lines, variable, stage }: LinesProps) {
  const text = useLineText();
  const diff = useDiffText(variable);
  return (
    <>
      <h3>{title}</h3>
      <ul>
        {lines.map((l) => (
          <li key={l.key} className={lineClass(l)}>
            <Tick on={l.rule != null} />
            <span>
              <strong>{text.name(l)}</strong> {text.detail(l)}
              {stage && <Stage of={stage(l)} />}
              {l.unlike && <span className="tag solid on">{diff(l)}</span>}
            </span>
          </li>
        ))}
      </ul>
    </>
  );
}

const valueOf = (v: unknown) => (typeof v === "object" ? JSON.stringify(v) : String(v));

export function useLineText() {
  const t = useT().bots.rules;
  const name = (l: Line) => (l.id === "other" ? (l.field ?? "") : t.names[l.id]);
  const words = (r: Rule): string => {
    switch (r.id) {
      case "trigger":
        return t.text.trigger(r.value);
      case "watch":
        return t.text.watch(r.value);
      case "onlyCoins":
      case "notCoins":
        return t.text[r.id](r.value);
      case "circulating":
        return t.text.circulating(r.value);
      case "runup":
        return t.text.runup(r.value);
      case "squeeze":
        return t.text.squeeze(r.value);
      case "release":
        return t.text.release(r.value);
      case "copyOnly":
      case "cryptoOnly":
        return t.text[r.id];
      case "scaleOut":
        return t.text.scaleOut(r.value);
      case "size":
        return t.text.size(r.value);
      case "other":
        return t.text.other(r.field, valueOf(r.value));
      default:
        return t.text[r.id](r.value);
    }
  };
  return {
    words,
    // The same whether or not the bot uses it, so that a reader finds the line on every bot.
    name,
    // What the line says after its name; words that open with the name do not repeat it.
    detail: (l: Line) => {
      if (!l.rule) return t.unused;
      const said = words(l.rule);
      return said.startsWith(name(l)) ? said.slice(name(l).length).replace(/^[：:\s]+/, "") : said;
    },
  };
}
