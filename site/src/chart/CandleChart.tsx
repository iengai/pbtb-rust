import {
  type AutoscaleInfo,
  type IChartApi,
  type IPriceLine,
  type ISeriesApi,
  type ISeriesMarkersPluginApi,
  type Time,
  type UTCTimestamp,
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  HistogramSeries,
  LineStyle,
  TickMarkType,
  createChart,
  createSeriesMarkers,
} from "lightweight-charts";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { type Candle, type Interval, decimalsOf } from "../data/klines";
import { useLang, useT } from "../i18n/locale";
import { fmtBig } from "../pages/paperFormat";
import { rangeWith } from "./coinMarks";

/** A price the chart draws a line at. */
export type Level = { price: number; title: string; tone: "buy" | "sell" | "text"; dashed: boolean };
export type Mark = { start_ms: number; buy: boolean; text: string };

// Past this many, the words cover the candles; the arrows alone stay.
const MARKS_WITH_TEXT = 60;
const OPENS_ON = 120;

const dark = window.matchMedia("(prefers-color-scheme: dark)");
const watchTheme = (changed: () => void) => {
  dark.addEventListener("change", changed);
  return () => dark.removeEventListener("change", changed);
};

const at = (ms: number) => (ms / 1000) as UTCTimestamp;
const two = (n: number) => String(n).padStart(2, "0");
/** A candle's time as the trade list writes it; a day's candle is Bybit's, which is a UTC day. */
function stamp(seconds: number, interval: Interval) {
  const d = new Date(seconds * 1000);
  if (interval === "D") return d.toISOString().slice(0, 10);
  return `${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}`;
}
function tick(seconds: number, type: TickMarkType, interval: Interval) {
  const text = stamp(seconds, interval);
  if (interval === "D") return type === TickMarkType.Year ? text.slice(0, 4) : text.slice(5);
  const clock = text.slice(6);
  if (type >= TickMarkType.Time) return clock;
  return clock === "00:00" ? text.slice(0, 5) : text;
}

type Parts = {
  chart: IChartApi;
  price: ISeriesApi<"Candlestick">;
  volume: ISeriesApi<"Histogram">;
  marks: ISeriesMarkersPluginApi<Time>;
  color: (name: string) => string;
};

/** Candles with volume, trade marks and price levels, panned and zoomed like an exchange's. */
export default function CandleChart(props: {
  candles: Candle[];
  interval: Interval;
  marks: Mark[];
  levels: Level[];
  label: string;
  onOldest: () => void;
}) {
  const theme = useSyncExternalStore(watchTheme, () => dark.matches);
  // The library takes colours, not CSS variables, so a theme is a chart of its own; an interval too, for its opening view.
  return <Drawn key={`${theme}:${props.interval}`} {...props} />;
}

