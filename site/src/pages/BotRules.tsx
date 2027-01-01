import type { BotOverview, ConfigDescription } from "../api/types";
import { type Rule, compareRules, peersOf, rulesOf } from "../data/rules";
import { useT } from "../i18n/locale";

type Of = { bot_id: string; config: ConfigDescription | null };

function useRules(bot: Of, all: BotOverview[] | null) {
  const t = useT().bots.rules;
  const config = bot.config?.rules;
  if (!config) return null;
  const peers = peersOf(bot, all ?? []);
  const compared = compareRules(
    rulesOf(config),
    peers.flatMap((p) => (p.config?.rules ? [rulesOf(p.config.rules)] : [])),
  );
  return { name: t.strategy[config.side], peers, ...compared };
}

// Under a bot's row: the rules not every bot on its strategy shares, then those most of them have and it does not,
// filled in where it is unlike most. Shared rules are only counted; with no bot to compare with, every rule is shown.
export function RuleTags({ bot, all }: { bot: Of; all: BotOverview[] | null }) {
  const t = useT().bots.rules;
  const text = useRuleText();
  const of = useRules(bot, all);
  if (!of) return null;
  const alone = of.peers.length === 0;
  const shown = of.rules.filter((r) => alone || r.differs).sort((a, b) => Number(b.own) - Number(a.own));
  const same = of.rules.filter((r) => !shown.includes(r));
  return (
    <div className="rules">
      <span>{of.name}</span>
      {shown.map(({ rule, own }) => (
        <span key={text.of(rule)} className={own ? "tag solid on" : "tag"}>
          {text.of(rule)}
        </span>
      ))}
      {of.missing.map((rule) => (
        <span key={text.without(rule)} className="tag solid on">
          {text.without(rule)}
        </span>
      ))}
      {same.length > 0 && (
        <span className="muted">{shown.length + of.missing.length > 0 ? t.alike(same.length) : t.allAlike(same.length)}</span>
      )}
    </div>
  );
}

// Every rule of one bot, with those marked that set it apart.
export function RuleList({ bot, all }: { bot: Of; all: BotOverview[] | null }) {
  const t = useT().bots.rules;
  const text = useRuleText();
  const of = useRules(bot, all);
  if (!of) return null;
  return (
    <div className="rule-list">
      <h3>{t.title(of.name)}</h3>
      <ul>
        {of.rules.map(({ rule, own }) => (
          <li key={text.of(rule)}>
            <span>{text.of(rule)}</span>
            {own && <span className="tag solid on">{t.differs}</span>}
          </li>
        ))}
        {of.missing.map((rule) => (
          <li key={text.without(rule)} className="without">
            <span>{text.without(rule)}</span>
            <span className="tag">{t.othersHave}</span>
          </li>
        ))}
      </ul>
      {/* Without the other bots at hand there is nothing to say about them. */}
      {all && <div className="hint">{of.peers.length > 0 ? t.against(of.peers.map((p) => p.name)) : t.noPeers}</div>}
    </div>
  );
}

function useRuleText() {
  const t = useT().bots.rules;
  return {
    of: (r: Rule): string => {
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
    },
    without: (r: Rule): string => t.without(r.id === "other" ? r.field : t.names[r.id]),
  };
}
