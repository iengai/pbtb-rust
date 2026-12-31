import { useEffect, useState } from "react";
import type { Ticker } from "../api/types";
import { readTicker } from "./candleSource";
import type { Source } from "./klines";
import { POLL_MS } from "./useCandles";

/** Figures read longer ago than this are not shown as now's. */
const STALE_MS = 60_000;

/**
 * A contract's market figures, kept up to now while the page is in view; null until read, once they are stale, and
 * for no symbol.
 */
export function useTicker(symbol: string | null, source: Source): Ticker | null {
  const [held, setHeld] = useState<{ symbol: string; read_ms: number; ticker: Ticker } | null>(null);
  useEffect(() => {
    if (symbol == null) return;
    let alive = true;
    let reading = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = async () => {
      if (reading) return;
      clearTimeout(timer);
      if (!document.hidden) {
        reading = true;
        try {
          const ticker = await readTicker(source, symbol);
          if (alive) setHeld({ symbol, read_ms: Date.now(), ticker });
        } catch {
          // The chart works without the figures; they are left out once stale.
          if (alive) setHeld((h) => h && { ...h }); // Rendered again, so that their age is looked at.
        }
        reading = false;
      }
      if (alive) timer = setTimeout(() => void run(), POLL_MS[source]);
    };
    const seen = () => void run();
    seen();
    document.addEventListener("visibilitychange", seen);
    return () => {
      alive = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", seen);
    };
  }, [symbol, source]);
  return held && held.symbol === symbol && Date.now() - held.read_ms <= STALE_MS ? held.ticker : null;
}
