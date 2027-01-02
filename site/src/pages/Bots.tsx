import { type CSSProperties, type ReactNode, useEffect, useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api, isRetryConflict } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotOverview, BotSummary, ExposureCap } from "../api/types";
import { Begins, CurvePaths, useDay, useRangeLabel, useTicks } from "../chart/ReturnSea";
import { RANGES, currentSince, runDays, selectWindow } from "../chart/returnCurve";
import { withPaidIn } from "../chart/paidInCurve";
import { useReplay, useScrub } from "../chart/useReplay";
import { useNarrow, useRoom } from "../chart/useWidth";
import { type Pt, type Span, VIEW_W, at, rangeOf, signed, spanOf, spread, until, xOf, yOf } from "../chart/water";
import { Bead, Buoy, RangeSeg, Reader, ReplayButton, Sea, Seg, Trace } from "../components/Sea";
import { ErrorBanner, Loading, PublicTitle, Status, templateTitle } from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { runtimeLabel } from "../data/runtime";
import { staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { byStatus, statusOf } from "../data/status";
import { useFleet } from "./BotFleet";
import { labelled, recordName, useRecords } from "./TemplateFamily";
import { Freshness, OpenPnl, ReturnFigure, type ReturnOf, useCalmPrices, useReturns } from "./OpenPnl";

type Kind = "all" | "live" | "paper";

export function Bots() {
  const t = useT();
  const { lang } = useLang();
  const { data, accounts, error, loading, reload, refresh, range, setRange } = useFleet();
  // Back from a bot's page: what was changed there or elsewhere is asked for again.
  useEffect(refresh, [refresh]);
  const bots = useMemo(() => (data ? byStatus(data) : undefined), [data]);
  const held = accounts.data ?? [];
  const returnsAt = Math.max(0, ...(data ?? []).map((b) => b.returns?.generated_at ?? 0)) || null;
  const catalog = useLoad(() => staticData.templates(), "templates:titles");
  const records = useRecords(data);
  const [kind, setKind] = useState<Kind>("all");
  const [hot, setHot] = useState<string | null>(null);
  const [unfolded, setUnfolded] = useState<{ live?: boolean; paper?: boolean }>({});
  const action = useAction();

  const calm = useCalmPrices();
  const { curves, ends, axis } = useMemo(() => {
    const out: Record<string, Pt[]> = {};
    const ends: Record<string, number | undefined> = {};
    // One window for all, ending at the newest point of any: a bot that stopped
    // long ago would otherwise bring its own old window into the shared picture
    // and squeeze every other curve to one side. One whose last day is the one
    // before keeps the window its own page shows.
    const drawn = (data ?? []).map((b) => ({ id: b.bot_id, s: withPaidIn(b.returns, accounts.data?.find((a) => a.bot_id === b.bot_id), calm) }));
    const to = Math.max(...drawn.flatMap(({ s }) => (s?.points ?? []).map((p) => p.ts)));
    for (const { id, s } of drawn) {
      const last = Math.max(...(s?.points ?? []).map((p) => p.ts));
      ends[id] = to - last > 86400 ? to : undefined;
      const win = s && selectWindow(s, range, ends[id]);
      if (win?.kind === "ok") out[id] = win.view.map((p) => ({ ts: p.ts, v: p.return_pct }));
    }
    return { curves: out, ends, axis: { from: to - (RANGES[range]!.days ?? 0) * 86400, to } };
  }, [data, accounts.data, calm, range]);
  const shown = (bots ?? []).filter((b) => kind === "all" || (kind === "paper") === b.paper);
  // Switched-off bots are folded away, out of the list and the sea, until asked
  // for. A selection with nothing else has nothing to fold them behind.
  const isOff = (b: BotSummary) => statusOf(b) === "off";
  const allOff = shown.every(isOff);
  const inView = (b: BotSummary) => !isOff(b) || allOff || unfolded[b.paper ? "paper" : "live"] === true;
  const both = bots?.some((b) => b.paper) && bots.some((b) => !b.paper);

  const configName = (c: BotOverview["config"]) => {
    if (!c) return "—";
    const record = records.get(c.template_name);
    if (record) return recordName(record, lang);
    return templateTitle(
      catalog.data?.find((row) => row.name === c.template_name) ?? { name: c.template_name, title: c.title, title_zh: c.title_zh },
      lang,
    );
  };
  const returnOf = (b: BotSummary): ReturnOf => ({
    curve: curves[b.bot_id]?.at(-1)?.v ?? null,
    row: held.find((a) => a.bot_id === b.bot_id),
    series: data?.find((d) => d.bot_id === b.bot_id)?.returns ?? null,
    range,
    end: ends[b.bot_id],
  });
  const start = (bot: BotSummary) =>
    void action.run(async () => {
      await api.startBot(bot.bot_id);
      reload();
    });

  return (
    <>
      {bots && bots.length > 0 && (
        <Fleet
          bots={shown.filter(inView)}
          headline={<Headline all={bots} contenders={bots.every(isOff) ? bots : bots.filter((b) => !isOff(b))} returnOf={returnOf} legend={both === true} />}
          curves={curves}
          returnOf={returnOf}
          axis={axis}
          hot={shown.some((b) => b.bot_id === hot && inView(b)) ? hot : null}
          onHot={setHot}
          range={range}
          onRange={setRange}
          kind={both ? kind : null}
          onKind={setKind}
        />
      )}
      <div className="wrap">
        <ErrorBanner error={error} onRetry={reload} />
        <ErrorBanner
          error={action.error}
          onRetry={isRetryConflict(action.error) ? reload : undefined}
          onDismiss={action.clear}
        />
        {loading && !bots && <Loading what={t.bots.list.loadingWhat} />}
        {bots?.length === 0 && (
          <div className="blank">
            <h1>{t.bots.list.title}</h1>
            <p>{t.bots.list.empty}</p>
            <Link to="/bots/new" className="btn primary">
              {t.bots.list.addBot}
            </Link>
          </div>
        )}
        {bots && bots.length > 0 && (
          <Freshness accounts={held} failed={accounts.error != null} returnsAt={returnsAt} />
        )}
        {bots &&
          (["live", "paper"] as const).map((g, i) => {
            const rows = shown.filter((b) => b.paper === (g === "paper"));
            if (rows.length === 0) return null;
            const off = allOff ? 0 : rows.filter(isOff).length;
            const open = rows.filter(inView);
            const first = i === 0 || !shown.some((b) => !b.paper);
            return (
              <section key={g}>
                <div className="sec-head">
                  <div>
                    <h2>{t.bots.list.groups[g].title}</h2>
                    <span>{t.bots.list.groups[g].note}</span>
                  </div>
                  {first && (
                    <Link to="/bots/new" className="btn primary">
                      {t.bots.list.addBot}
                    </Link>
                  )}
                </div>
                <div className="rows bots">
                  {open.length > 0 && (
                    <div className="th">
                      <div>{t.bots.list.th.bot}</div>
                      <div>{t.bots.list.th.ret}</div>
                      <div>{t.bots.list.th.open}</div>
                      <div>{t.bots.list.th.exposure}</div>
                      <div>{t.bots.list.th.trend}</div>
                      <div>{t.bots.list.th.status}</div>
                      <div>{t.bots.list.th.config}</div>
                      <div>{t.bots.list.th.runtime}</div>
                    </div>
                  )}
                  {open.map((b) => {
                    const pts = curves[b.bot_id];
                    const ret = pts ? pts[pts.length - 1]!.v : null;
                    const status = statusOf(b);
                    return (
                      <div
                        key={b.bot_id}
                        className={status === "off" ? "tr resting" : "tr"}
                        onMouseEnter={() => setHot(b.bot_id)}
                        onMouseLeave={() => setHot(null)}
                      >
                        <div className="who">
                          <Bead paper={b.paper} down={(ret ?? 0) < 0} size={14} />
                          <div>
                            <Link to={`/bots/${encodeURIComponent(b.bot_id)}`} className="cover">
                              {b.name}
                            </Link>
                            <div className="hint">{exchangeLabel(b.exchange)}</div>
                          </div>
                        </div>
                        <ReturnFigure of={returnOf(b)} className="fig" />
                        <OpenPnl row={held.find((a) => a.bot_id === b.bot_id)} paper={b.paper} />
                        <ExposureCaps caps={b.config?.exposure_caps} />
                        <div className="hide-sm">{pts ? <Trace pts={pts} span={axis} paper={b.paper} /> : <span className="muted">—</span>}</div>
                        <div className="state">
                          <Status status={status} />
                          {status === "alarm" && (
                            <button
                              type="button"
                              className="btn alarm"
                              aria-label={`${t.bots.list.start} ${b.name}`}
                              disabled={action.busy}
                              onClick={() => start(b)}
                            >
                              {t.bots.list.start}
                            </button>
                          )}
                        </div>
                        <div className="cfg-cell" title={b.config?.template_name}>
                          <div className="cfg">{configName(b.config)}</div>
                          {records.has(b.config?.template_name ?? "") && <PublicTitle tpl={labelled(records.get(b.config!.template_name)!)} />}
                          <ConfigDays bot={b} />
                        </div>
                        <div className="hide-sm muted">
                          {runtimeLabel(t.bots.engine, b.runtime, b.config?.engine ?? null)}
                        </div>
                      </div>
                    );
                  })}
                </div>
                {off > 0 && (
                  <button
                    type="button"
                    className="fold"
                    aria-expanded={unfolded[g] === true}
                    onClick={() => setUnfolded((u) => ({ ...u, [g]: !u[g] }))}
                  >
                    {unfolded[g] ? t.bots.list.hideOff : t.bots.list.showOff(off)}
                  </button>
                )}
              </section>
            );
          })}
        {bots && bots.length > 0 && <div className="note">{t.bots.list.note}</div>}
      </div>
    </>
  );
}

// How long the bot has had its config, whatever window the page shows. When a stopped bot stopped is not known here.
function ConfigDays({ bot }: { bot: BotOverview }) {
  const t = useT();
  const since = bot.config && !["off", "alarm"].includes(statusOf(bot)) ? currentSince(bot.returns, bot.config) : null;
  const days = since == null ? null : runDays({ since, until: null }, Date.now() / 1000);
  return days == null ? null : <div className="hint">{t.bots.list.configDays(days)}</div>;
}

// The most each side the bot trades may hold, by its config.
function ExposureCaps({ caps }: { caps: ExposureCap[] | null | undefined }) {
  const t = useT();
  return (
    <div className="caps">
      <span className="label">{t.bots.list.th.exposure}</span>
      {caps?.length ? (
        caps.map(({ side, limit, usdt, implied }) => (
          <span key={side} className="side" title={implied ? t.bots.list.impliedCap : undefined}>
            <small>{t.bots[side]}</small>{" "}
            {limit != null ? `${limit.toFixed(2)}x` : usdt != null ? `${Math.round(usdt).toLocaleString("en-US")} U` : <span className="muted">{t.bots.list.noCap}</span>}
            {implied && <small> {t.bots.list.implied}</small>}
          </span>
        ))
      ) : (
        <span className="muted">—</span>
      )}
    </div>
  );
}

// The sentence over the sea: what is wrong, or else which bot leads. Apart from the sea, which is not drawn again with each price.
function Headline({
  all,
  contenders,
  returnOf,
  legend,
}: {
  all: BotSummary[];
  /** The bots that may be named as leading. */
  contenders: BotSummary[];
  returnOf: (b: BotSummary) => ReturnOf;
  legend: boolean;
}) {
  const t = useT().bots.list;
  const sick = all.find((b) => statusOf(b) === "alarm");
  const figures = useReturns(contenders.map(returnOf));
  const [sickAt] = useReturns(sick ? [returnOf(sick)] : []);
  const best = contenders
    .map((b, i) => ({ b, v: figures[i] ?? null }))
    .filter((x) => x.v != null)
    .sort((a, b) => b.v! - a.v!)[0];
  const running = all.filter((b) => b.phase === "running").length;
  const sub = [
    t.summary(running, all.length),
    sick && best && best.b !== sick ? t.best(best.b.name, signed(best.v)) : null,
    legend ? t.legend : null,
  ];
  return (
    <div className="lead">
      <h1>
        {sick
          ? t.sick(sick.name, sickAt == null ? null : signed(sickAt), (sickAt ?? 0) < 0)
          : best
            ? t.leading(best.b.name, signed(best.v))
            : t.title}
      </h1>
      <div className="sub">
        {sick && (
          <Link to={`/bots/${encodeURIComponent(sick.bot_id)}`} className="btn alarm">
            {t.goTo(sick.name)}
          </Link>
        )}
        <span>{sub.filter(Boolean).join(" · ")}</span>
      </div>
    </div>
  );
}

// The curves of the bots in view in one sea, each ending in its bead and named beside it in
// a size that grows with how far it stands from the surface.
function Fleet({
  bots,
  headline,
  curves,
  returnOf,
  axis,
  hot,
  onHot,
  range,
  onRange,
  kind,
  onKind,
}: {
  bots: BotSummary[];
  headline: ReactNode;
  curves: Record<string, Pt[]>;
  /** What a bot is named with while no day is being read off its curve. */
  returnOf: (b: BotSummary) => ReturnOf;
  /** The time every curve is drawn over: the whole range asked for. */
  axis: Span;
  hot: string | null;
  onHot: (id: string | null) => void;
  range: number;
  onRange: (i: number) => void;
  /** Null when the account's bots are all of one kind and there is nothing to filter. */
  kind: Kind | null;
  onKind: (k: Kind) => void;
}) {
  const t = useT();
  const narrow = useNarrow();
  const day = useDay();
  const ticksOf = useTicks();
  const rangeLabel = useRangeLabel();
  const scrub = useScrub();
  const [room, top] = useRoom(narrow ? 330 : 230);

  const drawn = bots.flatMap((b) => (curves[b.bot_id] ? [{ b, pts: curves[b.bot_id]! }] : []));
  const covered = spanOf(drawn.map((d) => d.pts));
  const span = covered && axis;
  const replay = useReplay(span ? `${range}:${kind}:${span.from}:${span.to}` : "");

  const over = (
    <div className="over" ref={room}>
      {headline}
      <div className="controls">
        {kind && (
          <Seg
            label={t.bots.list.kindLabel}
            options={(["all", "live", "paper"] as const).map((v) => ({ v, label: t.bots.list.kinds[v] }))}
            value={kind}
            onChange={onKind}
          />
        )}
        <RangeSeg value={range} onChange={onRange} />
        {span && <ReplayButton replay={replay} days={RANGES[range]!.days ?? 0} />}
      </div>
    </div>
  );

  const height = top + (narrow ? 350 : 470);
  if (!span) {
    return (
      <Sea height={height} zero={top + (narrow ? 190 : 210)} over={over}>
        <div className="calm">{t.bots.detail.noReturnDataHint}</div>
      </Sea>
    );
  }

  const values = rangeOf(
    drawn.flatMap((d) => d.pts.map((p) => p.v)),
    2,
  );
  const y = yOf(values, top, height - 66);
  const x = xOf(span);
  const reading = replay.f === 1 ? scrub.at : null;
  const ts =
    reading != null
      ? span.from + reading * (span.to - span.from)
      : covered.from + replay.f * (span.to - covered.from);
  const cursor = reading != null || replay.playing;
  // A bot that started later than the window did, or stopped being collected
  // before its end, is read at the end nearest to the cursor.
  const now = drawn.map((d) => {
    const end = Math.min(Math.max(ts, d.pts[0]!.ts), d.pts.at(-1)!.ts);
    return { ...d, end, v: at(d.pts, end) ?? 0 };
  });

  const peak = Math.max(values.hi, -values.lo);
  const wanted = now.map((d) => {
    const size = narrow ? 15 + (12 * Math.abs(d.v)) / peak : 22 + (32 * Math.abs(d.v)) / peak;
    return { size, h: Math.max(narrow ? 30 : 36, size * 1.16) };
  });
  // With many bots the column of names is taller than the sea: it is shrunk to fit.
  const tall = height + 36 - top;
  const fit = Math.min(1, tall / wanted.reduce((sum, w) => sum + w.h, 0));
  const places = spread(
    now.map((d, i) => ({ y: y(d.v), h: wanted[i]!.h * fit })),
    height - 14,
  );

  return (
    <Sea height={height} zero={y(0)} ticks={ticksOf(values, y, !narrow)} over={over}>
      <div className="plot fleet">
        <svg
          viewBox={`0 0 ${VIEW_W} ${height}`}
          preserveAspectRatio="none"
          role="img"
          aria-label={`${t.bots.list.chart(rangeLabel({ kind: "range", k: RANGES[range]!.k }))}: ${drawn
            .map((d) => `${d.b.name} ${signed(d.pts.at(-1)!.v)}`)
            .join(", ")}`}
        >
          {now.map((d) => (
            <g key={d.b.bot_id} className={hot === d.b.bot_id ? "one hot" : hot ? "one dim" : "one"}>
              <CurvePaths pts={reading != null ? d.pts : until(d.pts, ts)} x={x} y={y} paper={d.b.paper} />
            </g>
          ))}
        </svg>
        {cursor && <div className="cursor" style={{ left: `${x(ts) / 10}%`, top }} />}
        {now.map((d, i) => (
          <Buoy
            key={d.b.bot_id}
            x={x(d.end) / VIEW_W}
            y={y(d.v)}
            size={Math.round((13 + (17 * Math.abs(d.v)) / peak) * (narrow ? 0.7 : 1))}
            paper={d.b.paper}
            down={d.v < 0}
            bob={d.b.phase === "running" && replay.f === 1 && reading == null}
            alarm={statusOf(d.b) === "alarm" && replay.f === 1}
            delay={i * 0.9}
          />
        ))}
        <Begins since={covered.from - span.from > 1.5 * 86400 ? covered.from : null} x={x} top={y(0)} />
        <Reader scrub={scrub} />
        <span className="from">{day(span.from)}</span>
        <span className={`to${cursor ? " live" : ""}`}>{day(ts)}</span>
      </div>
      {now.map((d, i) => (
        <Link
          key={d.b.bot_id}
          to={`/bots/${encodeURIComponent(d.b.bot_id)}`}
          className={`name${cursor && d.v < 0 ? " down" : ""}`}
          style={
            { top: places[i], height: wanted[i]!.h * fit, "--size": `${(wanted[i]!.size * fit).toFixed(1)}px` } as CSSProperties
          }
          onMouseEnter={() => onHot(d.b.bot_id)}
          onMouseLeave={() => onHot(null)}
        >
          <b>{cursor ? signed(d.v) : <ReturnFigure of={returnOf(d.b)} />}</b>
          <span>{d.b.name}</span>
        </Link>
      ))}
    </Sea>
  );
}
