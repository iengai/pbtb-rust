import type { BotOverview, ConfigDescription } from "../api/types";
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

// Under a bot's row: the filters of its strategy, in the same place for each bot, ticked where the bot uses it. Of the
// other settings only those that differ.
export function RuleTicks(props: Props) {
  const t = useT().bots.rules;
  const text = useLineText();
  const of = useChecklist(props);
  if (!of) return null;
  // Against a base they are named above the list.
  const settings = of.base ? [] : of.settings.filter((l) => l.unlike);
  return (
    <div className="rules">
      <Against of={of} records={props.records} />
      <ul className="ticks">
        {of.filters.map((l) => (
          <li key={l.key} className={lineClass(l)} title={text.full(l)}>
            <Tick on={l.rule != null} />
            <span>
              {text.name(l)} <Stage of={of.stage(l)} />
              {l.rule && <small>{text.figures(l.rule)}</small>}
            </span>
          </li>
        ))}
      </ul>
      {settings.length > 0 && (
        <div className="set">
          <span className="muted">{t.otherSettings}</span>
          {settings.map((l) => (
            <span key={l.key} className="tag solid on">
              {text.full(l)}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

// The same list on the bot's own page, in full words and with every setting.
export function RuleList(props: Props) {
  const t = useT().bots.rules;
  const of = useChecklist(props);
  if (!of) return null;
  return (
    <div className="rule-list">
      <Against of={of} records={props.records} />
      <Lines title={t.filters(of.name)} lines={of.filters} stage={of.stage} />
      <div className="hint">{t.stages}</div>
      <Lines title={t.settings} lines={of.settings} />
      {/* Without the other bots at hand there is nothing to say about them. */}
      {!of.base && props.all && <div className="hint">{of.peers.length > 0 ? t.against(of.peers.map((p) => p.name)) : t.noPeers}</div>}
    </div>
  );
}

export function Lines({ title, lines, stage }: { title: string; lines: Line[]; stage?: (l: Line) => ReturnType<typeof stageOf> }) {
  const t = useT().bots.rules;
  const text = useLineText();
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
              {l.unlike && <span className="tag solid on">{l.before === undefined ? t.unlike : l.before ? t.wasOther(text.words(l.before)) : t.added}</span>}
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
  // What follows a filter's name in the bots list; null where the name says it all.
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
