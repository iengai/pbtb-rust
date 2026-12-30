import { useEffect, useState } from "react";
import type { FundingRate } from "../api/types";
import { readFunding } from "./candleSource";
import type { Source } from "./klines";

const POLL_MS = 30_000;

/**
 * A contract's funding, kept up to now while the page is in view. Null until it is read; a failed read keeps the
 * last one, and the candles beside it say what is wrong with the network.
 */
export function useFunding(symbol: string, source: Source): FundingRate | null {
  const [held, setHeld] = useState<{ symbol: string; funding: FundingRate | null } | null>(null);
  useEffect(() => {
    let alive = true;
    const read = () => {
      if (document.hidden) return;
      readFunding(source, symbol).then(
        (funding) => alive && setHeld({ symbol, funding }),
        () => {},
      );
    };
    read();
    const timer = setInterval(read, POLL_MS);
    document.addEventListener("visibilitychange", read);
    return () => {
      alive = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", read);
    };
  }, [symbol, source]);
  return held?.symbol === symbol ? held.funding : null;
}
