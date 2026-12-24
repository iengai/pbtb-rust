import { type FormEvent, useCallback, useEffect, useMemo, useState } from "react";
import { Link, useLocation, useNavigate, useParams } from "react-router-dom";
import { api, ApiError, isRetryConflict } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotDetail as Detail, BotSummary, TemplateListing } from "../api/types";
import { ChartCaption, ConfigStrip, CurveSea, useRangeLabel } from "../chart/ReturnSea";
import {
  type BotReturnSeries,
  type ChartWindow,
  DEFAULT_RANGE,
  RANGES,
  fmtMoney,
  selectWindow,
} from "../chart/returnCurve";
import { useScrub } from "../chart/useReplay";
import { monthlyReturns, periodUnder, signed } from "../chart/water";
import { Play, Restart, Stop, Trash } from "../components/icons";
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
  templateTitle,
} from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { isPbtbEngine, runtimeLabel, shortDigest } from "../data/runtime";
import { staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { PaperFillsCard } from "./PaperFills";
import { loadPaperFills, loadReturns } from "./returnsApi";
import { statusOf } from "../data/status";

const POLL_MS = 15_000;
const FILLS_POLL_MS = 60_000;

type Dialog = "stop" | "restart" | "goLive" | "delete" | "template" | "sides" | "runtime" | null;

// One page instance per bot: moving to another bot drops what was loaded for
// the last one, so its name and account never stand over the new bot's buttons.
export function BotDetail() {
  const { id = "" } = useParams();
  return <BotPage key={id} id={id} />;
}

function BotPage({ id }: { id: string }) {
  const { state } = useLocation() as { state: { notice?: string } | null };
  const navigate = useNavigate();
  const bot = useLoad(() => api.getBot(id), `bot:${id}`, POLL_MS);
  // Asked for beside the bot rather than after it, so a slow connection waits
  // once. Whether the bot is paper is only known from its own answer: a real
  // one is refused with 409, and is not asked about again.
  const real = bot.data?.paper === false;
  const fills = useLoad(() => (real ? Promise.resolve(null) : loadPaperFills(id)), `paper-fills:${id}`, FILLS_POLL_MS);
  // The published backtests' index: the bot's template links to its page when
  // the index holds one.
  const catalog = useLoad(() => staticData.templates(), "templates:titles");
  const [series, setSeries] = useState<BotReturnSeries | null | undefined>(undefined);
  const [range, setRange] = useState(DEFAULT_RANGE);
  const [dialog, setDialog] = useState<Dialog>(null);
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
    },
    [bot],
  );

  const d = bot.data;
  const win = useMemo<ChartWindow | null>(() => (series ? selectWindow(series, range) : null), [series, range]);
  const ok = win?.kind === "ok" ? win : null;
  const label = rangeLabel(ok ? ok.stats.label : { kind: "range", k: RANGES[range]!.k });
  const status = d ? statusOf(d) : null;
  const config = d?.config;
  const configPage = catalog.data?.some((tpl) => tpl.name === config?.template_name);
  const configTitle = config ? templateTitle({ ...config, name: config.template_name }, lang) : null;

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

  return (
    <>
      {d && (
        <CurveSea
          win={win}
          loading={series === undefined}
          paper={d.paper}
          running={d.phase === "running"}
          alarm={status === "alarm"}
          range={range}
          onRange={setRange}
          scrub={scrub}
          message={
            <>
              {t.bots.detail.noReturnData}
              <div className="hint">{t.bots.detail.noReturnDataHint}</div>
            </>
          }
          title={
            <div className="title">
              <BackLink to="/bots" label={t.common.backToBots} />
              <h1>{d.name}</h1>
              <AccountBadge paper={d.paper} />
              <Status status={status!} />
            </div>
          }
        />
      )}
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
            <div className="facts-row">
              <Facts
                items={[
                  { k: t.bots.detail.netPnlTile(label), v: ok ? fmtMoney(ok.stats.pnl, ok.quote) : "—" },
                  {
                    k: t.bots.detail.maxDrawdownTile(label),
                    v: ok ? signed(ok.stats.maxDrawdown) : "—",
                  },
                  { k: t.bots.detail.leverage, v: config?.leverage != null ? `${config.leverage}x` : "—" },
                  { k: t.bots.detail.configSwitches, v: series?.config_switches?.length ?? "—" },
                ]}
              />
              <div className="btn-row">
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
            </div>

            {ok && <ConfigStrip periods={ok.periods} on={periodUnder(ok, scrub.at)} />}

            <div className="two-col">
              <section>
                <h2>{t.bots.detail.configuration}</h2>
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
                    <div className="btn-row" style={{ margin: "14px 0 18px" }}>
                      <Pill tone={config.sides.long ? "ok" : undefined}>
                        {t.bots.detail.sidePillLong(config.sides.long)}
                      </Pill>
                      <Pill tone={config.sides.short ? "ok" : undefined}>
                        {t.bots.detail.sidePillShort(config.sides.short)}
                      </Pill>
                    </div>
                    <div className="kv">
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
                </div>
                <div className="hint" style={{ marginTop: 10 }}>
                  {t.bots.detail.configHint}
                </div>
              </section>
              {series && <Months series={series} />}
            </div>

            {d.paper && <PaperFillsCard botId={id} fills={fills} />}

            <section className="foot">
              <div className="hint">
                {[
                  exchangeLabel(d.exchange),
                  t.bots.detail.engineLine(runtimeLabel(d.runtime, config?.engine)),
                  d.observed_at
                    ? t.bots.detail.taskObserved(relativeTime(d.observed_at, lang))
                    : t.bots.detail.noTaskObserved,
                ].join(" · ")}
                {d.image && (
                  <div className="mono">
                    {t.bots.detail.imageLine(d.image.image, shortDigest(d.image.digest), d.image.task_definition)}
                  </div>
                )}
                {ok?.caption && (
                  <div>
                    <ChartCaption caption={ok.caption} />
                  </div>
                )}
              </div>
              <div className="drop">
                <button type="button" className="btn danger" onClick={() => setDialog("delete")}>
                  <Trash />
                  {t.bots.detail.deleteBot}
                </button>
                <div className="hint">{t.bots.detail.deleteHint}</div>
              </div>
            </section>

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
                onClose={close}
                onCreated={(live) =>
                  navigate(`/bots/${encodeURIComponent(live.bot_id)}`, {
                    state: { notice: t.bots.goLive.created(live.name) },
                  })
                }
              />
            )}
            {dialog === "delete" && <DeleteDialog bot={d} onClose={close} onDeleted={() => navigate("/bots")} />}
            {dialog === "template" && <TemplateDialog bot={d} onClose={close} onDone={done} />}
            {dialog === "sides" && <SidesDialog bot={d} onClose={close} onDone={done} />}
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

