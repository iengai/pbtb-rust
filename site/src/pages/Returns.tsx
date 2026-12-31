import { useMemo, useState } from "react";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import type { BotAccount } from "../api/types";
import {
  Begins,
  ChartCaption,
  ConfigStrip,
  CurvePaths,
  useDay,
  useEmptyText,
  useRangeLabel,
} from "../chart/ReturnSea";
import { type ChartWindow, DEFAULT_RANGE, fmtMoney, selectWindow } from "../chart/returnCurve";
import { useReplay, useScrub } from "../chart/useReplay";
import { useRoom, useWidth } from "../chart/useWidth";
import {
  VIEW_W,
  dailyOf,
  daysBetween,
  niceTicks,
  periodUnder,
  rangeOf,
  signed,
  xOf,
  yOf,
} from "../chart/water";
import { Facts, RangeSeg, Reader, ReplayButton, Sea, Seg } from "../components/Sea";
import { AccountBadge, ErrorBanner, Loading } from "../components/ui";
import { byStatus, statusOf } from "../data/status";
import { useT } from "../i18n/locale";
import { PriceFeed, useDrawnSeries } from "./OpenPnl";
import { loadReturns } from "./returnsApi";

type Drawable = Extract<ChartWindow, { kind: "ok" }>;

// The returns page: one of the signed-in account's own bots at a time, day by
// day. The series carries a return index and, in the exchange's settlement
// coin, the realized PnL and the net money paid in; it is the owner's alone:
// the API reads it under their tenant.
export function Returns() {
  // Asked for with the bots, but drawn without: a slow or failed answer leaves the curves as collected.
  const { data } = useLoad(() => api.accounts(), "accounts:returns");
  return (
    <PriceFeed accounts={data?.accounts ?? []}>
      <ReturnsPage accounts={data?.accounts ?? []} />
    </PriceFeed>
  );
}