function Drawn({
  candles,
  interval,
  marks,
  levels,
  label,
  onOldest,
}: {
  candles: Candle[];
  interval: Interval;
  marks: Mark[];
  levels: Level[];
  label: string;
  onOldest: () => void;
}) {
  const t = useT().bots.coinChart;
  const { lang } = useLang();
  const box = useRef<HTMLDivElement>(null);
  const parts = useRef<Parts | null>(null);
  const near = useRef<number[]>([]);
  const oldest = useRef(onOldest);
  oldest.current = onOldest;
  const [pointed, setPointed] = useState<number | null>(null);
  const decimals = decimalsOf(candles);

  useEffect(() => {
    const style = getComputedStyle(document.documentElement);
    const color = (name: string) => style.getPropertyValue(`--${name}`).trim();
    const [up, down] = [color("buy"), color("sell")];
    const chart = createChart(box.current!, {
      autoSize: true,
      layout: {
        background: { type: ColorType.Solid, color: "transparent" },
        textColor: color("muted"),
        fontFamily: getComputedStyle(document.body).fontFamily,
      },
      grid: { vertLines: { color: color("raise") }, horzLines: { color: color("raise") } },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: color("line"), scaleMargins: { top: 0.08, bottom: 0.2 } },
      timeScale: {
        borderColor: color("line"),
        timeVisible: true,
        secondsVisible: false,
        rightOffset: 6,
        tickMarkFormatter: (time: Time, type: TickMarkType) => tick(time as number, type, interval),
      },
      localization: { timeFormatter: (time: Time) => stamp(time as number, interval) },
      // A finger moving up or down scrolls the page.
      handleScroll: { vertTouchDrag: false },
    });
    const price = chart.addSeries(CandlestickSeries, {
      upColor: up,
      wickUpColor: up,
      borderUpColor: up,
      downColor: down,
      wickDownColor: down,
      borderDownColor: down,
      autoscaleInfoProvider: (own: () => AutoscaleInfo | null) => {
        const info = own();
        if (!info?.priceRange) return info;
        const { min, max } = rangeWith({ min: info.priceRange.minValue, max: info.priceRange.maxValue }, near.current);
        return { ...info, priceRange: { minValue: min, maxValue: max } };
      },
    });
    const volume = chart.addSeries(HistogramSeries, {
      priceScaleId: "volume",
      priceFormat: { type: "volume" },
      lastValueVisible: false,
      priceLineVisible: false,
    });
    volume.priceScale().applyOptions({ scaleMargins: { top: 0.84, bottom: 0 } });
    chart.timeScale().subscribeVisibleLogicalRangeChange((range) => {
      if (range && range.from < 20) oldest.current();
    });
    chart.subscribeCrosshairMove((e) => setPointed(e.time == null ? null : (e.time as number) * 1000));
    parts.current = { chart, price, volume, marks: createSeriesMarkers(price, []), color };
    return () => {
      parts.current = null;
      chart.remove();
    };
  }, [interval]);

  const placed = useRef(false);
  useEffect(() => {
    const p = parts.current;
    if (!p || candles.length === 0) return;
    // The theme's colours are #rrggbb, and the library reads no `color-mix`.
    const faint = (name: string) => `${p.color(name)}59`;
    p.price.applyOptions({ priceFormat: { type: "price", precision: decimals, minMove: 10 ** -decimals } });
    p.price.setData(candles.map((c) => ({ time: at(c.start_ms), open: c.open, high: c.high, low: c.low, close: c.close })));
    p.volume.setData(
      candles.map((c) => ({ time: at(c.start_ms), value: c.volume, color: faint(c.close < c.open ? "sell" : "buy") })),
    );
    if (placed.current) return;
    placed.current = true;
    p.chart.timeScale().setVisibleLogicalRange({ from: candles.length - OPENS_ON, to: candles.length + 6 });
  }, [candles, decimals]);

  useEffect(() => {
    const p = parts.current;
    p?.marks.setMarkers(
      marks.map((m) => ({
        time: at(m.start_ms),
        position: m.buy ? "belowBar" : "aboveBar",
        shape: m.buy ? "arrowUp" : "arrowDown",
        color: p.color(m.buy ? "buy" : "sell"),
        text: marks.length > MARKS_WITH_TEXT ? undefined : m.text,
      })),
    );
  }, [marks]);

  useEffect(() => {
    const p = parts.current;
    if (!p) return;
    near.current = levels.map((l) => l.price);
    const lines: IPriceLine[] = levels.map((l) =>
      p.price.createPriceLine({
        price: l.price,
        title: l.title,
        color: p.color(l.tone),
        lineWidth: 1,
        lineStyle: l.dashed ? LineStyle.Dashed : LineStyle.Solid,
        axisLabelVisible: true,
      }),
    );
    return () => {
      if (parts.current === p) for (const line of lines) p.price.removePriceLine(line);
    };
  }, [levels]);

  const read = candles.find((c) => c.start_ms === pointed) ?? candles.at(-1);
  const change = read && read.open > 0 ? (read.close / read.open - 1) * 100 : 0;
  return (
    <div className="candles">
      {read && (
        <div className="ohlc" aria-hidden="true">
          {(["open", "high", "low", "close"] as const).map((k) => (
            <span key={k}>
              {k[0]!.toUpperCase()} <b>{read[k].toFixed(decimals)}</b>
            </span>
          ))}
          <span className={`fill ${change < 0 ? "sell" : "buy"}`}>
            {change < 0 ? "−" : "+"}
            {Math.abs(change).toFixed(2)}%
          </span>
          <span>
            {t.volume} <b>{fmtBig(read.volume, lang)}</b>
          </span>
          {/* An API older than this page sends no turnover. */}
          {!Number.isNaN(read.turnover) && (
            <span>
              {t.turnover} <b>{fmtBig(read.turnover, lang)}</b>
            </span>
          )}
        </div>
      )}
      <div className="canvas" ref={box} role="img" aria-label={label} />
    </div>
  );
}
