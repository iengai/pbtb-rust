import { type CSSProperties, useCallback, useEffect, useMemo, useState } from "react";
import { Link, useLocation, useNavigate, useParams } from "react-router-dom";
import { api, isRetryConflict } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotDetail as Detail, TemplateListing } from "../api/types";
import { ChartCaption, ConfigStrip, CurveSea, useRangeLabel } from "../chart/ReturnSea";
import {
  type BotReturnSeries,
  type ChartWindow,
  RANGES,
  fmtDate,
  fmtMoney,
  currentSince,
  runDays,
  selectWindow,
} from "../chart/returnCurve";
import { useScrub } from "../chart/useReplay";
import { monthlyReturns, signed } from "../chart/water";
import { External, Play, Restart, Stop, Trash } from "../components/icons";
import { BackLink, Facts } from "../components/Sea";
import {
  AccountBadge,
  Badge,
  Chips,
  ErrorBanner,
  Loading,
  Modal,
  Pill,
  Status,
  Toast,
  engineLabel,
  relativeTime,
  PublicTitle,
  publicTitle,
  templateTitle,
} from "../components/ui";
import { exchangeLabel, exchangeLink } from "../data/exchange";
import { isPbtbEngine, runtimeLabel } from "../data/runtime";
import { staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { AccountDesk } from "./AccountDesk";
import { BotRail, useFleet } from "./BotFleet";
import { RuleList } from "./BotRules";
import { DailyPnl } from "./DailyPnl";
import { labelled, recordName, useRecords } from "./TemplateFamily";
import { PaidInLead, useDrawnSeries } from "./OpenPnl";
import { GoLiveDialog } from "./GoLive";
import { FillSums, LiveFillsCard, PaperFillsCard } from "./PaperFills";
import { RailGrip, useRailWidth } from "./RailGrip";
import { loadLiveFills, loadPaperAccount, loadPaperFills, loadRealAccount, loadReturns } from "./returnsApi";
import { statusOf } from "../data/status";

const POLL_MS = 15_000;
const FILLS_POLL_MS = 60_000;
const REAL_ACCOUNT_POLL_MS = 60_000;

type Dialog = "stop" | "restart" | "goLive" | "delete" | "template" | "sides" | "runtime" | "leader" | null;

// One page instance per bot: moving to another bot drops what was loaded for
// the last one, so its name and account never stand over the new bot's buttons.
export function BotDetail() {
  const { id = "" } = useParams();
  const [width, setWidth] = useRailWidth();
  return (
    <div className="with-rail" style={{ "--rail": `${width}px` } as CSSProperties}>
      <BotRail id={id}>
        <RailGrip width={width} onWidth={setWidth} />
      </BotRail>
      <div>
        <BotPage key={id} id={id} />
      </div>
    </div>
  );
}

function BotPage({ id }: { id: string }) {
  const { state } = useLocation() as { state: { notice?: string } | null };
  const navigate = useNavigate();
  const bot = useLoad(() => api.getBot(id), `bot:${id}`, POLL_MS);
  // Asked for beside the bot rather than after it, so a slow connection waits
  // once. Whether the bot is paper is only known from its own answer: the
  // records of the other kind are refused with 409, and not asked for again.
  const real = bot.data?.paper === false;
  const paper = bot.data?.paper === true;
  const trades = useLoad(() => (paper ? Promise.resolve(null) : loadLiveFills(id)), `live-fills:${id}`, FILLS_POLL_MS);
  const fills = useLoad(() => (real ? Promise.resolve(null) : loadPaperFills(id)), `paper-fills:${id}`, FILLS_POLL_MS);
  const account = useLoad(() => (real ? Promise.resolve(null) : loadPaperAccount(id)), `paper-account:${id}`, POLL_MS);
  // This one reads all of the caller's bots, so it waits until the bot is known to need it.
  const held = useLoad(() => (real ? loadRealAccount(id) : Promise.resolve(null)), `account:${id}:${real}`, REAL_ACCOUNT_POLL_MS);
  // The published backtests' index: the bot's template links to its page when
  // the index holds one.
  const catalog = useLoad(() => staticData.templates(), "templates:titles");
  const [fetched, setSeries] = useState<BotReturnSeries | null | undefined>(undefined);
  // What the list already holds of this bot stands in until its own answers arrive.
  const { data: fleet, accounts, range, setRange, refresh, drop } = useFleet();
  const records = useRecords(fleet);
  const row = accounts.data?.find((a) => a.bot_id === id);
  const listed = fleet?.find((b) => b.bot_id === id);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [chart, setChart] = useState<string | null>(null);
  const action = useAction();
  const scrub = useScrub();
  const { lang } = useLang();
  const t = useT();
  const rangeLabel = useRangeLabel();
  const [notice, setNotice] = useState<string | null>(state?.notice ?? null);

  // A strategy carries its side as the API's raw enum value.
  const sideLabel = (side: string) =>
    side === "long" ? t.bots.long : side === "short" ? t.bots.short : side;

  useEffect(() => {
    if (!id) return;
    let alive = true;
    setSeries(undefined);
    loadReturns(id)
      .catch(() => null)
      .then((s) => alive && setSeries(s));
    return () => {
      alive = false;
    };
  }, [id]);

  const close = useCallback(() => setDialog(null), []);
  const done = useCallback(
    (msg: string | null) => {
      setDialog(null);
      setNotice(msg);
      bot.reload();
      refresh();
    },
    [bot, refresh],
  );

  const d = bot.data;
  const head = d ?? listed;
  // The list keeps its curves up while the page stays open, so the newer of the two is drawn.
  const kept = listed?.returns;
  const series = kept && (kept.generated_at ?? 0) > (fetched?.generated_at ?? 0) ? kept : (fetched ?? kept ?? fetched);
  const drawn = useDrawnSeries(series, row);
  const win = useMemo<ChartWindow | null>(() => (drawn ? selectWindow(drawn, range) : null), [drawn, range]);
  const ok = win?.kind === "ok" ? win : null;
  const label = rangeLabel(ok ? ok.stats.label : { kind: "range", k: RANGES[range]!.k });
  const status = head ? statusOf(head) : null;
  const leaderPage = d?.paper ? exchangeLink(d.leader_url, d.exchange) : null;
  const config = d?.config;
  // A stopped bot's config ran until its task was last seen.
  const ranUntil = status === "off" || status === "alarm" ? (d?.observed_at ?? null) : Date.now() / 1000;
  const since = config ? currentSince(series, config) : null;
  const ranDays = since == null ? null : runDays({ since, until: null }, ranUntil);
  const record = records.get(config?.template_name ?? "");
  const configPage = record != null || catalog.data?.some((tpl) => tpl.name === config?.template_name);
  const configTitle = config
    ? templateTitle({ ...(record ?? config), name: config.template_name, label: record?.internal?.label }, lang)
    : null;

  // The public catalogue leaves out the operator's own and retired templates, so a name comes from the record or the bot's own config first.
  const nameOf = (id: string) => {
    const known = records.get(id);
    if (known) return { label: recordName(known, lang), href: `/configs/${encodeURIComponent(id)}` };
    if (id !== config?.template_name || !configTitle) return null;
    return { label: configTitle, href: configPage ? `/configs/${encodeURIComponent(id)}` : null };
  };

  const start = () =>
    action.run(async () => {
      const r = await api.startBot(id);
      done(
        r.status === "started"
          ? t.bots.detail.startRequested
          : r.status === "already_running"
            ? t.bots.detail.alreadyRunning
            : t.bots.detail.alreadyStarting,
      );
    });

  const performance = d && (
    <Facts
      items={[
        { k: t.bots.detail.netPnlTile(label), v: ok ? fmtMoney(ok.stats.pnl, ok.quote) : "—" },
        {
          k: t.bots.detail.maxDrawdownTile(label),
          v: ok ? signed(ok.stats.maxDrawdown) : "—",
        },
        { k: t.returns.tile.peak, v: ok ? signed(ok.stats.peak) : "—" },
        ...(ok?.stats.totalPnl != null ? [{ k: t.returns.tile.totalPnl, v: fmtMoney(ok.stats.totalPnl, ok.quote) }] : []),
        { k: t.bots.detail.leverage, v: config?.leverage != null ? `${config.leverage}x` : "—" },
        { k: t.bots.detail.configSwitches, v: series?.config_switches?.length ?? "—" },
      ]}
    />
  );
  const buttons = d && (
    <div className="btn-row">
      {leaderPage && (
        <a className="btn" href={leaderPage} target="_blank" rel="noopener noreferrer">
          {t.bots.leader.open(exchangeLabel(d.exchange))}
          <External />
        </a>
      )}
      {d.paper && (
        <button type="button" className="btn" onClick={() => setDialog("goLive")} disabled={!config || action.busy}>
          {t.bots.goLive.open}
        </button>
      )}
      <button type="button" className="btn danger" onClick={() => setDialog("stop")} disabled={action.busy}>
        <Stop />
        {t.bots.detail.stopBot}
      </button>
      <button type="button" className="btn" onClick={() => setDialog("restart")} disabled={action.busy}>
        <Restart />
        {t.bots.detail.restartBot}
      </button>
      {status !== "alarm" && (
        <button type="button" className="btn primary" onClick={() => void start()} disabled={action.busy}>
          <Play />
          {t.bots.detail.runBot}
        </button>
      )}
    </div>
  );
  const configuration = d && (
    <section>
      {config ? (
        <>
          <div className="cfg-name" title={config.template_name}>
            {/* A template the catalogue holds no backtest of has no page to open. */}
            {configPage ? (
              <Link to={`/configs/${encodeURIComponent(config.template_name)}`}>{configTitle}</Link>
            ) : (
              configTitle
            )}
            {config.template_version && <Badge>{engineLabel(config.template_version)}</Badge>}
          </div>
          {record && <PublicTitle tpl={labelled(record)} />}
          <div className="btn-row" style={{ margin: "14px 0 18px" }}>
            <Pill tone={config.sides.long ? "ok" : undefined}>
              {t.bots.detail.sidePillLong(config.sides.long)}
            </Pill>
            <Pill tone={config.sides.short ? "ok" : undefined}>
              {t.bots.detail.sidePillShort(config.sides.short)}
            </Pill>
          </div>
          <div className="kv">
            <div className="k">{t.bots.detail.configRan}</div>
            <div>{since != null && ranDays != null ? t.bots.detail.configRanValue(ranDays, fmtDate(since)) : "—"}</div>
            <div className="k">{t.bots.detail.coins}</div>
            <div>
              {config.coins ? (
                <Chips items={Array.from(new Set([...config.coins.long, ...config.coins.short]))} />
              ) : (
                "—"
              )}
            </div>
            <div className="k">{t.bots.detail.riskLevel}</div>
            <div>{config.risk ? t.bots.detail.riskValue(config.risk.long, config.risk.short) : "—"}</div>
            <div className="k">{t.bots.detail.strategy}</div>
            <div>
              {config.strategies.length
                ? config.strategies
                    .map((s) => t.bots.detail.strategyEntry(s.name, sideLabel(s.side)))
                    .join(", ")
                : "—"}
            </div>
            <div className="k">{t.bots.detail.tunedOn}</div>
            <div>{config.tuned_on ? t.bots.detail.tunedOnValue(config.tuned_on) : "—"}</div>
          </div>
          <RuleList bot={d} all={fleet} records={records} />
        </>
      ) : (
        <p className="lede">{t.bots.detail.noConfig}</p>
      )}
      <div className="btn-row" style={{ marginTop: 20 }}>
        <button type="button" className="btn" onClick={() => setDialog("template")}>
          {t.bots.detail.changeConfig}
        </button>
        <button type="button" className="btn" onClick={() => setDialog("sides")} disabled={!config}>
          {t.bots.detail.sides}
        </button>
        {!isPbtbEngine(config?.engine) && (
          <button type="button" className="btn" onClick={() => setDialog("runtime")}>
            {t.bots.detail.runtime}
          </button>
        )}
        {d.paper && (
          <button type="button" className="btn" onClick={() => setDialog("leader")}>
            {t.bots.leader.title}
          </button>
        )}
      </div>
      <div className="hint" style={{ marginTop: 10 }}>
        {t.bots.detail.configHint}
      </div>
    </section>
  );
  const housekeeping = d && (
    <section className="foot">
      <div className="hint">
        {[
          exchangeLabel(d.exchange),
          t.bots.detail.engineLine(runtimeLabel(t.bots.engine, d.runtime, config?.engine)),
          d.observed_at
            ? t.bots.detail.taskObserved(relativeTime(d.observed_at, lang))
            : t.bots.detail.noTaskObserved,
        ].join(" · ")}
      </div>
      <div className="drop">
        <button type="button" className="btn danger" onClick={() => setDialog("delete")}>
          <Trash />
          {t.bots.detail.deleteBot}
        </button>
        <div className="hint">{t.bots.detail.deleteHint}</div>
      </div>
    </section>
  );

  return (
    <>
      {head && (
        <CurveSea
          win={win}
          loading={series === undefined}
          paper={head.paper}
          running={head.phase === "running"}
          alarm={status === "alarm"}
          range={range}
          onRange={setRange}
          scrub={scrub}
          lead={(own) => <PaidInLead win={win} row={row} fallback={own} />}
          message={
            <>
              {t.bots.detail.noReturnData}
              <div className="hint">{t.bots.detail.noReturnDataHint}</div>
            </>
          }
          title={
            <div className="title">
              <BackLink to="/bots" label={t.common.backToBots} />
              <h1>{head.name}</h1>
              <AccountBadge paper={head.paper} />
              <Status status={status!} />
            </div>
          }
        />
      )}
      {ok && <ConfigStrip win={ok} at={scrub.at} now={ranUntil} going={status !== "off" && status !== "alarm"} named={nameOf} />}
      <div className="wrap">
        <ErrorBanner error={bot.error} onRetry={bot.reload} />
        <ErrorBanner
          error={action.error}
          onRetry={isRetryConflict(action.error) ? bot.reload : undefined}
          onDismiss={action.clear}
        />
        {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
        {!d && bot.loading && <Loading what={t.bots.detail.loadingWhat} />}
        {d && (
          <>
            {status === "alarm" && (
              <div className="alarmbar" role="status">
                <span>{t.bots.detail.alarm}</span>
                <button type="button" className="btn" onClick={() => void start()} disabled={action.busy}>
                  <Play />
                  {t.bots.detail.runBot}
                </button>
              </div>
            )}
            {/* Above the tabs, as the sums there go missing or stale with it. */}
            <ErrorBanner error={d.paper ? fills.error : trades.error} onRetry={d.paper ? fills.reload : trades.reload} />
            <AccountDesk
              account={d.paper ? account : held}
              row={row}
              real={!d.paper}
              fills={(d.paper ? fills : trades).data?.fills}
              chart={chart}
              onChart={setChart}
              sums={
                d.paper ? (
                  <FillSums totals={fills.data} loading={fills.loading} />
                ) : (
                  <FillSums
                    totals={trades.data?.current ?? null}
                    loading={trades.loading && !trades.data}
                    since={trades.data?.current?.since_ms}
                  />
                )
              }
              buttons={buttons}
              zones={{
                trades: d.paper ? (
                  <PaperFillsCard botId={id} fills={fills} chart={chart} onChart={setChart} />
                ) : (
                  <LiveFillsCard botId={id} fills={trades} chart={chart} onChart={setChart} />
                ),
                returns: (
                  <>
                    {performance}
                    {ok && head && <DailyPnl win={ok} name={head.name} />}
                    {drawn && <Months series={drawn} />}
                    <div className="note">
                      {t.returns.lead}
                      {ok?.caption && (
                        <>
                          <br />
                          <ChartCaption caption={ok.caption} />
                        </>
                      )}
                    </div>
                  </>
                ),
                config: (
                  <>
                    {configuration}
                    {housekeeping}
                  </>
                ),
              }}
            />

            {dialog === "stop" && (
              <Modal title={t.bots.stopModal.title} onClose={close}>
                <div style={{ fontSize: 14 }}>{t.bots.stopModal.body}</div>
                <div className="actions">
                  <button type="button" className="btn ghost" onClick={close}>
                    {t.common.cancel}
                  </button>
                  <button
                    type="button"
                    className="btn danger solid"
                    disabled={action.busy}
                    onClick={() =>
                      void action.run(async () => {
                        const r = await api.stopBot(id);
                        done(
                          r.status === "stopped"
                            ? t.bots.stopModal.stopped
                            : r.status === "not_running"
                              ? t.bots.stopModal.notRunning
                              : t.bots.stopModal.alreadyStopping,
                        );
                      })
                    }
                  >
                    {t.bots.detail.stopBot}
                  </button>
                </div>
              </Modal>
            )}
            {dialog === "restart" && (
              <Modal title={t.bots.restartModal.title} onClose={close}>
                <div style={{ fontSize: 14 }}>{t.bots.restartModal.body}</div>
                <div className="actions">
                  <button type="button" className="btn ghost" onClick={close}>
                    {t.common.cancel}
                  </button>
                  <button
                    type="button"
                    className="btn primary"
                    disabled={action.busy}
                    onClick={() =>
                      void action.run(async () => {
                        const r = await api.restartBot(id);
                        done(r.status === "restarting" ? t.bots.restartModal.restarting : t.bots.restartModal.started);
                      })
                    }
                  >
                    {t.bots.detail.restartBot}
                  </button>
                </div>
              </Modal>
            )}
            {dialog === "goLive" && (
              <GoLiveDialog
                bot={d}
                records={records}
                onClose={close}
                onMoved={(live, notice) => {
                  refresh();
                  navigate(`/bots/${encodeURIComponent(live.bot_id)}`, { state: { notice } });
                }}
              />
            )}
            {dialog === "delete" && (
              <DeleteDialog
                bot={d}
                onClose={close}
                onDeleted={() => {
                  drop(id);
                  navigate("/bots");
                }}
              />
            )}
            {dialog === "template" && <TemplateDialog bot={d} onClose={close} onDone={done} />}
            {dialog === "sides" && <SidesDialog bot={d} onClose={close} onDone={done} />}
            {dialog === "leader" && <LeaderDialog bot={d} onClose={close} onDone={done} />}
            {dialog === "runtime" && <RuntimeDialog bot={d} onClose={close} onDone={done} />}
          </>
        )}
      </div>
    </>
  );
}

const MONTHS = 6;

// The last months as bars from a middle line: gains to the right, losses to
// the left, all on one scale.
function Months({ series }: { series: BotReturnSeries }) {
  const t = useT();
  const { lang } = useLang();
  const months = useMemo(() => monthlyReturns(series, MONTHS).reverse(), [series]);
  const name = new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", {
    month: "short",
    year: "numeric",
    timeZone: "UTC",
  });
  const most = Math.max(1, ...months.map((m) => Math.abs(m.ret)));
  if (months.length === 0) return null;
  return (
    <section>
      <h2>{t.bots.detail.monthly}</h2>
      <div className="months">
        {months.map((m) => {
          const half = (Math.abs(m.ret) / most) * 50;
          return (
            <div key={`${m.year}-${m.month}`}>
              <span>{name.format(Date.UTC(m.year, m.month, 1))}</span>
              <div className="bar" aria-hidden="true">
                <i
                  className={m.ret < 0 ? "down" : undefined}
                  style={{ width: `${half}%`, left: m.ret < 0 ? `${50 - half}%` : "50%" }}
                />
              </div>
              <b className={m.ret < 0 ? "down" : undefined}>{signed(m.ret)}</b>
            </div>
          );
        })}
      </div>
      <div className="hint" style={{ marginTop: 10 }}>
        {t.bots.detail.monthlyNote}
      </div>
    </section>
  );
}

