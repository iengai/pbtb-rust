import { type ReactNode, useMemo } from "react";
import { Link } from "react-router-dom";
import { useLoad } from "../api/hooks";
import { Buoy, RangeSeg, Reader, ReplayButton, Sea, type Tick } from "../components/Sea";
import { templateTitle } from "../components/ui";
import { staticData } from "../data/static";
import { useLang, useT } from "../i18n/locale";
import {
  type ChartWindow,
  RANGES,
  type RangeLabel,
  type WindowCaption,
  fmtDate,
  fmtMinute,
  fmtMoney,
  runDays,
} from "./returnCurve";
import { type Replay, type Scrub, useReplay } from "./useReplay";
import { useNarrow, useRoom } from "./useWidth";
import {
  type Pt,
  type Range,
  VIEW_W,
  at,
  dayOf,
  daysBetween,
  niceTicks,
  periodUnder,
  pool,
  rangeOf,
  shareOf,
  signed,
  trail,
  until,
  xOf,
  yOf,
} from "./water";

// The name of the window a curve covers: a re-funding era, all of history, or
// the preset's own length.
export function useRangeLabel(): (label: RangeLabel) => string {
  const t = useT();
  return (label) => {
    if (label.kind === "sinceRefunding") return t.returns.range.sinceRefunding;
    if (label.kind === "total") return t.returns.range.total;
    const days = RANGES.find((r) => r.k === label.k)?.days;
    return days ? t.common.sea.lastDays(days) : label.k;
  };
}

/** A day of the year in the reader's language. The year is implied by the window. */
export function useDay(): (sec: number) => string {
  const t = useT();
  const { lang } = useLang();
  return useMemo(() => {
    const month = new Intl.DateTimeFormat(lang === "zh" ? "zh-CN" : "en-US", { month: "short", timeZone: "UTC" });
    return (sec) => {
      const d = new Date(sec * 1000);
      return t.returns.chart.axisDate(month.format(d), d.getUTCDate());
    };
  }, [lang, t]);
}

/** What a drawn window covers, and since when it has data if not from its start. */
export function useSpanText(): (win: Extract<ChartWindow, { kind: "ok" }>) => string {
  const t = useT();
  const day = useDay();
  const rangeLabel = useRangeLabel();
  return (win) => {
    const { label } = win.stats;
    const name = rangeLabel(label);
    if (win.paidSince != null) return t.returns.range.paidSince(day(win.paidSince));
    if (win.since == null) return name;
    if (win.earlier.length > 0) return t.returns.range.sinceReset(day(win.since));
    return `${name} · ${label.kind === "sinceRefunding" ? day(win.since) : t.returns.range.dataFrom(day(win.since))}`;
  };
}

/** The surface and the round values around it, as the sea draws them. */
export function useTicks(): (range: Range, y: (v: number) => number, labelled: boolean) => Tick[] {
  const t = useT();
  return (range, y, labelled) =>
    niceTicks(range).map((v) => ({
      y: y(v),
      zero: v === 0,
      label: !labelled ? "" : v === 0 ? t.common.sea.surface : `${v > 0 ? "+" : "−"}${Math.abs(v)}%`,
    }));
}

// The provenance line under a chart: exchange, span, method, era and freshness.
export function ChartCaption({ caption }: { caption: WindowCaption }) {
  const t = useT();
  return (
    <>
      {t.returns.chart.caption({
        exchange: caption.exchange,
        days: caption.days,
        resetAt: caption.resetAt != null ? fmtDate(caption.resetAt) : null,
        updatedAt: fmtMinute(caption.updatedAt),
        onPaidIn: caption.onPaidIn,
      })}
    </>
  );
}

