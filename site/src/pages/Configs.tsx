import { type ReactNode, useEffect, useMemo, useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import { Facts, Sea, Seg, type Tick } from "../components/Sea";
import {
  Badge,
  Chips,
  ErrorBanner,
  type HolderBot,
  HolderBots,
  Loading,
  PublicTitle,
  TemplateTags,
  Toast,
  templateTitle,
} from "../components/ui";
import { currentTemplate, fmtCap } from "../chart/showcase";
import { useReplay } from "../chart/useReplay";
import { useNarrow, useRoom } from "../chart/useWidth";
import { depth, rangeOf, yOf } from "../chart/water";
import { exchangeLabel } from "../data/exchange";
import {
  type OverlayTemplate,
  SLOW_EDGE_MS,
  compareEngineLines,
  engineLine,
  isRetired,
  staticData,
  type TemplateSummary,
} from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { isPbtbEngine } from "../data/runtime";
import { recordsOf } from "../data/family";
import { ApplyDialog, AudienceDialog } from "./TemplateDialogs";
import { FamilyTree } from "./TemplateFamily";
import { SORTS, SORT_KEYS, type SortKey, fmtGain, fmtMetric, sortTemplates, tradedLabels, wipedOut } from "./metrics";

// The two classes of the catalogue: published (offered to everyone) and
// retired (`audience: operator`, the operator's account alone). The self-built
// engine's templates are in neither on the operator's page: its option of the
// engine filter shows them by their parent.
type Catalogue = "published" | "retired";
// The engine filter's value for the self-built engine, whatever its line; in the address, so that a template's page
// leads back to it.
const SELF_BUILT = "pbtb";
const POSITION_CLASSES = ["single", "multi"] as const;

// Whether a template passes the exchange and engine-line filters ("all" passes everything).
function inFilters(tpl: { exchange: string; engine: string | null }, exchange: string, engine: string): boolean {
  return (exchange === "all" || tpl.exchange === exchange) && (engine === "all" || engineLine(tpl.engine) === engine);
}

export function Configs() {
  const t = useT();
  const { session } = useAuth();
  const snapshot = useLoad(() => staticData.templates(), "templates");
  // The backtests the public snapshot leaves out, which the API serves to the
  // accounts offered their templates. While they cannot be read, the list
  // draws without them and says so.
  const own = useLoad(
    async () => (session ? (await api.listBacktests()).backtests : []),
    session ? "backtests" : "backtests:none",
  );
  const data = useMemo(
    () => snapshot.data && [...snapshot.data, ...(own.data ?? [])],
    [snapshot.data, own.data],
  );
  const error = snapshot.error ?? own.error;
  const loading = snapshot.loading;
  const reload = () => {
    snapshot.reload();
    own.reload();
  };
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
  // The key the list is sorted by, and whether its own direction is reversed.
  const [sort, setSort] = useState<{ key: SortKey; flip: boolean }>({ key: "gain", flip: false });
  const [picked, setPicked] = useState<string | null>(null);
  const [dialog, setDialog] = useState<"apply" | "audience" | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const navigate = useNavigate();
  const catalogue: Catalogue = operator && tab === "retired" ? "retired" : "published";
  const [params, setParams] = useSearchParams();
  const family = operator && params.get("engine") === SELF_BUILT;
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

  const records = useMemo(() => recordsOf(live.data?.templates ?? []), [live.data]);

  const offered = useMemo(
    () =>
      (data ?? []).map((tpl) => ({ ...tpl, label: records.get(tpl.name)?.internal?.label })).filter(
        (tpl) =>
          !(operator && isPbtbEngine(tpl.engine)) &&
          (liveRetired.get(tpl.name) ?? isRetired(tpl, overlay.data?.published ?? null)) ===
          (catalogue === "retired"),
      ),
    [data, catalogue, liveRetired, overlay.data, records, operator],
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
          .filter((tpl) => !isPbtbEngine(tpl.engine) && (tpl.audience === "operator") === (catalogue === "retired"))
          .map((tpl) => ({
            name: tpl.name,
            title: tpl.title,
            title_zh: tpl.title_zh ?? null,
            label: tpl.internal?.label,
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
      ).sort(compareEngineLines),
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
  // The bots holding each template now. The account's own come from the API;
  // the showcase's from the public files, left out for the operator, whose own
  // bots they are.
  const mine = useLoad(
    async () => (session ? (await api.overview()).bots : []),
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
  const resetFilters = () => {
    setPositions("all");
    setExchange("all");
    setEngine("all");
  };
  // The list is drawn once what decides it has answered: which templates it
  // holds (the role, the account's own backtests, then the live audience or
  // the overlay) and the showcase
  // bots a visitor's rows name, up to the slow-edge deadline. Drawn from the
  // snapshot first, a retired template would show and then leave, moving every
  // one after it. The account's own bots are not waited on; they fill in where
  // their template is.
  const settled =
    data != null &&
    (!session || !me.loading) &&
    !own.loading &&
    (operator ? !live.loading : !overlay.loading) &&
    (operator || !showcase.loading || showcaseLate);

  // Of every engine the filter names, the one whose templates this list leaves out.
  const selfBuilt = [...records.values()].filter((tpl) => isPbtbEngine(tpl.engine)).length;
  const selected = shown.find((tpl) => tpl.name === picked) ?? shown[0] ?? null;
  const count = shown.length + pendingShown.length;
  const direction = SORTS[sort.key].desc !== sort.flip ? "desc" : "asc";

  const tabs = operator && (
    <Seg
      label={t.configs.list.catalogue}
      options={(["published", "retired"] as const).map((v) => ({ v, label: t.configs.list.tabs[v] }))}
      value={tab}
      onChange={(v) => {
        setTab(v);
        resetFilters();
      }}
    />
  );
  const engines = (operator || offeredEngines.length > 1) && (
    <select
      className="pillbtn frost"
      aria-label={t.configs.detail.engine}
      value={family ? SELF_BUILT : engine}
      onChange={(e) => {
        const own = e.target.value === SELF_BUILT;
        if (!own) setEngine(e.target.value);
        if (own !== family) setParams(own ? { engine: SELF_BUILT } : {});
      }}
    >
      <option value="all">{t.configs.list.allEngines}</option>
      {offeredEngines.map((e) => (
        <option key={e} value={e}>
          {e}
        </option>
      ))}
      {operator && <option value={SELF_BUILT}>{t.configs.family.engine}</option>}
    </select>
  );
  const filters = (
    <div className="controls">
      {tabs}
      <Seg
        label={t.configs.detail.positions}
        options={[
          { v: "all", label: t.configs.list.allPositions },
          ...classes.map((c) => ({ v: c as string, label: t.configs.positions[c] })),
        ]}
        value={positions}
        onChange={setPositions}
      />
      {offeredExchanges.length > 1 && (
        <select
          className="pillbtn frost"
          aria-label={t.configs.list.exchange}
          value={exchange}
          onChange={(e) => setExchange(e.target.value)}
        >
          <option value="all">{t.configs.list.allExchanges}</option>
          {offeredExchanges.map((e) => (
            <option key={e} value={e}>
              {exchangeLabel(e)}
            </option>
          ))}
        </select>
      )}
      {engines}
      <select
        className="pillbtn frost"
        aria-label={t.configs.list.sortBy}
        value={sort.key}
        onChange={(e) => setSort({ key: e.target.value as SortKey, flip: false })}
      >
        {SORT_KEYS.map((key) => (
          <option key={key} value={key}>
            {t.configs.list.sorts[key]}
          </option>
        ))}
      </select>
      <button
        type="button"
        className="pillbtn frost"
        aria-label={t.configs.list.direction[direction]}
        title={t.configs.list.direction[direction]}
        onClick={() => setSort({ key: sort.key, flip: !sort.flip })}
      >
        {direction === "desc" ? "↓" : "↑"}
      </button>
    </div>
  );

  if (family) {
    return (
      <>
        <Sea
          height={300}
          zero={230}
          over={
            <div className="over">
              <div className="lead wide">
                <h1>{t.configs.family.title}</h1>
                <div className="sub">{t.configs.family.lead}</div>
              </div>
              <div className="controls">{engines}</div>
            </div>
          }
        />
        <div className="wrap">
          <ErrorBanner error={live.error ?? mine.error} onRetry={() => (live.reload(), mine.reload())} />
          {(live.loading || mine.loading) && !(live.data && mine.data) && <Loading what={t.configs.list.templates} />}
          {live.data && mine.data && <FamilyTree records={records} bots={mine.data} />}
        </div>
      </>
    );
  }

  return (
    <>
      {settled && <Reef templates={shown} selected={selected?.name ?? null} onPick={setPicked} filters={filters} />}
      <div className="wrap">
        <ErrorBanner error={error} onRetry={reload} />
        {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
        {(loading || (data && !settled)) && <Loading what={t.configs.list.templates} />}
        {settled && selected && (
          <Selected
            key={selected.name}
            tpl={selected}
            holders={holders.get(selected.name)}
            actions={
              <>
                {operator && liveRetired.has(selected.name) && (
                  <button type="button" className="btn" onClick={() => setDialog("audience")}>
                    {catalogue === "retired" ? t.configs.audience.publish : t.configs.audience.retire}
                  </button>
                )}
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => (session ? setDialog("apply") : navigate("/"))}
                >
                  {t.configs.detail.applyCta}
                </button>
              </>
            }
          />
        )}
        {settled && (
          <section>
            <div className="sec-head">
              <div>
                <h2>{t.configs.list.all[catalogue]}</h2>
                <span>{t.configs.list.lead(count, offered.length + pending.length)}</span>
              </div>
            </div>
            {count === 0 ? (
              <p className="lede">
                {offered.length + pending.length === 0 ? t.configs.list.empty[catalogue] : t.configs.list.noMatch}
              </p>
            ) : (
              <div className="rows templates">
                <div className="th">
                  <div>{t.configs.detail.templateCol}</div>
                  <div>{t.configs.metric.gain}</div>
                  <div>{t.configs.list.maxDd}</div>
                  <div>{t.configs.metric.sharpe_ratio}</div>
                  <div>{t.configs.detail.minCapital}</div>
                  <div>{t.configs.list.usedBy}</div>
                </div>
                {shown.map((tpl) => (
                  <TemplateRow key={tpl.name} tpl={tpl} holders={holders.get(tpl.name)} />
                ))}
                {pendingShown.map((tpl) => (
                  <PendingRow key={tpl.name} tpl={tpl} holders={holders.get(tpl.name)} />
                ))}
              </div>
            )}
            {engine === "all" && selfBuilt > 0 && (
              <p className="lede">
                <Link to={`?engine=${SELF_BUILT}`}>{t.configs.family.apart(selfBuilt)}</Link>
              </p>
            )}
          </section>
        )}
        {dialog === "apply" && selected && (
          <ApplyDialog
            template={selected}
            onClose={() => setDialog(null)}
            onDone={(msg) => {
              setDialog(null);
              setNotice(msg);
              mine.reload();
            }}
          />
        )}
        {dialog === "audience" && selected && (
          <AudienceDialog
            template={selected}
            retire={catalogue === "published"}
            onClose={() => setDialog(null)}
            onDone={(msg) => {
              setDialog(null);
              setNotice(msg);
              live.reload();
            }}
          />
        )}
      </div>
    </>
  );
}

type Holders = { mine: HolderBot[]; showcase: HolderBot[] } | undefined;

// The heights worth a grid line, as account multiples: a doubling, ten times,
// a halving. Those that would crowd a neighbour in a given picture are dropped.
const MARKS = [
  { m: 1, label: "" },
  { m: 2, label: "+100%" },
  { m: 0.5, label: "−50%" },
  { m: 5, label: "+400%" },
  { m: 10, label: "+900%" },
  { m: 50, label: "+4900%" },
  { m: 0.8, label: "−20%" },
  { m: 0.1, label: "−90%" },
  { m: 1.5, label: "+50%" },
];
const MARK_GAP = 34;

// The catalogue as columns standing in the water: a template's gain above the
// surface and its worst drawdown below, both as multiples of the account on
// one ruler. A wiped-out template has no gain to show, only the drop.
function Reef({
  templates,
  selected,
  onPick,
  filters,
}: {
  templates: TemplateSummary[];
  selected: string | null;
  onPick: (name: string) => void;
  filters: ReactNode;
}) {
  const t = useT();
  const { lang } = useLang();
  const narrow = useNarrow();
  const replay = useReplay(templates.length ? templates.map((tpl) => tpl.name).join(" ") : "");
  const cols = templates.map((tpl) => {
    const wiped = wipedOut(tpl.metrics);
    const gain = tpl.metrics.gain;
    const drawdown = tpl.metrics.drawdown_worst;
    return {
      tpl,
      wiped,
      up: wiped || gain == null ? 0 : depth(gain),
      down: wiped ? depth(0) : drawdown == null ? 0 : depth(1 - drawdown),
      gain: wiped ? t.configs.wipedOut : fmtGain(gain, 0),
      drawdown: drawdown == null ? "" : `−${fmtMetric("drawdown_worst", drawdown)}`,
      title: templateTitle(tpl, lang),
    };
  });
  const [room, clear] = useRoom(narrow ? 330 : 250);
  const top = clear + 30; // the tallest column's figure stands above it
  const height = top + (narrow ? 410 : 500);
  const values = rangeOf(
    cols.flatMap((c) => [c.up, c.down]),
    0.4,
  );
  const y = yOf(values, top, height - 160);
  const best = cols.filter((c) => !c.wiped).sort((a, b) => b.up - a.up)[0];
  const ticks: Tick[] = [];
  for (const { m, label } of MARKS) {
    const v = Math.log2(m);
    const at = y(v);
    if (v < values.lo || v > values.hi || ticks.some((k) => Math.abs(k.y - at) < MARK_GAP)) continue;
    ticks.push({ y: at, label: narrow ? "" : m === 1 ? t.common.sea.surface : label, zero: m === 1 });
  }
  const from = templates.map((tpl) => tpl.start).sort()[0];
  const to = templates.map((tpl) => tpl.end).sort().at(-1);
  const most = Math.max(...cols.map((c) => c.up), 1);

  return (
    <Sea
      height={height}
      zero={y(0)}
      ticks={ticks}
      over={
        <div className="over" ref={room}>
          <div className="lead wide">
            <h1>{best ? t.configs.list.best(best.title, best.gain) : t.configs.list.title}</h1>
            <div className="sub">
              {from && to ? t.configs.list.howToRead(from.slice(0, 7), to.slice(0, 7)) : t.configs.list.noMatch}
            </div>
          </div>
          {filters}
        </div>
      }
    >
      <div className="reef">
        <div className="cols" style={{ minWidth: cols.length * (narrow ? 88 : 96) }}>
          {cols.map((c) => {
            const on = c.tpl.name === selected;
            const crown = y(Math.max(c.up, 0) * replay.f);
            const foot = y(Math.min(c.down, c.up) * replay.f);
            return (
              <button
                key={c.tpl.name}
                type="button"
                className={`col${c.wiped ? " wiped" : ""}`}
                aria-pressed={on}
                aria-label={`${c.title}: ${t.configs.metric.gain} ${c.gain}, ${t.configs.list.maxDd} ${c.drawdown}`}
                onClick={() => onPick(c.tpl.name)}
              >
                <span className="rise" style={{ top: crown, height: y(0) - crown }} />
                <span className="sink" style={{ top: y(0), height: foot - y(0) }} />
                <span
                  className="gain"
                  style={{ bottom: height - crown + 6, fontSize: (narrow ? 16 : 19) + (6 * Math.max(c.up, 0)) / most }}
                >
                  {c.gain}
                </span>
                <span className="dd" style={{ top: foot + 4 }}>
                  {c.drawdown}
                </span>
                <span className="label">
                  {c.title.split(" · ").map((part) => (
                    <span key={part}>{part}</span>
                  ))}
                </span>
              </button>
            );
          })}
        </div>
      </div>
    </Sea>
  );
}

// The picked column in words: its figures, what it traded, and who holds it.
function Selected({ tpl, holders, actions }: { tpl: TemplateSummary; holders: Holders; actions: ReactNode }) {
  const t = useT();
  const { lang } = useLang();
  const wiped = wipedOut(tpl.metrics);
  const to = `/configs/${encodeURIComponent(tpl.name)}`;
  const held = tpl.metrics.position_held_hours_mean;
  return (
    <section className="picked">
      <div className="facts-row">
        <div>
          <h2 className="lg">
            <Link to={to}>{templateTitle(tpl, lang)}</Link>
          </h2>
          <PublicTitle tpl={tpl} />
          <div className="chips">
            <EngineBadge engine={tpl.engine} />
            <Badge>{exchangeLabel(tpl.exchange)}</Badge>
            <TemplateTags tpl={tpl} />
            {wiped && <Badge>{t.configs.liquidatedBadge}</Badge>}
          </div>
        </div>
        <div className="btn-row">
          <Link to={to} className="btn">
            {t.configs.list.open}
          </Link>
          {actions}
        </div>
      </div>
      <Facts
        items={[
          { k: t.configs.metric.gain, v: wiped ? t.configs.wipedOut : fmtGain(tpl.metrics.gain, 0) },
          {
            k: t.configs.list.maxDd,
            v: fmtMetric("drawdown_worst", tpl.metrics.drawdown_worst),
            note: tpl.capital_drawdown && t.configs.list.worstDd(fmtMetric("drawdown_worst", tpl.capital_drawdown.worst)),
          },
          { k: t.configs.metric.sharpe_ratio, v: fmtMetric("sharpe_ratio", tpl.metrics.sharpe_ratio) },
          { k: t.configs.detail.minCapital, v: fmtCap(tpl.starting_balance ?? 0) },
          { k: t.configs.metric.position_held_hours_mean, v: held == null ? "—" : held.toFixed(1) },
        ]}
      />
      <div className="kv">
        <div className="k">{tpl.traded?.length ? t.configs.profile.traded : t.configs.detail.coins}</div>
        <Chips items={tpl.traded?.length ? tradedLabels(tpl.traded) : tpl.coins} max={12} />
        {holders && holders.mine.length > 0 && (
          <>
            <div className="k">{t.configs.list.myBots}</div>
            <HolderBots bots={holders.mine} />
          </>
        )}
        {holders && holders.showcase.length > 0 && (
          <>
            <div className="k">{t.configs.list.showcaseBots}</div>
            <HolderBots bots={holders.showcase} />
          </>
        )}
      </div>
    </section>
  );
}

function Held({ holders }: { holders: Holders }) {
  const all = [...(holders?.mine ?? []), ...(holders?.showcase ?? [])];
  return all.length > 0 ? <HolderBots bots={all} /> : null;
}

function TemplateRow({ tpl, holders }: { tpl: TemplateSummary; holders: Holders }) {
  const t = useT();
  const { lang } = useLang();
  const gain = tpl.metrics.gain;
  // A backtest the engine cut short is an account that got liquidated inside
  // the window; its gain is the balance before the wipe, not a result.
  const wiped = wipedOut(tpl.metrics);
  return (
    <div className="tr">
      <div>
        <Link className="cover" to={`/configs/${encodeURIComponent(tpl.name)}`}>
          {templateTitle(tpl, lang)}
        </Link>
        <PublicTitle tpl={tpl} />
        <div className="hint">
          {[
            engineLine(tpl.engine),
            exchangeLabel(tpl.exchange),
            tpl.positions && t.configs.positions[tpl.positions],
            wiped && t.configs.liquidatedBadge,
          ]
            .filter(Boolean)
            .join(" · ")}
        </div>
      </div>
      <div className={`fig${wiped || (gain ?? 1) < 1 ? " down" : ""}`}>
        {wiped ? t.configs.wipedOut : fmtGain(gain, 0)}
      </div>
      <div className="dd">{fmtMetric("drawdown_worst", tpl.metrics.drawdown_worst)}</div>
      <div className="hide-sm">{fmtMetric("sharpe_ratio", tpl.metrics.sharpe_ratio)}</div>
      <div className="hide-sm">{fmtCap(tpl.starting_balance ?? 0)}</div>
      <div className="held">
        <Held holders={holders} />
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
function PendingRow({ tpl, holders }: { tpl: OverlayTemplate; holders: Holders }) {
  const t = useT();
  const { lang } = useLang();
  return (
    <div className="tr">
      <div>
        <Link className="cover" to={`/configs/${encodeURIComponent(tpl.name)}`}>
          {templateTitle(tpl, lang)}
        </Link>
        <PublicTitle tpl={tpl} />
        <div className="hint">{[engineLine(tpl.engine), exchangeLabel(tpl.exchange)].filter(Boolean).join(" · ")}</div>
      </div>
      <div className="fig none" title={t.configs.noBacktestNote}>
        {t.configs.noBacktestBadge}
      </div>
      <div className="dd" />
      <div className="hide-sm" />
      <div className="hide-sm" />
      <div className="held">
        <Held holders={holders} />
      </div>
    </div>
  );
}