function ReturnsPage({ accounts }: { accounts: BotAccount[] }) {
  const t = useT();
  const rangeLabel = useRangeLabel();
  const emptyText = useEmptyText();
  const day = useDay();
  const bots = useLoad(() => api.listBots(), "bots");
  const [chosen, setChosen] = useState<string | null>(null);
  const [range, setRange] = useState(DEFAULT_RANGE);
  const scrub = useScrub();
  const [measure, width, narrow] = useWidth();
  const [room, top] = useRoom(narrow ? 330 : 250);
  const list = byStatus(bots.data?.bots ?? []);
  const bot = list.find((b) => b.bot_id === chosen) ?? list[0];
  const id = bot?.bot_id ?? "";
  const series = useLoad(() => (id ? loadReturns(id) : Promise.resolve(null)), `returns:${id}`);
  // While another bot's series loads, the hook still holds the one before it.
  const data = useDrawnSeries(series.loading ? null : series.data, accounts.find((a) => a.bot_id === id));
  const win = useMemo(() => (data ? selectWindow(data, range) : null), [data, range]);
  const ok = win?.kind === "ok" ? win : null;
  const days = useMemo(() => (ok ? dailyOf(ok.view) : null), [ok]);
  const replay = useReplay(ok ? `${id}:${ok.axis.from}:${ok.view.length}` : "");

  if (!bot) {
    return (
      <div className="wrap">
        <ErrorBanner error={bots.error} onRetry={bots.reload} />
        {bots.loading && !bots.data && <Loading what={t.returns.loadingBots} />}
        {bots.data && (
          <div className="blank">
            <h1>{t.returns.title}</h1>
            <p>{t.returns.noBots}</p>
          </div>
        )}
      </div>
    );
  }

  const title = (
    <div className="title">
      <h1>{bot.name}</h1>
      <AccountBadge paper={bot.paper} />
    </div>
  );
  const controls = (
    <div className="controls">
      {list.length > 1 && (
        <Seg
          label={t.returns.botLabel}
          options={list.map((b) => ({ v: b.bot_id, label: b.name }))}
          value={id}
          onChange={setChosen}
        />
      )}
      <RangeSeg value={range} onChange={setRange} />
      {ok && <ReplayButton replay={replay} days={daysBetween(ok.view[0]!.ts, ok.view.at(-1)!.ts)} />}
    </div>
  );

  if (!ok || !days) {
    const [text, hint] = win?.kind === "empty" ? emptyText(win) : [t.returns.noData, null];
    return (
      <>
        <Sea
          height={top + 160}
          zero={top + 40}
          over={
            <div className="over" ref={room}>
              <div className="lead">
                {title}
                <div className="still">
                  {series.loading ? t.common.loading : text}
                  {!series.loading && hint && <div className="hint">{hint}</div>}
                </div>
              </div>
              {controls}
            </div>
          }
        />
        <div className="wrap">
          <ErrorBanner error={series.error} onRetry={series.reload} />
        </div>
      </>
    );
  }

  const { bars, money } = days;
  const fmt = (v: number) => (money ? fmtMoney(v, ok.quote) : signed(v));
  const height = top + (narrow ? 290 : 400);
  const values = rangeOf(
    bars.map((b) => b.v),
    money ? 0.01 : 0.1,
  );
  const y = yOf(values, top, height - 58);
  // One slot for every day of the window, so a day without data stays empty.
  const n = Math.max(1, daysBetween(ok.axis.from, ok.axis.to));
  const slots = bars.map((b) => Math.max(0, n - 1 - daysBetween(b.ts, ok.axis.to)));
  const stroke = Math.max(1, Math.min(18, (width / n) * 0.62));
  // Round caps reach half a stroke past each end, so a stick starts that far
  // from the surface and stops that far short of its value.
  const cap = stroke / 2;
  const sticks = (up: boolean) =>
    bars
      .map((b, i) => {
        const grown = Math.max(0, Math.min(1, replay.f * bars.length - i));
        if (!grown || b.v === 0 || b.v > 0 !== up) return "";
        const x = (((slots[i]! + 0.5) / n) * VIEW_W).toFixed(2);
        const end = y(b.v * grown);
        const from = y(0) + (up ? -cap : cap);
        const to = up ? Math.min(from - 0.1, end + cap) : Math.max(from + 0.1, end - cap);
        return `M${x} ${from.toFixed(1)}V${to.toFixed(1)}`;
      })
      .join("");
  const want = scrub.at == null ? 0 : Math.floor(scrub.at * n);
  const at =
    replay.f === 1 && scrub.at != null
      ? slots.reduce((best, s, i) => (Math.abs(s - want) < Math.abs(slots[best]! - want) ? i : best), 0)
      : null;
  // The day read, as the share of the window at which the curve below reaches
  // it: a stick stands in the middle of its slot, the curve's point does not.
  const { from, to } = ok.axis;
  const read = at == null ? null : (bars[at]!.ts - from) / (to - from);
  const seen = bars.slice(0, Math.max(1, Math.round(replay.f * bars.length)));
  const total = money
    ? seen.reduce((sum, b) => sum + b.v, 0)
    : (ok.view[seen.length]?.return_pct ?? ok.stats.ret);
  const shown = at == null ? total : bars[at]!.v;
  const label = rangeLabel(ok.stats.label);
  const best = bars.reduce((m, b) => (b.v > m.v ? b : m));
  const worst = bars.reduce((m, b) => (b.v < m.v ? b : m));
  const [figure, unit] = money ? splitUnit(fmt(shown)) : [fmt(shown), null];

  return (
    <>
      <Sea
        height={height}
        zero={y(0)}
        ticks={niceTicks(values).map((v) => ({
          y: y(v),
          zero: v === 0,
          label: narrow ? "" : v === 0 ? t.common.sea.surfaceZero : `${v > 0 ? "+" : "−"}${Math.abs(v)}${money ? "" : "%"}`,
        }))}
        over={
          <div className="over" ref={room}>
            <div className="lead">
              {title}
              <div className={`big money${shown < 0 ? " down" : ""}`}>
                {figure}
                {unit && <small>{unit}</small>}
              </div>
              <div className="under">
                {at == null
                  ? money
                    ? t.returns.windowPnl(label)
                    : t.returns.windowReturn(label)
                  : money
                    ? t.returns.dayPnl(day(bars[at]!.ts))
                    : t.returns.dayReturn(day(bars[at]!.ts))}
              </div>
            </div>
            {controls}
          </div>
        }
      >
        <div className="plot" ref={measure}>
          <svg
            viewBox={`0 0 ${VIEW_W} ${height}`}
            preserveAspectRatio="none"
            role="img"
            aria-label={`${bot.name}: ${label} ${money ? fmt(ok.stats.pnl ?? 0) : ""} ${signed(ok.stats.ret)}`}
          >
            <path className="stick" d={sticks(true)} strokeWidth={stroke} />
            <path className="stick down" d={sticks(false)} strokeWidth={stroke} />
          </svg>
          {at != null && <div className="cursor" style={{ left: `${((slots[at]! + 0.5) / n) * 100}%`, top }} />}
          <Begins since={ok.since} refunded={ok.reset != null} reset={ok.earlier.length > 0 ? ok.view[0]!.ts : undefined} counted={ok.paidSince != null} x={xOf(ok.axis)} top={y(0)} />
          <Reader scrub={scrub} />
          <span className="from">{day(from)}</span>
          <span className="to">{day(to)}</span>
        </div>
      </Sea>
      <div className="wrap">
        <ErrorBanner error={series.error} onRetry={series.reload} />
        <Facts
          items={[
            { k: ok.paidSince != null ? t.returns.tile.returnSince(day(ok.paidSince)) : t.returns.tile.return(label), v: signed(ok.stats.ret) },
            { k: t.returns.tile.peak, v: signed(ok.stats.peak) },
            { k: t.returns.tile.bestDay, v: fmt(best.v), note: day(best.ts) },
            { k: t.returns.tile.worstDay, v: fmt(worst.v), note: day(worst.ts) },
            ...(ok.stats.totalPnl != null
              ? [{ k: t.returns.tile.totalPnl, v: fmtMoney(ok.stats.totalPnl, ok.quote) }]
              : []),
          ]}
        />
        <section>
          <h2>{t.returns.cumulative}</h2>
          <Cumulative win={ok} paper={bot.paper} at={read} />
        </section>
        <ConfigStrip periods={ok.periods} on={periodUnder(ok, read)} now={["off", "alarm"].includes(statusOf(bot)) ? null : Date.now() / 1000} />
        <div className="note">
          {t.returns.lead}
          {ok.caption && (
            <>
              <br />
              <ChartCaption caption={ok.caption} />
            </>
          )}
        </div>
      </div>
    </>
  );
}

