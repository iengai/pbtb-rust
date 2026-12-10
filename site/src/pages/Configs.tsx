import { useEffect, useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import {
  Badge,
  Chips,
  ErrorBanner,
  type HolderBot,
  HolderBots,
  Loading,
  Sparkline,
  TemplateTags,
  templateTitle,
} from "../components/ui";
import { currentTemplate } from "../chart/showcase";
import { exchangeLabel } from "../data/exchange";
import {
  type OverlayTemplate,
  SLOW_EDGE_MS,
  engineLine,
  isRetired,
  staticData,
  type TemplateSummary,
} from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { SORTS, SORT_KEYS, type SortKey, fmtGain, fmtMetric, sortTemplates, tradedLabels, wipedOut } from "./metrics";

// The two classes of the catalogue: published (offered to everyone) and
// retired (`audience: operator`, the operator's account alone).
type Catalogue = "published" | "retired";
const POSITION_CLASSES = ["single", "multi"] as const;

// Whether a template passes the exchange and engine-line filters ("all" passes everything).
function inFilters(tpl: { exchange: string; engine: string | null }, exchange: string, engine: string): boolean {
  return (exchange === "all" || tpl.exchange === exchange) && (engine === "all" || engineLine(tpl.engine) === engine);
}

export function Configs() {
  const t = useT();
  const { session } = useAuth();
  const { data, error, loading, reload } = useLoad(() => staticData.templates(), "templates");
  // Whose catalogue this is: the operator's account is offered the retired
  // templates under their own tab, anyone else (a member, a visitor, a session
  // the API knows no account for) the published ones alone.
  const me = useLoad(() => (session ? api.me() : Promise.resolve(null)), session ? "me" : "me:none");
  const operator = me.data?.role === "operator";
  const [tab, setTab] = useState<Catalogue>("published");
  // The list's first split: templates that hold one position at a time, and those that hold several.
  const [positions, setPositions] = useState<string>("all");
  // A template is made for one exchange and applies to that exchange's bots
  // alone, so the list splits by it once it holds more than one.
  const [exchange, setExchange] = useState<string>("all");
  // The engine line (`v8`, `v9`): a template runs on the line it was proven on.
  const [engine, setEngine] = useState<string>("all");
  // The key the list is sorted by, and whether its own direction is reversed:
  // a second press on the chosen key turns the list around.
  const [sort, setSort] = useState<{ key: SortKey; flip: boolean }>({ key: "gain", flip: false });
  const catalogue: Catalogue = operator ? tab : "published";
  // Each template's audience: the operator's tabs read it live from the API,
  // so a retire or publish shows at once; everyone else's list reads the public
  // overlay the switch rewrites, and the committed snapshot while there is none.
  const live = useLoad(
    () => (operator ? api.listTemplates() : Promise.resolve(null)),
    operator ? "templates:live" : "templates:live:none",
  );
  const overlay = useLoad(
    () => (operator ? Promise.resolve(null) : staticData.templatesOverlay()),
    operator ? "templates:published:none" : "templates:published",
  );
  const liveRetired = useMemo(
    () => new Map((live.data?.templates ?? []).map((tpl) => [tpl.name, tpl.audience === "operator"])),
    [live.data],
  );

  const offered = useMemo(
    () =>
      (data ?? []).filter(
        (tpl) =>
          (liveRetired.get(tpl.name) ?? isRetired(tpl, overlay.data?.published ?? null)) ===
          (catalogue === "retired"),
      ),
    [data, catalogue, liveRetired, overlay.data],
  );
  // The templates of this catalogue the snapshot holds no backtest of: a
  // publish reaches the list at once (the operator's, from the API) or within
  // the overlay's cache (everyone else's), not at the next snapshot rebuild,
  // and a template on an engine line the pipeline cannot run is listed at all.
  const pending = useMemo((): OverlayTemplate[] => {
    if (!data) return [];
    const backtested = new Set(data.map((tpl) => tpl.name));
    const described: OverlayTemplate[] = operator
      ? (live.data?.templates ?? [])
          .filter((tpl) => (tpl.audience === "operator") === (catalogue === "retired"))
          .map((tpl) => ({
            name: tpl.name,
            title: tpl.title,
            title_zh: tpl.title_zh ?? null,
            engine: tpl.engine ?? null,
            exchange: tpl.exchange,
          }))
      : catalogue === "published"
        ? (overlay.data?.templates ?? []).filter((tpl) => overlay.data?.published.has(tpl.name))
        : [];
    return described.filter((tpl) => !backtested.has(tpl.name));
  }, [data, operator, live.data, overlay.data, catalogue]);
  const classes = useMemo(
    () => POSITION_CLASSES.filter((c) => offered.some((tpl) => tpl.positions === c)),
    [offered],
  );
  const offeredExchanges = useMemo(
    () => Array.from(new Set([...offered, ...pending].map((tpl) => tpl.exchange))).sort(),
    [offered, pending],
  );
  const offeredEngines = useMemo(
    () =>
      Array.from(
        new Set([...offered, ...pending].map((tpl) => engineLine(tpl.engine)).filter((e) => e != null)),
      ).sort((a, b) => Number(a.slice(1)) - Number(b.slice(1))),
    [offered, pending],
  );

  const shown = useMemo(
    () =>
      sortTemplates(
        offered.filter(
          (tpl) => (positions === "all" || tpl.positions === positions) && inFilters(tpl, exchange, engine),
        ),
        sort.key,
        sort.flip,
      ),
    [offered, positions, exchange, engine, sort],
  );
  // A template without a backtest has no position class on record, so a position filter leaves it
  // out; it follows the sort's order nowhere and comes after the backtested ones.
  const pendingShown = positions === "all" ? pending.filter((tpl) => inFilters(tpl, exchange, engine)) : [];
  // The bots holding each template now. The account's own come from the API,
  // one read per bot since the list carries no config; the showcase's from the
  // public files, left out for the operator, whose own bots they are.
  const mine = useLoad(
    async () => {
      if (!session) return [];
      const { bots } = await api.listBots();
      // A bot whose read fails (deleted since the list, a 5xx) is left out alone.
      const read = await Promise.all(bots.map((b) => api.getBot(b.bot_id).catch(() => null)));
      return read.filter((b) => b != null);
    },
    session ? "bots:configs" : "bots:configs:none",
  );
  const showcase = useLoad(() => staticData.showcaseBots(), "showcase:bots");
  // The showcase bots are waited on no longer than the overlay is: past that
  // the list draws and their row fills in when they come.
  const [showcaseLate, setShowcaseLate] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setShowcaseLate(true), SLOW_EDGE_MS);
    return () => clearTimeout(timer);
  }, []);
  const holders = useMemo(() => {
    const by = new Map<string, { mine: HolderBot[]; showcase: HolderBot[] }>();
    const at = (name: string) => by.get(name) ?? by.set(name, { mine: [], showcase: [] }).get(name)!;
    for (const b of mine.data ?? []) {
      if (!b.config) continue;
      at(b.config.template_name).mine.push({
        key: b.bot_id,
        name: b.name,
        to: `/bots/${encodeURIComponent(b.bot_id)}`,
        phase: b.phase,
        mine: true,
      });
    }
    // A session's role is not known until `GET /me` settles; one it fails for
    // is a visitor's.
    const visitor = session ? !me.loading && !operator : true;
    for (const b of visitor ? (showcase.data ?? []) : []) {
      const name = currentTemplate(b);
      if (name) at(name).showcase.push({ key: b.id, name: b.name, to: `/p/bots/${encodeURIComponent(b.id)}`, mine: false });
    }
    return by;
  }, [mine.data, showcase.data, operator, session, me.loading]);
  const exchanges = Array.from(new Set(shown.map((tpl) => tpl.exchange))).join(", ");
  const resetFilters = () => {
    setPositions("all");
    setExchange("all");
    setEngine("all");
  };
  // The list is drawn once what decides it has answered: which templates it
  // holds (the role, then the live audience or the overlay) and the showcase
  // bots a visitor's cards name, up to the slow-edge deadline. Drawn from the
  // snapshot first, a retired template would show and then leave, moving every
  // card after it. The account's own bots are not waited on; their row fills
  // in under the cards.
  const settled =
    data != null &&
    (!session || !me.loading) &&
    (operator ? !live.loading : !overlay.loading) &&
    (operator || !showcase.loading || showcaseLate);

  return (
    <>
      <div className="page-head">
        <div>
          <h1>{t.configs.list.title}</h1>
          <div className="sub">{settled
              ? t.configs.list.lead(shown.length + pendingShown.length, offered.length + pending.length, exchanges)
              : " "}</div>
        </div>
        <div style={{ display: "flex", gap: 10, flexWrap: "wrap" }}>
          {operator && (
            <div className="ranges" role="tablist">
              {(["published", "retired"] as const).map((c) => (
                <button
                  key={c}
                  type="button"
                  role="tab"
                  aria-selected={tab === c}
                  className={`range${tab === c ? " on" : ""}`}
                  onClick={() => {
                    setTab(c);
                    resetFilters();
                  }}
                >
                  {t.configs.list.tabs[c]}
                </button>
              ))}
            </div>
          )}
          {offeredExchanges.length > 1 && (
            <div className="ranges">
              <button
                type="button"
                className={`range${exchange === "all" ? " on" : ""}`}
                onClick={() => setExchange("all")}
              >
                {t.configs.list.allExchanges}
              </button>
              {offeredExchanges.map((e) => (
                <button
                  key={e}
                  type="button"
                  className={`range${exchange === e ? " on" : ""}`}
                  onClick={() => setExchange(e)}
                >
                  {exchangeLabel(e)}
                </button>
              ))}
            </div>
          )}
          {offeredEngines.length > 1 && (
            <div className="ranges">
              <button
                type="button"
                className={`range${engine === "all" ? " on" : ""}`}
                onClick={() => setEngine("all")}
              >
                {t.configs.list.allEngines}
              </button>
              {offeredEngines.map((e) => (
                <button
                  key={e}
                  type="button"
                  className={`range${engine === e ? " on" : ""}`}
                  onClick={() => setEngine(e)}
                >
                  {e}
                </button>
              ))}
            </div>
          )}
          <div className="ranges">
            <button
              type="button"
              className={`range${positions === "all" ? " on" : ""}`}
              onClick={() => setPositions("all")}
            >
              {t.configs.list.allPositions}
            </button>
            {classes.map((c) => (
              <button
                key={c}
                type="button"
                className={`range${positions === c ? " on" : ""}`}
                onClick={() => setPositions(c)}
              >
                {t.configs.positions[c]}
              </button>
            ))}
          </div>
          <div className="ranges" role="group" aria-label={t.configs.list.sortBy}>
            {SORT_KEYS.map((key) => {
              const on = sort.key === key;
              return (
                <button
                  key={key}
                  type="button"
                  aria-pressed={on}
                  className={`range${on ? " on" : ""}`}
                  onClick={() => setSort({ key, flip: on && !sort.flip })}
                >
                  {t.configs.list.sorts[key]}
                  {on && (SORTS[key].desc !== sort.flip ? " ↓" : " ↑")}
                </button>
              );
            })}
          </div>
        </div>
      </div>
      <ErrorBanner error={error} onRetry={reload} />
      {(loading || (data && !settled)) && <Loading what={t.configs.list.templates} />}
      {settled && (
        <div className="cards">
          {shown.map((tpl) => (
            <TemplateCard key={tpl.name} tpl={tpl} holders={holders.get(tpl.name)} />
          ))}
          {pendingShown.map((tpl) => (
            <PendingCard key={tpl.name} tpl={tpl} holders={holders.get(tpl.name)} />
          ))}
          {shown.length + pendingShown.length === 0 && <div className="msg">{t.configs.list.empty[catalogue]}</div>}
        </div>
      )}
    </>
  );
}