function DeleteDialog({ bot, onClose, onDeleted }: { bot: Detail; onClose: () => void; onDeleted: () => void }) {
  const [typed, setTyped] = useState("");
  const action = useAction();
  const t = useT();
  return (
    <Modal title={t.bots.detail.deleteBot} onClose={onClose}>
      <div style={{ fontSize: 14 }}>{t.bots.deleteModal.body(bot.name)}</div>
      <div className="mono" style={{ fontSize: 13, color: "var(--muted)", userSelect: "all" }}>
        {bot.bot_id}
      </div>
      <input
        className="input mono"
        value={typed}
        onChange={(e) => setTyped(e.target.value)}
        placeholder={t.bots.deleteModal.placeholder}
        autoFocus
      />
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        <button
          type="button"
          className="btn danger solid"
          disabled={typed !== bot.bot_id || action.busy}
          onClick={() =>
            void action.run(async () => {
              await api.deleteBot(bot.bot_id);
              onDeleted();
            })
          }
        >
          {t.common.delete}
        </button>
      </div>
    </Modal>
  );
}

function TemplateDialog({
  bot,
  onClose,
  onDone,
}: {
  bot: Detail;
  onClose: () => void;
  onDone: (msg: string) => void;
}) {
  const list = useLoad(() => api.listTemplates(), "templates");
  // The API lists each template's id and English title; the Chinese title
  // lives with the published backtests.
  const catalog = useLoad(() => staticData.templates(), "templates:titles");
  const [name, setName] = useState("");
  const [confirm, setConfirm] = useState(false);
  const action = useAction();
  const t = useT();
  const { lang } = useLang();
  const current = bot.config?.template_name ?? null;
  const label = (listed: TemplateListing) => {
    const pub = publicTitle(labelled(listed), lang);
    if (pub) return `${listed.internal?.label} (${pub})`;
    const tpl = catalog.data?.find((row) => row.name === listed.name);
    return tpl ? templateTitle(tpl, lang) : listed.title || listed.name;
  };
  return (
    <Modal title={t.bots.detail.changeConfig} onClose={onClose}>
      <ErrorBanner error={list.error} onRetry={list.reload} />
      <div className="field">
        <label>{t.bots.detail.template}</label>
        <select className="select" value={name} onChange={(e) => setName(e.target.value)} disabled={!list.data}>
          <option value="">{list.data ? t.bots.templateModal.choose : t.common.loading}</option>
          {list.data?.templates.map((tpl) => (
            <option key={tpl.name} value={tpl.name}>
              {label(tpl)}
              {tpl.name === current ? t.bots.templateModal.currentSuffix : ""}
              {tpl.min_vip_level > 0 ? t.bots.templateModal.levelSuffix(tpl.min_vip_level) : ""}
            </option>
          ))}
        </select>
      </div>
      {name && !confirm && (
        <div className="banner">
          <div className="body">{t.bots.templateModal.warning(name)}</div>
        </div>
      )}
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        {!confirm ? (
          <button type="button" className="btn primary" disabled={!name} onClick={() => setConfirm(true)}>
            {t.bots.continueLabel}
          </button>
        ) : (
          <button
            type="button"
            className="btn primary"
            disabled={action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.applyTemplate(bot.bot_id, name);
                onDone(t.bots.templateModal.applied(name));
              })
            }
          >
            {t.bots.templateModal.apply(name)}
          </button>
        )}
      </div>
    </Modal>
  );
}

