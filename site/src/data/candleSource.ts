import { api, ApiError } from "../api/client";
import type { FundingRate } from "../api/types";
import type { Candle, Interval, Source } from "./klines";

/** Bybit answered, and lists no such contract: asking another way would not help. */
export class NoSuchMarket extends Error {}

const BYBIT = "https://api.bybit.com/v5/market";
/** Bybit's "params error", which an unlisted symbol gets. */
const PARAMS_ERROR = 10001;
/** A blocked connection may hang instead of failing. */
const TIMEOUT_MS = 6_000;

const candle = (row: (string | number)[]): Candle => {
  const [start_ms, open, high, low, close, volume] = row.map(Number) as [number, number, number, number, number, number];
  return { start_ms, open, high, low, close, volume };
};

async function askBybit<Row>(path: string, params: { symbol: string } & Record<string, string>): Promise<Row[]> {
  const query = new URLSearchParams({ category: "linear", ...params });
  const stop = new AbortController();
  const timer = setTimeout(() => stop.abort(), TIMEOUT_MS);
  try {
    const r = await fetch(`${BYBIT}/${path}?${query}`, { signal: stop.signal });
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const answer = (await r.json()) as { retCode: number; retMsg: string; result?: { list?: Row[] } };
    if (answer.retCode === PARAMS_ERROR) throw new NoSuchMarket(params.symbol);
    if (answer.retCode !== 0) throw new Error(answer.retMsg);
    return answer.result?.list ?? [];
  } finally {
    clearTimeout(timer);
  }
}

async function fromBybit(symbol: string, interval: Interval, limit: number, end?: number): Promise<Candle[]> {
  const until = end == null ? undefined : { end: String(end) };
  const rows = await askBybit<string[]>("kline", { symbol, interval, limit: String(limit), ...until });
  // Newest first, as Bybit lists them.
  return rows.map(candle).reverse();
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

type Ticker = { fundingRate: string; nextFundingTime: string; fundingIntervalHour?: string; markPrice: string };

/** The contract's funding now. Where Bybit settles none on it, its own answer reads as null and the server's as a 404. */
export async function readFunding(source: Source, symbol: string): Promise<FundingRate | null> {
  if (source === "server") return api.funding(symbol);
  const [t] = await askBybit<Ticker>("tickers", { symbol });
  if (!t?.fundingRate) return null;
  return {
    rate: Number(t.fundingRate),
    next_ms: Number(t.nextFundingTime),
    interval_hours: Number(t.fundingIntervalHour) || null,
    mark: Number(t.markPrice),
  };
}
