import { useEffect, useState } from "react";
import type { FundingRate } from "../api/types";
import { readFunding } from "./candleSource";
import type { Source } from "./klines";

const POLL_MS = 30_000;
/** How long after its settlement a rate may still be the last one read. */
const PAST_MS = 60_000;

/**
 * A contract's funding, kept up to now while the page is in view. Null until it is read; a failed read keeps the
 * last one until its settlement has passed.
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
  const funding = held?.symbol === symbol ? held.funding : null;
  return funding && Date.now() < funding.next_ms + PAST_MS ? funding : null;
}
