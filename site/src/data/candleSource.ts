import { api, ApiError } from "../api/client";
import type { Candle, Interval, Source } from "./klines";

/** Bybit answered, and lists no such contract: asking another way would not help. */
export class NoSuchMarket extends Error {}

const BYBIT = "https://api.bybit.com/v5/market/kline";
/** Bybit's "params error", which an unlisted symbol gets. */
const PARAMS_ERROR = 10001;
/** A blocked connection may hang instead of failing. */
const TIMEOUT_MS = 6_000;

const candle = (row: (string | number)[]): Candle => {
  const [start_ms, open, high, low, close, volume] = row.map(Number) as [number, number, number, number, number, number];
  return { start_ms, open, high, low, close, volume };
};

async function fromBybit(symbol: string, interval: Interval, limit: number, end?: number): Promise<Candle[]> {
  const query = new URLSearchParams({ category: "linear", symbol, interval, limit: String(limit) });
  if (end != null) query.set("end", String(end));
  const stop = new AbortController();
  const timer = setTimeout(() => stop.abort(), TIMEOUT_MS);
  try {
    const r = await fetch(`${BYBIT}?${query}`, { signal: stop.signal });
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const answer = (await r.json()) as { retCode: number; retMsg: string; result?: { list?: string[][] } };
    if (answer.retCode === PARAMS_ERROR) throw new NoSuchMarket(symbol);
    if (answer.retCode !== 0) throw new Error(answer.retMsg);
    // Newest first, as Bybit lists them.
    return (answer.result?.list ?? []).map(candle).reverse();
  } finally {
    clearTimeout(timer);
  }
}

async function fromServer(symbol: string, interval: Interval, limit: number, end?: number): Promise<Candle[]> {
  try {
    return (await api.klines(symbol, interval, limit, end)).klines.map(candle);
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) throw new NoSuchMarket(symbol);
    throw e;
  }
}

/** The newest `limit` candles that opened by `end`, or by now, oldest first. */
export const readCandles = (source: Source, symbol: string, interval: Interval, limit: number, end?: number) =>
  (source === "local" ? fromBybit : fromServer)(symbol, interval, limit, end);