function SidesDialog({ bot, onClose, onDone }: { bot: Detail; onClose: () => void; onDone: (msg: string) => void }) {
  const [long, setLong] = useState(bot.config?.sides.long ?? false);
  const [short, setShort] = useState(bot.config?.sides.short ?? false);
  const action = useAction();
  const t = useT();
  const changed = long !== (bot.config?.sides.long ?? false) || short !== (bot.config?.sides.short ?? false);
  return (
    <Modal title={t.bots.detail.sides} onClose={onClose}>
      <div className="hint">{t.bots.sidesModal.hint}</div>
      <label className="check">
        <input type="checkbox" checked={long} onChange={(e) => setLong(e.target.checked)} /> {t.bots.long}
      </label>
      <label className="check">
        <input type="checkbox" checked={short} onChange={(e) => setShort(e.target.checked)} /> {t.bots.short}
      </label>
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={!changed || action.busy}
          onClick={() =>
            void action.run(async () => {
              if (long !== (bot.config?.sides.long ?? false)) await api.setSide(bot.bot_id, "long", long);
              if (short !== (bot.config?.sides.short ?? false)) await api.setSide(bot.bot_id, "short", short);
              onDone(t.bots.sidesModal.saved(long, short));
            })
          }
        >
          {t.common.save}
        </button>
      </div>
    </Modal>
  );
}

