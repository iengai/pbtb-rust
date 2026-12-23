import { type CSSProperties, useEffect, useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api, isRetryConflict } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotSummary } from "../api/types";
import { Begins, CurvePaths, useDay, useRangeLabel, useTicks } from "../chart/ReturnSea";
import { type BotReturnSeries, DEFAULT_RANGE, RANGES, selectWindow } from "../chart/returnCurve";
import { useReplay, useScrub } from "../chart/useReplay";
import { useNarrow, useRoom } from "../chart/useWidth";
import { type Pt, type Span, VIEW_W, at, rangeOf, signed, spanOf, spread, until, xOf, yOf } from "../chart/water";
import { Bead, Buoy, RangeSeg, Reader, ReplayButton, Sea, Seg, Trace } from "../components/Sea";
import { ErrorBanner, Loading, Status, templateTitle } from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { runtimeLabel } from "../data/runtime";
import { staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import { loadReturns } from "./returnsApi";
import { byStatus, statusOf } from "../data/status";

const POLL_MS = 15_000;

// Every bot's return series, keyed by bot id; null for a bot the collector has
// not written yet, which has no curve. Undefined until all have answered, so
// the picture is drawn once and not bot by bot.
function useSeries(bots: BotSummary[] | undefined) {
  const [series, setSeries] = useState<Record<string, BotReturnSeries | null>>();
  const ids = (bots ?? []).map((b) => b.bot_id).join(" ");
  useEffect(() => {
    if (!ids) return;
    let alive = true;
    void Promise.all(
      ids.split(" ").map(async (id) => [id, await loadReturns(id).catch(() => null)] as const),
    ).then((pairs) => alive && setSeries(Object.fromEntries(pairs)));
    return () => {
      alive = false;
    };
  }, [ids]);
  return series;
}

type ConfigInfo = { template: string | null; title: string | null; title_zh: string | null; engine: string | null };

// The listing route carries no config; the template name and engine line come
// from each bot's detail, fetched in parallel once the list is in.
function useConfigs(bots: BotSummary[] | undefined) {
  const [configs, setConfigs] = useState<Record<string, ConfigInfo>>({});
  const ids = (bots ?? []).map((b) => b.bot_id).join(" ");
  useEffect(() => {
    if (!ids) return;
    let alive = true;
    void Promise.all(
      ids.split(" ").map(async (id) => {
        const config = (await api.getBot(id).catch(() => null))?.config;
        const info: ConfigInfo = {
          template: config?.template_name ?? null,
          title: config?.title ?? null,
          title_zh: config?.title_zh ?? null,
          engine: config?.engine ?? null,
        };
        return [id, info] as const;
      }),
    ).then((pairs) => alive && setConfigs(Object.fromEntries(pairs)));
    return () => {
      alive = false;
    };
  }, [ids]);
  return configs;
}

type Kind = "all" | "live" | "paper";

export function Bots() {
  const t = useT();
  const { lang } = useLang();
  const { data, error, loading, reload } = useLoad(() => api.listBots(), "bots", POLL_MS);
  const bots = useMemo(() => (data ? byStatus(data.bots) : undefined), [data]);
  const series = useSeries(data?.bots);
  const configs = useConfigs(data?.bots);
  const catalog = useLoad(() => staticData.templates(), "templates:titles");
  const [range, setRange] = useState(DEFAULT_RANGE);
  const [kind, setKind] = useState<Kind>("all");
  const [hot, setHot] = useState<string | null>(null);
  const [unfolded, setUnfolded] = useState<{ live?: boolean; paper?: boolean }>({});
  const action = useAction();

  const { curves, axis } = useMemo(() => {
    const out: Record<string, Pt[]> = {};
    // One window for all, ending at the newest point of any: a bot that stopped
    // long ago would otherwise bring its own old window into the shared picture
    // and squeeze every other curve to one side.
    const to = Math.max(...Object.values(series ?? {}).flatMap((s) => (s?.points ?? []).map((p) => p.ts)));
    for (const [id, s] of Object.entries(series ?? {})) {
      const win = s && selectWindow(s, range, to);
      if (win?.kind === "ok") out[id] = win.view.map((p) => ({ ts: p.ts, v: p.return_pct }));
    }
    return { curves: out, axis: { from: to - (RANGES[range]!.days ?? 0) * 86400, to } };
  }, [series, range]);
  const shown = (bots ?? []).filter((b) => kind === "all" || (kind === "paper") === b.paper);
  // Switched-off bots are folded away, out of the list and the sea, until asked
  // for. A selection with nothing else has nothing to fold them behind.
  const isOff = (b: BotSummary) => statusOf(b) === "off";
  const allOff = shown.every(isOff);
  const inView = (b: BotSummary) => !isOff(b) || allOff || unfolded[b.paper ? "paper" : "live"] === true;
  const both = bots?.some((b) => b.paper) && bots.some((b) => !b.paper);

  const configName = (id: string) => {
    const c = configs[id];
    if (!c) return "…";
    if (!c.template) return "—";
    return templateTitle(catalog.data?.find((row) => row.name === c.template) ?? { ...c, name: c.template }, lang);
  };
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
          all={bots}
          contenders={bots.every(isOff) ? bots : bots.filter((b) => !isOff(b))}
          curves={curves}
          axis={axis}
          ready={series != null}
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
                        <div className={`fig${ret == null ? " none" : ret < 0 ? " down" : ""}`}>{signed(ret)}</div>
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
                        <div className="cfg" title={configs[b.bot_id]?.template ?? undefined}>
                          {configName(b.bot_id)}
                        </div>
                        <div className="hide-sm muted">
                          {b.bot_id in configs ? runtimeLabel(b.runtime, configs[b.bot_id]!.engine) : "…"}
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

// The curves of the bots in view in one sea, each ending in its bead and named beside it in
// a size that grows with how far it stands from the surface.
function Fleet({
  bots,
  all,
  contenders,
  curves,
  axis,
  ready,
  hot,
  onHot,
  range,
  onRange,
  kind,
  onKind,
}: {
  bots: BotSummary[];
  all: BotSummary[];
  /** The bots the headline may name as leading. */
  contenders: BotSummary[];
  curves: Record<string, Pt[]>;
  /** The time every curve is drawn over: the whole range asked for. */
  axis: Span;
  ready: boolean;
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
  const replay = useReplay(ready && span ? `${range}:${kind}:${span.from}:${span.to}` : "");

  const last = (b: BotSummary) => curves[b.bot_id]?.at(-1)?.v ?? null;
  const ranked = contenders.filter((b) => last(b) != null).sort((a, b) => last(b)! - last(a)!);
  const best = ranked[0];
  const sick = all.find((b) => statusOf(b) === "alarm");
  const running = all.filter((b) => b.phase === "running").length;
  const headline = sick
    ? t.bots.list.sick(sick.name, last(sick) == null ? null : signed(last(sick)), (last(sick) ?? 0) < 0)
    : best
      ? t.bots.list.leading(best.name, signed(last(best)))
      : t.bots.list.title;
  const sub = [
    t.bots.list.summary(running, all.length),
    sick && best && best !== sick ? t.bots.list.best(best.name, signed(last(best))) : null,
    kind ? t.bots.list.legend : null,
  ];

  const over = (
    <div className="over" ref={room}>
      <div className="lead">
        <h1>{headline}</h1>
        <div className="sub">
          {sick && (
            <Link to={`/bots/${encodeURIComponent(sick.bot_id)}`} className="btn alarm">
              {t.bots.list.goTo(sick.name)}
            </Link>
          )}
          <span>{sub.filter(Boolean).join(" · ")}</span>
        </div>
      </div>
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
        <div className="calm">{ready ? t.bots.detail.noReturnDataHint : t.common.loading}</div>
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
          className={`name${d.v < 0 ? " down" : ""}`}
          style={
            { top: places[i], height: wanted[i]!.h * fit, "--size": `${(wanted[i]!.size * fit).toFixed(1)}px` } as CSSProperties
          }
          onMouseEnter={() => onHot(d.b.bot_id)}
          onMouseLeave={() => onHot(null)}
        >
          <b>{signed(d.v)}</b>
          <span>{d.b.name}</span>
        </Link>
      ))}
    </Sea>
  );
}