/** Why a window has no curve, and what that means, in the reader's language. */
export function useEmptyText(): (win: Extract<ChartWindow, { kind: "empty" }>) => [string, string | null] {
  const t = useT();
  const rangeLabel = useRangeLabel();
  const e = t.returns.chart.empty;
  return (win) =>
    win.reason === "noData"
      ? [e.noData, null]
      : win.reason === "resetAfterWindow"
        ? [e.refunded(fmtDate(win.resetAt)), e.refundedHint]
        : [e.wipedOut(rangeLabel(win.label)), e.wipedOutHint];
}

export type Named = (id: string) => { label: string; href: string | null };

// A period quotes the template's id; it is read by its title, and an id the
// catalogue does not list (an archived or private template) as itself, with no
// page to link to. A window with nothing to name skips the catalogue.
export function useTemplateNames(needed: boolean): Named {
  const { lang } = useLang();
  const catalog = useLoad(
    () => (needed ? staticData.templates() : Promise.resolve(null)),
    needed ? "templates:titles" : "templates:unused",
  );
  return (id) => {
    const tpl = catalog.data?.find((row) => row.name === id);
    return tpl
      ? { label: templateTitle(tpl, lang), href: `/configs/${encodeURIComponent(tpl.name)}` }
      : { label: id, href: null };
  };
}

/** The configs that ran inside the window, right under its curve: each stands below the days it ran there, with its name, and
 *  the line under them names every one in full, as a short run leaves its bar no room to. `now` ends the run of the current
 *  config: null where a stopped bot's end is not known. `named` knows templates the public catalogue does not list. */
export function ConfigStrip({
  win,
  at,
  now,
  named,
}: {
  win: Extract<ChartWindow, { kind: "ok" }>;
  /** Where the pointer reads the curve. */
  at: number | null;
  now: number | null;
  named?: (id: string) => ReturnType<Named> | null;
}) {
  const t = useT();
  const { periods } = win;
  const listed = useTemplateNames(periods.some((p) => !named?.(p.template_name)));
  if (periods.length === 0) return null;
  const x = xOf(win.axis);
  const on = periodUnder(win, at);
  const rows = periods.map((p) => ({ p, ...(named?.(p.template_name) ?? listed(p.template_name)) }));
  const text = ({ p, label }: (typeof rows)[number]) => {
    const until = p.run.until ?? now;
    const days = runDays(p.run, now);
    if (until == null || days == null) return `${label} · ${fmtDate(p.run.since)}`;
    // A stopped bot's run ends on the day it was last seen, a going one's today.
    const going = p.run.until == null && Date.now() / 1000 - until < 86400;
    return t.returns.chart.periodTitle(label, fmtDate(p.run.since), going ? null : fmtDate(until), days);
  };
  return (
    <div className="ran">
      <div className="periods">
        {rows.map((row, i) => {
          const { p, label, href } = row;
          const props = {
            title: text(row),
            className: `period${i === on ? " on" : ""}`,
            style: { left: `${x(p.start) / 10}%`, width: `${(x(p.end) - x(p.start)) / 10}%` },
          };
          return href ? (
            <Link key={p.start} to={href} {...props}>
              {label}
            </Link>
          ) : (
            <div key={p.start} {...props}>
              {label}
            </div>
          );
        })}
      </div>
      <ol>
        {rows.map((row, i) => (
          <li key={row.p.start} className={i === on ? "on" : undefined}>
            {text(row)}
          </li>
        ))}
      </ol>
    </div>
  );
}

/** One curve: its glow and its line, coral once it ends below the surface. `pools` also fills the area
 *  between it and the surface, for a picture that holds no other curve. */
export function CurvePaths({
  pts,
  x,
  y,
  paper,
  pools,
}: {
  pts: Pt[];
  x: (ts: number) => number;
  y: (v: number) => number;
  paper?: boolean;
  pools?: boolean;
}) {
  const down = (pts[pts.length - 1]?.v ?? 0) < 0;
  const line = trail(pts, x, y);
  return (
    <>
      {pools && <path d={pool(pts, x, y, "up")} className="pool" />}
      {pools && <path d={pool(pts, x, y, "down")} className="pool down" />}
      {!paper && <path d={line} className={`glow wide${down ? " down" : ""}`} />}
      {!paper && <path d={line} className={`glow${down ? " down" : ""}`} />}
      <path d={line} className={`curve${paper ? " paper" : ""}${down ? " down" : ""}`} />
    </>
  );
}

