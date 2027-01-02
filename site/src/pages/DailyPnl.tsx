import { useMemo } from "react";
import { useDay, useRangeLabel } from "../chart/ReturnSea";
import { type ChartWindow, fmtMoney } from "../chart/returnCurve";
import { useScrub } from "../chart/useReplay";
import { useWidth } from "../chart/useWidth";
import { VIEW_W, dailyOf, daysBetween, rangeOf, signed, yOf } from "../chart/water";
import { Facts, Reader } from "../components/Sea";
import { useT } from "../i18n/locale";

const HEIGHT = 220;

/** What each day of the window made, a stick a day, read with the pointer; over it the window's best and worst day. */
export function DailyPnl({ win, name }: { win: Extract<ChartWindow, { kind: "ok" }>; name: string }) {
  const t = useT().returns;
  const day = useDay();
  const label = useRangeLabel()(win.stats.label);
  const scrub = useScrub();
  const [measure, width] = useWidth();
  const { bars, money } = useMemo(() => dailyOf(win.view, win.realizedDays), [win]);
  if (bars.length === 0) return null;

  const fmt = (v: number) => (money ? fmtMoney(v, win.quote) : signed(v));
  const { from, to } = win.axis;
  // One slot for every day of the window, so a day without data stays empty.
  const n = Math.max(1, daysBetween(from, to));
  const slots = bars.map((b) => Math.max(0, n - 1 - daysBetween(b.ts, to)));
  const middle = (i: number) => (slots[i]! + 0.5) / n;
  const stroke = Math.max(1, Math.min(18, (width / n) * 0.62));
  const y = yOf(
    rangeOf(
      bars.map((b) => b.v),
      money ? 0.01 : 0.1,
    ),
    8,
    HEIGHT - 8,
  );
  // Round caps reach half a stroke past each end, so a stick starts that far
  // from the surface and stops that far short of its value.
  const cap = stroke / 2;
  const sticks = (up: boolean) =>
    bars
      .map((b, i) => {
        if (b.v === 0 || b.v > 0 !== up) return "";
        const start = y(0) + (up ? -cap : cap);
        const end = up ? Math.min(start - 0.1, y(b.v) + cap) : Math.max(start + 0.1, y(b.v) - cap);
        return `M${(middle(i) * VIEW_W).toFixed(2)} ${start.toFixed(1)}V${end.toFixed(1)}`;
      })
      .join("");
  const want = scrub.at == null ? null : Math.floor(scrub.at * n);
  const read = want == null ? null : slots.reduce((best, s, i) => (Math.abs(s - want) < Math.abs(slots[best]! - want) ? i : best), 0);
  const best = bars.reduce((m, b) => (b.v > m.v ? b : m));
  const worst = bars.reduce((m, b) => (b.v < m.v ? b : m));
  const title = money ? t.dailyPnl : t.dailyReturn;

  return (
    <section>
      <div className="sec-head">
        <div>
          <h2>{title}</h2>
          <span>{read == null ? label : t.dayRead(day(bars[read]!.ts), fmt(bars[read]!.v))}</span>
        </div>
      </div>
      <Facts
        items={[
          { k: t.tile.bestDay, v: fmt(best.v), note: day(best.ts) },
          { k: t.tile.worstDay, v: fmt(worst.v), note: day(worst.ts) },
        ]}
      />
      <div className="daily" ref={measure} style={{ height: HEIGHT }}>
        <svg viewBox={`0 0 ${VIEW_W} ${HEIGHT}`} preserveAspectRatio="none" role="img" aria-label={`${name}: ${title}, ${label}`}>
          <path className="base" d={`M0 ${y(0).toFixed(1)}H${VIEW_W}`} />
          <path className="stick" d={sticks(true)} strokeWidth={stroke} />
          <path className="stick down" d={sticks(false)} strokeWidth={stroke} />
        </svg>
        {read != null && <div className="cursor" style={{ left: `${middle(read) * 100}%` }} />}
        <Reader scrub={scrub} />
      </div>
      <div className="daily-span">
        <span>{day(from)}</span>
        <span>{day(to)}</span>
      </div>
    </section>
  );
}