// A paper bot's strategy onto a real account: a new bot with this one's config
// and the key typed here, created switched off. The paper bot goes on.
function GoLiveDialog({
  bot,
  onClose,
  onCreated,
}: {
  bot: Detail;
  onClose: () => void;
  onCreated: (live: BotSummary) => void;
}) {
  const t = useT();
  const [name, setName] = useState(() => `${bot.name.replace(/[-_ ]?paper$/i, "") || bot.name}-live`);
  const [apiKey, setApiKey] = useState("");
  const [secret, setSecret] = useState("");
  const [leverage, setLeverage] = useState("");
  const [taken, setTaken] = useState<string | null>(null);
  const action = useAction();
  const egress = import.meta.env.VITE_EGRESS_IP as string | undefined;
  const creds = t.bots.add.creds.bybit;
  // A passivbot config carries its own leverage; the self-built engine's does not.
  const asksLeverage = isPbtbEngine(bot.config?.engine);
  const lev = Number(leverage);
  const levOk = !asksLeverage || (Number.isInteger(lev) && lev >= 1 && lev <= 125);
  const ready = name.trim() && apiKey.trim() && secret.trim() && levOk;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    void action.run(async () => {
      try {
        const r = await api.goLive(bot.bot_id, {
          name: name.trim(),
          api_key: apiKey.trim(),
          secret_key: secret.trim(),
          ...(asksLeverage ? { leverage: lev } : {}),
        });
        onCreated(r.bot);
      } catch (err) {
        if (err instanceof ApiError && err.status === 409 && err.body.status === "already_exists") {
          setTaken(name.trim());
          return;
        }
        throw err;
      }
    });
  };

  return (
    <Modal title={t.bots.goLive.title(bot.name)} onClose={onClose}>
      <form className="form" onSubmit={submit}>
        <div style={{ fontSize: 14 }}>{t.bots.goLive.body}</div>
        <div className="field">
          <label htmlFor="live-name">{t.bots.goLive.nameLabel}</label>
          <input
            id="live-name"
            className="input"
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              setTaken(null);
            }}
            autoComplete="off"
          />
          {taken && <div className="hint" style={{ color: "var(--down)" }}>{t.bots.goLive.taken(taken)}</div>}
        </div>
        <div className="field">
          <label htmlFor="live-key">{creds.keyLabel}</label>
          <input
            id="live-key"
            className="input mono"
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
            placeholder={creds.keyPlaceholder}
            autoFocus
            autoComplete="off"
            spellCheck={false}
          />
          <div className="hint">
            {creds.keyHint(egress ? <span className="mono">{egress}</span> : t.bots.add.egressFallback)}{" "}
            {t.bots.goLive.accountHint}
          </div>
        </div>
        <div className="field">
          <label htmlFor="live-secret">{creds.secretLabel}</label>
          <input
            id="live-secret"
            className="input mono"
            type="password"
            value={secret}
            onChange={(e) => setSecret(e.target.value)}
            placeholder={creds.secretPlaceholder}
            autoComplete="off"
          />
          <div className="hint">{creds.secretHint}</div>
        </div>
        {asksLeverage && (
          <div className="field">
            <label htmlFor="live-leverage">{t.bots.detail.leverage}</label>
            <input
              id="live-leverage"
              className="input"
              inputMode="numeric"
              value={leverage}
              onChange={(e) => setLeverage(e.target.value)}
              placeholder="1–125"
              autoComplete="off"
            />
            <div className="hint">
              {t.bots.goLive.leverageHint} {t.bots.goLive.engineLimits}
            </div>
          </div>
        )}
        <ErrorBanner error={action.error} onDismiss={action.clear} />
        <div className="actions">
          <button type="button" className="btn ghost" onClick={onClose}>
            {t.common.cancel}
          </button>
          <button type="submit" className="btn primary" disabled={!ready || action.busy}>
            {t.bots.goLive.submit}
          </button>
        </div>
      </form>
    </Modal>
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
          <input type="radio" name="rt" checked={rt === v} onChange={() => setRt(v)} /> {runtimeLabel(v)}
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
              onDone(t.bots.runtimeModal.saved(runtimeLabel(rt)));
            })
          }
        >
          {t.common.save}
        </button>
      </div>
    </Modal>
  );
}