// One bot's return over a window as the page's opening picture: the figure in
// large, the curve, where its config changed, and the reading under the
// pointer. `replay` and `scrub` belong to the page, whose strip of configs
// follows the same reading.
export function CurveSea({
  win,
  loading,
  paper,
  running,
  alarm,
  title,
  message,
  range,
  onRange,
  scrub,
  lead,
}: {
  win: ChartWindow | null;
  loading: boolean;
  paper: boolean;
  running?: boolean;
  alarm?: boolean;
  title: ReactNode;
  /** What to say when there is no series at all. */
  message?: ReactNode;
  range: number;
  onRange: (i: number) => void;
  scrub: Scrub;
  /** Stands in for the opening figure while no day is being read off the curve. */
  lead?: (own: ReactNode) => ReactNode;
}) {
  const t = useT();
  const day = useDay();
  const ticksOf = useTicks();
  const emptyText = useEmptyText();
  const rangeLabel = useRangeLabel();
  const spanText = useSpanText();
  const narrow = useNarrow();
  const ok = win?.kind === "ok" ? win : null;
  const pts = useMemo<Pt[]>(() => ok?.view.map((p) => ({ ts: p.ts, v: p.return_pct })) ?? [], [ok]);
  const past = useMemo<Pt[][]>(() => ok?.earlier.map((e) => e.map((p) => ({ ts: p.ts, v: p.return_pct }))) ?? [], [ok]);
  const span = ok?.axis;
  const replay: Replay = useReplay(span ? `${span.from}:${span.to}` : "");
  const [room, top] = useRoom(narrow ? 260 : 250);
  const height = top + (narrow ? 310 : 410);

  const controls = (
    <div className="controls">
      <RangeSeg value={range} onChange={onRange} />
      {ok && <ReplayButton replay={replay} days={daysBetween(pts[0]!.ts, pts[pts.length - 1]!.ts)} />}
    </div>
  );

  if (!ok || !span) {
    const [text, hint] = win?.kind === "empty" ? emptyText(win) : [null, null];
    return (
      <Sea
        height={top + 160}
        zero={top + 40}
        over={
          <div className="over" ref={room}>
            <div className="lead">
              {title}
              <div className="still">
                {loading ? t.common.loading : (text ?? message)}
                {!loading && hint && <div className="hint">{hint}</div>}
              </div>
            </div>
            {controls}
          </div>
        }
      />
    );
  }

  const values = rangeOf(
    [...past.flat(), ...pts].map((p) => p.v),
    2,
  );
  const y = yOf(values, top, height - 66);
  const x = xOf(span);
  const reading = replay.f === 1 && scrub.at != null;
  // The reading snaps to the daily close nearest the pointer.
  const near = reading
    ? [...past.flat(), ...pts].reduce((best, p) => {
        const want = span.from + scrub.at! * (span.to - span.from);
        return Math.abs(p.ts - want) < Math.abs(best.ts - want) ? p : best;
      })
    : null;
  // The replay runs from the running account's first point.
  const first = pts[0]!.ts;
  const ts = near ? near.ts : first + replay.f * (pts[pts.length - 1]!.ts - first);
  const now = near ? near.v : (at(pts, ts) ?? pts[pts.length - 1]!.v);
  const drawn = near ? pts : until(pts, ts);
  const money = near ? [...ok.earlier.flat(), ...ok.view].find((p) => p.ts === near.ts)?.realized_usdt : null;
  const point = near ? ok.view.find((p) => p.ts === near.ts) : undefined;
  const made = point?.day;
  const alone = !near || (made && !made.whole) ? null : made ? shareOf(made) : point && ok.onPaidIn ? (point.day_pct ?? null) : dayOf([...past, pts].find((c) => c.includes(near))!, near.ts);
  const cursor = near != null || replay.playing;

  const figure = (
    <>
      <div className={`big${now < 0 ? " down" : ""}`}>{signed(now)}</div>
      <div className="under">
        {near
          ? made
            ? `${t.returns.chart.upTo(day(near.ts))} · ${(made.whole ? t.returns.chart.dayMade : t.returns.chart.dayRealized)(fmtMoney(made.usdt, ok.quote), alone == null ? null : signed(alone))}`
            : [t.returns.chart.upTo(day(near.ts)), alone != null ? `${t.returns.chart.dayRow} ${signed(alone)}` : null, money != null ? `${t.returns.chart.pnlRow} ${fmtMoney(money, ok.quote)}` : null]
              .filter(Boolean)
              .join(" · ")
          : spanText(ok)}
      </div>
    </>
  );

  return (
    <Sea
      height={height}
      zero={y(0)}
      ticks={ticksOf(values, y, true)}
      over={
        <div className="over" ref={room}>
          <div className="lead">
            {title}
            {lead && !cursor ? lead(figure) : figure}
          </div>
          {controls}
        </div>
      }
    >
      <div className="plot">
        <svg viewBox={`0 0 ${VIEW_W} ${height}`} preserveAspectRatio="none" role="img" aria-label={`${t.returns.chart.aria}: ${rangeLabel(ok.stats.label)} ${signed(ok.stats.ret)}`}>
          {past.map((curve) => (
            <g key={curve[0]!.ts} className="past">
              <CurvePaths pts={curve} x={x} y={y} paper={paper} pools />
            </g>
          ))}
          <CurvePaths pts={drawn} x={x} y={y} paper={paper} pools />
        </svg>
        <Begins since={ok.since} refunded={ok.reset != null} reset={past.length > 0 ? first : undefined} counted={ok.paidSince != null} x={x} top={y(0)} />
        {ok.switches
          .filter((s) => s.ts > first && s.ts <= ts)
          .map((s) => (
            <div key={s.ts} className="mark" style={{ left: `${x(s.ts) / 10}%`, top: y(at(pts, s.ts) ?? 0) }} />
          ))}
        {cursor && <div className="cursor" style={{ left: `${x(ts) / 10}%`, top }} />}
        <Buoy
          x={x(ts) / VIEW_W}
          y={y(now)}
          size={narrow ? 18 : 26}
          paper={paper}
          down={now < 0}
          bob={running && replay.f === 1 && !near}
          alarm={alarm && replay.f === 1}
        />
        <Reader scrub={scrub} />
        <span className="from">{day(span.from)}</span>
        <span className={`to${cursor ? " live" : ""}`}>{day(ts)}</span>
      </div>
    </Sea>
  );
}

/** Marks where the running account's data begins, when that is well inside the window. */
export function Begins({
  since,
  refunded,
  reset,
  counted,
  x,
  top,
}: {
  since: number | null;
  /** The data before it belongs to an earlier stake, which the window leaves out. */
  refunded?: boolean;
  /** Where the running account opens, when the curve before it is an earlier account's. */
  reset?: number;
  /** The returns count from there, whatever data is older. */
  counted?: boolean;
  x: (ts: number) => number;
  top: number;
}) {
  const t = useT();
  const day = useDay();
  if (since == null) return null;
  const left = x(reset ?? since);
  return (
    <div className={`mark begins${left > VIEW_W * 0.3 ? " late" : ""}`} style={{ left: `${left / 10}%`, top }}>
      <span>{counted ? t.returns.range.countedFrom(day(since)) : reset != null ? t.returns.range.resetOn(day(since)) : refunded ? t.returns.range.refundedOn(day(since)) : t.returns.range.dataFrom(day(since))}</span>
    </div>
  );
}
