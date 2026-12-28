import { type PointerEvent, useState } from "react";
import { useT } from "../i18n/locale";

const KEY = "pbtb.railWidth";
const LEAST = 200;
const MOST = 480;
const DEFAULT = 264;
const STEP = 16;

const clamp = (w: number) => Math.round(Math.min(MOST, Math.max(LEAST, w)));

/** The width of the column beside a bot's page, kept in this browser. */
export function useRailWidth(): [number, (w: number) => void] {
  const [width, setWidth] = useState(() => {
    try {
      return clamp(Number(localStorage.getItem(KEY)) || DEFAULT);
    } catch {
      return DEFAULT;
    }
  });
  const set = (w: number) => {
    setWidth(clamp(w));
    try {
      localStorage.setItem(KEY, String(clamp(w)));
    } catch {
      // Without storage the width lasts as long as the page.
    }
  };
  return [width, set];
}

/** The column's edge: dragged, moved with the arrow keys, or put back by a double press. */
export function RailGrip({ width, onWidth }: { width: number; onWidth: (w: number) => void }) {
  const t = useT();
  const drag = (e: PointerEvent<HTMLDivElement>) => {
    if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
    onWidth(e.clientX - e.currentTarget.parentElement!.getBoundingClientRect().left);
  };
  return (
    <div
      className="rail-grip"
      role="separator"
      aria-orientation="vertical"
      aria-label={t.bots.rail.resize}
      aria-valuemin={LEAST}
      aria-valuemax={MOST}
      aria-valuenow={width}
      title={t.bots.rail.resize}
      tabIndex={0}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        // Keeps the drag from selecting the page's text.
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={drag}
      onDoubleClick={() => onWidth(DEFAULT)}
      onKeyDown={(e) => {
        const step = e.key === "ArrowLeft" ? -STEP : e.key === "ArrowRight" ? STEP : 0;
        if (!step) return;
        e.preventDefault();
        onWidth(width + step);
      }}
    />
  );
}