function TemplateCard({
  tpl,
  holders,
}: {
  tpl: TemplateSummary;
  holders: { mine: HolderBot[]; showcase: HolderBot[] } | undefined;
}) {
  const t = useT();
  const { lang } = useLang();
  const gain = tpl.metrics.gain;
  // A backtest the engine cut short is an account that got liquidated inside
  // the window; its gain is the balance before the wipe, not a result.
  const wiped = wipedOut(tpl.metrics);
  return (
    <div className="tcard">
      <div className="head">
        <div className="name">
          <Link to={`/configs/${encodeURIComponent(tpl.name)}`}>{templateTitle(tpl, lang)}</Link>
        </div>
        {wiped && <Badge>{t.configs.liquidatedBadge}</Badge>}
        <EngineBadge engine={tpl.engine} />
        <TemplateTags tpl={tpl} />
      </div>
      <div className="mid">
        <div className="stats">
          <div>
            <div className="k">{t.configs.metric.gain}</div>
            <div className="v" style={{ color: !wiped && gain != null && gain >= 1 ? "var(--pnl)" : "var(--pnl-neg)" }}>
              {wiped ? t.configs.wipedOut : fmtGain(gain, 0)}
            </div>
          </div>
          <div>
            <div className="k">{t.configs.list.maxDd}</div>
            <div className="v">{fmtMetric("drawdown_worst", tpl.metrics.drawdown_worst)}</div>
            {tpl.capital_drawdown && (
              <div className="hint">
                {t.configs.list.worstDd(fmtMetric("drawdown_worst", tpl.capital_drawdown.worst))}
              </div>
            )}
          </div>
          <div>
            <div className="k">{t.configs.metric.sharpe_ratio}</div>
            <div className="v">{fmtMetric("sharpe_ratio", tpl.metrics.sharpe_ratio)}</div>
          </div>
        </div>
        <TemplateSpark name={tpl.name} up={gain == null || gain >= 1} />
      </div>
      {/* What it traded when the backtest says so, else the basket it may trade. */}
      {/* A card summarises: the +N stands for coins the template's page lists
          in full, where the capital profile shows every one uncapped. */}
      <Chips items={tpl.traded?.length ? tradedLabels(tpl.traded) : tpl.coins} max={5} tight />
      {holders && holders.mine.length > 0 && <HolderBots bots={holders.mine} label={t.configs.list.myBots} />}
      {holders && holders.showcase.length > 0 && (
        <HolderBots bots={holders.showcase} label={t.configs.list.showcaseBots} />
      )}
      <div className="hint">
        <span className="mono">{tpl.name}</span>
        <br />
        {t.configs.list.backtestRange(tpl.start.slice(0, 7), tpl.end.slice(0, 7), tpl.exchange)}
      </div>
    </div>
  );
}

