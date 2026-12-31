/** How long a candle lasts, as Bybit and our API spell it. */
export const INTERVALS = ["1", "5", "15", "60", "240", "D"] as const;
export type Interval = (typeof INTERVALS)[number];

const MINUTE = 60_000;
export const INTERVAL_MS: Record<Interval, number> = {
  "1": MINUTE,
  "5": 5 * MINUTE,
  "15": 15 * MINUTE,
  "60": 60 * MINUTE,
  "240": 240 * MINUTE,
  D: 1440 * MINUTE,
};

export type Candle = {
  /** Opening time, Unix milliseconds. */
  start_ms: number;
  open: number;
  high: number;
  low: number;
  close: number;
  /** In the coin. */
  volume: number;
  /** In USDT; null from an API older than this page. */
  turnover: number | null;
};

/** Who asks Bybit for the candles: this browser, or our API where Bybit refuses the reader's own network. */
export type Source = "local" | "server";

/** The most candles one read returns. */
export const PAGE = 1000;

/** `have` with the candles of `got` in place of its own of the same time; both oldest first. */
export function mergeCandles(have: Candle[], got: Candle[]): Candle[] {
  if (got.length === 0) return have;
  const from = got[0]!.start_ms;
  const to = got[got.length - 1]!.start_ms;
  return [...have.filter((c) => c.start_ms < from), ...got, ...have.filter((c) => c.start_ms > to)];
}

/** How many candles bring a list up to `now`, its last one, which was still moving, included. */
export const missing = (last_ms: number, interval: Interval, now: number) =>
  Math.max(0, Math.floor((now - last_ms) / INTERVAL_MS[interval])) + 1;

/** The decimals the prices are quoted in. */
export function decimalsOf(candles: Candle[]): number {
  let most = 0;
  for (const c of candles.slice(-100)) {
    for (const v of [c.open, c.high, c.low, c.close]) {
      const [digits, exponent] = String(v).split("e");
      most = Math.max(most, (digits!.split(".")[1]?.length ?? 0) - Number(exponent ?? 0));
    }
  }
  return Math.min(most, 12);
}
