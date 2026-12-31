import { useEffect, useState } from "react";
import type { Ticker } from "../api/types";
import { readTicker } from "./candleSource";
import type { Source } from "./klines";
import { POLL_MS } from "./useCandles";

/** Figures older than this are not shown as now's. */
const STALE_MS = 60_000;

/** A contract's market figures, kept up to now while the page is in view; null until read, and once reads have failed for a while. */
export function useTicker(symbol: string, source: Source): Ticker | null {
  const [held, setHeld] = useState<{ symbol: string; read_ms: number; ticker: Ticker } | null>(null);
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = async () => {
      if (!document.hidden) {
        try {
          const ticker = await readTicker(source, symbol);
          if (alive) setHeld({ symbol, read_ms: Date.now(), ticker });
        } catch {
          // The candles' own read says what is wrong.
          if (alive) setHeld((h) => (h && Date.now() - h.read_ms > STALE_MS ? null : h));
        }
      }
      if (alive) timer = setTimeout(() => void run(), POLL_MS[source]);
    };
    void run();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [symbol, source]);
  return held?.symbol === symbol ? held.ticker : null;
}