function EngineBadge({ engine }: { engine: string | null | undefined }) {
  const line = engineLine(engine);
  return line ? <Badge>{line}</Badge> : null;
}

// A published template the snapshot holds no backtest of: what the overlay or
// the API says of it, and where it is held, without a number.
function PendingCard({
  tpl,
  holders,
}: {
  tpl: OverlayTemplate;
  holders: { mine: HolderBot[]; showcase: HolderBot[] } | undefined;
}) {
  const t = useT();
  const { lang } = useLang();
  return (
    <div className="tcard">
      <div className="head">
        <div className="name">
          <Link to={`/configs/${encodeURIComponent(tpl.name)}`}>{templateTitle(tpl, lang)}</Link>
        </div>
        <EngineBadge engine={tpl.engine} />
        <Badge>{t.configs.noBacktestBadge}</Badge>
      </div>
      <div className="hint">{t.configs.noBacktestNote}</div>
      {holders && holders.mine.length > 0 && <HolderBots bots={holders.mine} label={t.configs.list.myBots} />}
      {holders && holders.showcase.length > 0 && (
        <HolderBots bots={holders.showcase} label={t.configs.list.showcaseBots} />
      )}
      <div className="hint">
        <span className="mono">{tpl.name}</span>
        <br />
        {exchangeLabel(tpl.exchange)}
      </div>
    </div>
  );
}

// The card's sparkline comes from the template's own file, fetched lazily per
// card so the index stays small.
function TemplateSpark({ name, up }: { name: string; up: boolean }) {
  const { data } = useLoad(() => staticData.template(name), `template:${name}`);
  if (!data) return <div style={{ width: 100, height: 30 }} />;
  return <Sparkline pts={data.points.map((p) => ({ ts: p.ts, v: p.equity }))} up={up} w={100} h={30} />;
}
