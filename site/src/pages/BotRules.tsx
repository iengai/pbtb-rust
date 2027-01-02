import type { BotOverview, ConfigDescription, Fork } from "../api/types";
import { Check } from "../components/icons";
import { type Records, baseOf, changed } from "../data/family";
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

// The sentence a family is read for: what this bot changes from the template its own was made from.
function Against({ of, records }: { of: NonNullable<ReturnType<typeof useChecklist>>; records: Records }) {
  const t = useT().bots.rules;
  const { lang } = useLang();
  const text = useLineText();
  const { base, template, edited } = of;
  if (!base && !edited) return null;
  const lines = base ? changed(of) : [];
  const fork = base?.parent ? template?.internal?.fork?.kind : undefined;
  const lead = () => {
    if (!base || !fork) return t.isParent;
    const parent = recordName(base.tpl, lang);
    if (lines.length === 0) return t.sameAsParent(parent);
    return fork === "next" ? t.fromLast(parent) : t.fromParent(parent);
  };
  return (
    <div className="set">
      {base && <span className="muted">{lead()}</span>}
      {lines.map((l) => (
        <span key={l.key} className="tag solid on">
          {text.change(l)}
        </span>
      ))}
      {fork === "variant" && lines.length !== 1 && <span className="tag">{t.apart(lines.length)}</span>}
      {edited && <span className="tag">{t.edited}</span>}
      {template && <MarkTags tpl={template} records={records} />}
    </div>
  );
}

// What sets a line apart from the base's: on an experiment, the variable it controls.
function useDiffText(fork: Fork["kind"] | undefined) {
  const t = useT().bots.rules;
  const text = useLineText();
  return (l: Line): string | null => {
    if (!l.unlike) return null;
    if (l.before === undefined) return t.unlike;
    const what = !l.before ? t.added : l.rule ? t.wasOther(text.words(l.before)) : t.removed(text.words(l.before));
    return fork === "variant" ? t.variable(what) : what;
  };
}

// A template's checklist in the tree: every line in the same place on each template of a family, ticked where the template
// uses it. Without a fork the template is the one the others are held against, and nothing on it is marked.
export function TemplateTicks({ list, fork, stage }: { list: ReturnType<typeof checklist>; fork?: Fork["kind"]; stage: (l: Line) => ReturnType<typeof stageOf> }) {
  const t = useT().bots.rules;
  const text = useLineText();
  const diff = useDiffText(fork);
  const grid = (title: string, lines: Line[], staged: boolean) => (
    <>
      <div className="hint">{title}</div>
      <ul className="ticks">
        {lines.map((l) => (
          <li key={l.key} className={lineClass(l)} title={text.full(l)}>
            <Tick on={l.rule != null} />
            <span>
              {text.name(l)} {staged && <Stage of={stage(l)} />}
              {l.rule && <small>{staged ? text.figures(l.rule) : text.detail(l)}</small>}
              {l.unlike && <small className="diff">{diff(l)}</small>}
            </span>
          </li>
        ))}
      </ul>
    </>
  );
  return (
    <div className="rules">
      {grid(t.filterLines, list.filters, true)}
      {grid(t.settings, list.settings, false)}
    </div>
  );
}

// A bot's checklist on its own page, in full words.
export function RuleList(props: Props) {
  const t = useT().bots.rules;
  const of = useChecklist(props);
  if (!of) return null;
  const fork = of.template?.internal?.fork?.kind;
  return (
    <div className="rule-list">
      <Against of={of} records={props.records} />
      <Lines title={t.filters(of.name)} lines={of.filters} stage={of.stage} fork={fork} />
      <div className="hint">{t.stages}</div>
      <Lines title={t.settings} lines={of.settings} fork={fork} />
      {/* Without the other bots at hand there is nothing to say about them. */}
      {!of.base && props.all && <div className="hint">{of.peers.length > 0 ? t.against(of.peers.map((p) => p.name)) : t.noPeers}</div>}
    </div>
  );
}

type LinesProps = { title: string; lines: Line[]; fork?: Fork["kind"]; stage?: (l: Line) => ReturnType<typeof stageOf> };

export function Lines({ title, lines, fork, stage }: LinesProps) {
  const text = useLineText();
  const diff = useDiffText(fork);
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
  // What follows a filter's name in the tree of templates; null where the name says it all.
  const figures = (r: Rule): string | null => {
    switch (r.id) {
      case "change24h":
      case "belowAth":
      case "turnover":
      case "oiRise4h":
      case "cooldown":
        return t.figures[r.id](r.value);
      case "onlyCoins":
      case "notCoins":
        return t.figures.coins(r.value);
      case "runup":
        return t.figures.runup(r.value);
      case "circulating":
        return t.figures.circulating(r.value);
      case "squeeze":
        return t.figures.squeeze(r.value);
      case "release":
        return t.figures.release(r.value);
      case "other":
        return valueOf(r.value);
      default:
        return null;
    }
  };
  const full = (l: Line) => (l.rule ? words(l.rule) : t.without(name(l)));
  return {
    words,
    // A line that differs from its base, as what was done to the base.
    change: (l: Line) => {
      if (!l.before) return t.plus(full(l));
      return l.rule ? t.instead(full(l), words(l.before)) : t.minus(words(l.before));
    },
    // The same whether or not the bot uses it, so that a reader finds the line on every bot.
    name,
    figures,
    full,
    // What the line says after its name; words that open with the name do not repeat it.
    detail: (l: Line) => {
      if (!l.rule) return t.unused;
      const said = words(l.rule);
      return said.startsWith(name(l)) ? said.slice(name(l).length).replace(/^[：:\s]+/, "") : said;
    },
  };
}