function RuntimeDialog({ bot, onClose, onDone }: { bot: Detail; onClose: () => void; onDone: (msg: string) => void }) {
  const [rt, setRt] = useState<"py" | "rs">(bot.runtime);
  const action = useAction();
  const t = useT();
  return (
    <Modal title={t.bots.detail.runtime} onClose={onClose}>
      <div className="hint">{t.bots.runtimeModal.hint}</div>
      {(["py", "rs"] as const).map((v) => (
        <label key={v} className="check">
          <input type="radio" name="rt" checked={rt === v} onChange={() => setRt(v)} /> {runtimeLabel(t.bots.engine, v)}
        </label>
      ))}
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={rt === bot.runtime || action.busy}
          onClick={() =>
            void action.run(async () => {
              await api.setRuntime(bot.bot_id, rt);
              onDone(t.bots.runtimeModal.saved(runtimeLabel(t.bots.engine, rt)));
            })
          }
        >
          {t.common.save}
        </button>
      </div>
    </Modal>
  );
}

function LeaderDialog({ bot, onClose, onDone }: { bot: Detail; onClose: () => void; onDone: (msg: string) => void }) {
  const [url, setUrl] = useState(bot.leader_url ?? "");
  const action = useAction();
  const t = useT();
  const typed = url.trim();
  const valid = typed === "" || exchangeLink(typed, bot.exchange) !== null;
  return (
    <Modal title={t.bots.leader.title} onClose={onClose}>
      <div className="hint">{t.bots.leader.hint(exchangeLabel(bot.exchange))}</div>
      <input
        className="input"
        type="url"
        value={url}
        onChange={(e) => setUrl(e.target.value)}
        placeholder="https://"
        aria-label={t.bots.leader.title}
        autoFocus
      />
      {!valid && <div className="hint">{t.bots.leader.invalid(exchangeLabel(bot.exchange))}</div>}
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={!valid || typed === (bot.leader_url ?? "") || action.busy}
          onClick={() =>
            void action.run(async () => {
              await api.setLeader(bot.bot_id, typed || null);
              onDone(typed ? t.bots.leader.saved : t.bots.leader.cleared);
            })
          }
        >
          {t.common.save}
        </button>
      </div>
    </Modal>
  );
}
