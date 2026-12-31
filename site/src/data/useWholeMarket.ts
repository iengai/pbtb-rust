import { useEffect, useRef, useState } from "react";
import type { Ticker } from "../api/types";
import { type WholeMarket, readWholeMarket } from "./wholeMarket";

/** CoinGecko answers a browser without a key only a few times a minute. */
const POLL_MS = 120_000;

/** A coin's turnover on all exchanges, read by the browser once its contract's own figures are there; null until then. */
export function useWholeMarket(symbol: string, ticker: Ticker | null): WholeMarket | null {
  const [held, setHeld] = useState<{ symbol: string; market: WholeMarket } | null>(null);
  const last = useRef(held);
  last.current = held;
  const now = useRef(ticker);
  now.current = ticker;
  const ready = ticker != null;
  useEffect(() => {
    if (!ready) return;
    let alive = true;
    const read = async () => {
      const own = now.current;
      if (document.hidden || !own) return;
      const market = await readWholeMarket(symbol, own.mark, own.turnover_24h, last.current?.symbol === symbol ? last.current.market : null);
      if (alive) setHeld({ symbol, market });
    };
    void read();
    const timer = setInterval(() => void read(), POLL_MS);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [symbol, ready]);
  return held?.symbol === symbol ? held.market : null;
}
