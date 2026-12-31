import type { Ticker } from "../api/types";

/** A row of Bybit's tickers. */
export type TickerRow = Record<
  | "lastPrice"
  | "markPrice"
  | "indexPrice"
  | "price24hPcnt"
  | "highPrice24h"
  | "lowPrice24h"
  | "volume24h"
  | "turnover24h"
  | "openInterest"
  | "openInterestValue"
  | "bid1Price"
  | "ask1Price"
  | "fundingRate"
  | "nextFundingTime",
  string
> & { fundingIntervalHour?: string };

/** Bybit writes a figure it does not have as an empty string. */
const figure = (text: string | undefined) => (text ? Number(text) : null);

/**
 * The coin of a USDT contract, and how many of it the contract counts as one: a contract on a cheap coin goes by the
 * thousand or more, as `1000PEPEUSDT` and `SHIB1000USDT`.
 */
export function contractCoin(symbol: string): { coin: string; per: number } {
  const name = symbol.replace(/USDT$/, "");
  const [, front, after] = /^(10{3,})(\D.*)$/.exec(name) ?? [];
  if (front && after) return { coin: after, per: Number(front) };
  const [, before] = /^(.*\D)1000$/.exec(name) ?? [];
  return before ? { coin: before, per: 1000 } : { coin: name, per: 1 };
}

/** Bybit's spot symbol of a contract's coin. */
export const spotSymbol = (contract: string) => contractCoin(contract).coin + (contract.endsWith("USDT") ? "USDT" : "");

export const tickerOf = (t: TickerRow, spot?: Pick<TickerRow, "turnover24h">): Ticker => ({
  last: Number(t.lastPrice),
  mark: Number(t.markPrice),
  index: figure(t.indexPrice),
  change_24h: figure(t.price24hPcnt),
  high_24h: figure(t.highPrice24h),
  low_24h: figure(t.lowPrice24h),
  volume_24h: figure(t.volume24h),
  turnover_24h: figure(t.turnover24h),
  spot_turnover_24h: figure(spot?.turnover24h),
  open_interest: figure(t.openInterest),
  open_interest_value: figure(t.openInterestValue),
  bid: figure(t.bid1Price),
  ask: figure(t.ask1Price),
  funding: t.fundingRate
    ? { rate: Number(t.fundingRate), next_ms: Number(t.nextFundingTime), interval_hours: figure(t.fundingIntervalHour) }
    : null,
});
