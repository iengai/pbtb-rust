import { useCallback, useEffect, useRef, useState } from "react";
import { NoSuchMarket, readCandles } from "./candleSource";
import { type Candle, type Interval, PAGE, type Source, mergeCandles, missing } from "./klines";

/** How long to wait between two reads of a coin's market data. */
export const POLL_MS: Record<Source, number> = { local: 2_000, server: 10_000 };
/** On a network that has reached Bybit one failed read is a hiccup; this many in a row are a refusal. */
const LOCAL_FAILURES = 3;

type Choice = { source: Source; /** Whether the local reads failed, rather than the reader choosing. */ fellBack: boolean };
// Kept for the visit, so that each chart opened on a refused network does not wait for the refusal again.
let choice: Choice = { source: "local", fellBack: false };
let reached = false;

export type Candles = {
  /** Null until the first read. */
  candles: Candle[] | null;
  /** The last read's fault, while there is one. */
  error: unknown;
  source: Source;
  fellBack: boolean;
  setSource: (s: Source) => void;
  /** Read what came before the oldest candle held. */
  older: () => void;
};

/**
 * A contract's candles, kept up to now while the page is in view. They are read by this browser from Bybit; where
 * that fails our API reads them instead, until the reader presses the local source again.
 */
export function useCandles(symbol: string, interval: Interval): Candles {
  const [{ source, fellBack }, setChoice] = useState(choice);
  const [candles, setCandles] = useState<Candle[] | null>(null);
  const [error, setError] = useState<unknown>(null);
  const held = useRef<Candle[] | null>(null);
  const reading = useRef(false);
  const whole = useRef(false);

  const choose = useCallback((next: Choice) => {
    choice = next;
    setChoice(next);
  }, []);
  const show = useCallback((next: Candle[] | null) => {
    held.current = next;
    setCandles(next);
  }, []);

  useEffect(() => {
    whole.current = false;
    setError(null);
    show(null);
  }, [symbol, interval, show]);

  useEffect(() => {
    let alive = true;
    let failures = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const step = async () => {
      const last = held.current?.at(-1);
      if (last && document.hidden) return true;
      const need = last ? missing(last.start_ms, interval, Date.now()) : PAGE;
      try {
        const got = await readCandles(source, symbol, interval, Math.min(need, PAGE));
        if (!alive) return false;
        failures = 0;
        if (source === "local") reached = true;
        setError(null);
        // Past one page the two would not meet.
        show(need > PAGE ? got : mergeCandles(held.current ?? [], got));
      } catch (e) {
        if (!alive) return false;
        if (e instanceof NoSuchMarket) {
          setError(e);
          return false;
        }
        failures++;
        if (source === "local" && (!reached || failures >= LOCAL_FAILURES)) {
          choose({ source: "server", fellBack: true });
          return false;
        }
        if (source === "server") setError(e);
      }
      return true;
    };
    const run = async () => {
      if ((await step()) && alive) timer = setTimeout(() => void run(), POLL_MS[source]);
    };
    void run();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [symbol, interval, source, choose, show]);

  const older = useCallback(() => {
    const first = held.current?.[0];
    if (!first || reading.current || whole.current) return;
    reading.current = true;
    readCandles(source, symbol, interval, PAGE, first.start_ms - 1)
      .then((got) => {
        // The candles it was to be joined to may have been put away meanwhile.
        if (held.current?.[0] !== first) return;
        whole.current = got.length < PAGE;
        if (got.length > 0) show(mergeCandles(held.current ?? [], got));
      })
      // Asked again by the next scroll; the regular read says what is wrong.
      .catch(() => {})
      .finally(() => {
        reading.current = false;
      });
  }, [source, symbol, interval, show]);

  const setSource = useCallback((s: Source) => choose({ source: s, fellBack: false }), [choose]);
  return { candles, error, source, fellBack, setSource, older };
}
