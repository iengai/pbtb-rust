import type { BotOverview, ConfigDescription } from "../api/types";
import { Check } from "../components/icons";
import { type Line, type Rule, checklist, peersOf, rulesOf } from "../data/rules";
import { useT } from "../i18n/locale";

type Of = { bot_id: string; config: ConfigDescription | null };

function useChecklist(bot: Of, all: BotOverview[] | null) {
  const t = useT().bots.rules;
  const config = bot.config?.rules;
  if (!config) return null;
  const peers = peersOf(bot, all ?? []);
  const others = peers.flatMap((p) => (p.config?.rules ? [rulesOf(p.config.rules)] : []));
  return { name: t.strategy[config.side], peers, ...checklist(rulesOf(config), others) };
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

// Under a bot's row: the filters of its strategy, in the same place for each bot, ticked where the bot uses it. Of the
// other settings only those unlike most of its siblings'.
export function RuleTicks({ bot, all }: { bot: Of; all: BotOverview[] | null }) {
  const t = useT().bots.rules;
  const text = useLineText();
  const of = useChecklist(bot, all);
  if (!of) return null;
  const settings = of.settings.filter((l) => l.unlike);
  return (
    <div className="rules">
      <ul className="ticks">
        {of.filters.map((l) => (
          <li key={l.key} className={lineClass(l)} title={text.full(l)}>
            <Tick on={l.rule != null} />
            <span>{text.short(l)}</span>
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
export function RuleList({ bot, all }: { bot: Of; all: BotOverview[] | null }) {
  const t = useT().bots.rules;
  const text = useLineText();
  const of = useChecklist(bot, all);
  if (!of) return null;
  const list = (title: string, lines: Line[]) => (
    <>
      <h3>{title}</h3>
      <ul>
        {lines.map((l) => (
          <li key={l.key} className={lineClass(l)}>
            <Tick on={l.rule != null} />
            <span>{text.full(l)}</span>
            {l.unlike && <span className="tag solid on">{t.unlike}</span>}
          </li>
        ))}
      </ul>
    </>
  );
  return (
    <div className="rule-list">
      {list(t.filters(of.name), of.filters)}
      {list(t.settings, of.settings)}
      {/* Without the other bots at hand there is nothing to say about them. */}
      {all && <div className="hint">{of.peers.length > 0 ? t.against(of.peers.map((p) => p.name)) : t.noPeers}</div>}
    </div>
  );
}

function useLineText() {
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
        return t.text.other(r.field, typeof r.value === "object" ? JSON.stringify(r.value) : String(r.value));
      default:
        return t.text[r.id](r.value);
    }
  };
  return {
    full: (l: Line) => (l.rule ? words(l.rule) : t.without(name(l))),
    short: (l: Line): string => {
      const r = l.rule;
      if (!r) return name(l);
      switch (r.id) {
        case "change24h":
        case "belowAth":
        case "turnover":
        case "oiRise4h":
        case "cooldown":
          return t.short[r.id](r.value);
        case "squeeze":
          return t.short.squeeze(r.value);
        case "release":
          return t.short.release(r.value);
        default:
          return words(r);
      }
    },
  };
}