// `+16.20 USDT` as its figure and its coin, which is set smaller.
function splitUnit(text: string): [string, string | null] {
  const cut = text.lastIndexOf(" ");
  return cut < 0 ? [text, null] : [text.slice(0, cut), text.slice(cut + 1)];
}

const HEIGHT = 240;

/** The window's cumulative return under the daily sticks, read by the same pointer. */
function Cumulative({ win, paper, at }: { win: Drawable; paper: boolean; at: number | null }) {
  const t = useT();
  const pts = win.view.map((p) => ({ ts: p.ts, v: p.return_pct }));
  const x = xOf(win.axis);
  const y = yOf(
    rangeOf(
      pts.map((p) => p.v),
      0.5,
    ),
    30,
    HEIGHT - 30,
  );
  return (
    <div className="cumulative" style={{ height: HEIGHT }}>
      <svg
        viewBox={`0 0 ${VIEW_W} ${HEIGHT}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={`${t.returns.cumulative}: ${signed(win.stats.ret)}`}
      >
        <path className="base" d={`M0 ${y(0).toFixed(1)}H${VIEW_W}`} />
        <CurvePaths pts={pts} x={x} y={y} paper={paper} pools />
      </svg>
      {at != null && <div className="cursor" style={{ left: `${at * 100}%`, top: 0, bottom: 0 }} />}
      <span style={{ top: 0 }}>{t.returns.highest(signed(win.stats.peak))}</span>
      <span style={{ bottom: 0 }}>{t.returns.lowest(signed(Math.min(...pts.map((p) => p.v))))}</span>
    </div>
  );
}
