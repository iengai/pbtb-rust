import { contractCoin } from "./ticker";

/** A coin's 24-hour turnover beyond Bybit, in USDT; a figure is null where it could not be had. */
export type WholeMarket = {
  /** Its spot turnover on every exchange CoinGecko follows. */
  spot: number | null;
  /** The USDT perpetuals of the exchanges in `venues` added up, Bybit's own included. */
  futures: number | null;
  venues: string[];
};

const TIMEOUT_MS = 8_000;
/** Another coin may trade under the same name: one priced further off than this is not ours. */
const SAME_COIN = 0.1;

type Quote = { price: number; turnover: number };
type Venue = { name: string; url: (coin: string) => string; quote: (body: never) => Quote | null };

type Row = Record<string, string>;
const quote = (price: string | undefined, turnover: string | number | undefined): Quote | null =>
  Number(price) > 0 && turnover != null && Number.isFinite(Number(turnover)) ? { price: Number(price), turnover: Number(turnover) } : null;

/** The large futures exchanges that answer a browser without a key. */
export const VENUES: Venue[] = [
  {
    name: "Binance",
    url: (coin) => `https://fapi.binance.com/fapi/v1/ticker/24hr?symbol=${coin}USDT`,
    quote: (b: Row) => quote(b.lastPrice, b.quoteVolume),
  },
  {
    name: "OKX",
    url: (coin) => `https://www.okx.com/api/v5/market/ticker?instId=${coin}-USDT-SWAP`,
    quote: (b: { data?: Row[] }) => {
      const t = b.data?.[0];
      // OKX gives the volume in the coin alone.
      return t ? quote(t.last, Number(t.volCcy24h) * Number(t.last)) : null;
    },
  },
  {
    name: "Bitget",
    url: (coin) => `https://api.bitget.com/api/v2/mix/market/ticker?symbol=${coin}USDT&productType=USDT-FUTURES`,
    quote: (b: { data?: Row[] | null }) => quote(b.data?.[0]?.lastPr, b.data?.[0]?.quoteVolume),
  },
  {
    name: "Gate",
    url: (coin) => `https://api.gateio.ws/api/v4/futures/usdt/tickers?contract=${coin}_USDT`,
    quote: (b: Row[]) => quote(b[0]?.last, b[0]?.volume_24h_quote),
  },
];

/** The body of an answer; null where there is none, as for a symbol the site does not list. */
async function ask(url: string): Promise<unknown> {
  try {
    const r = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS) });
    return r.ok ? await r.json() : null;
  } catch {
    return null;
  }
}

const near = (price: number, ours: number) => Math.abs(price / ours - 1) <= SAME_COIN;

/** A venue's turnover in the coin, under whichever count of it the venue lists; null where it lists none. */
async function turnoverAt(venue: Venue, coin: string, price: number): Promise<number | null> {
  for (const per of [1, 1000]) {
    const body = await ask(venue.url(encodeURIComponent(per === 1 ? coin : `${per}${coin}`)));
    const q = body == null ? null : venue.quote(body as never);
    if (q && near(q.price / per, price)) return q.turnover;
  }
  return null;
}

type Listed = { current_price: number | null; total_volume: number | null };

/** The spot turnover of the coin of this price among all that share its name. */
export function spotOf(listed: Listed[], price: number): number | null {
  const same = listed.filter((c) => c.current_price != null && near(c.current_price, price)).map((c) => c.total_volume ?? 0);
  return same.length > 0 ? Math.max(...same) : null;
}

/** What the coin of a Bybit contract turned over everywhere, its contract trading at `mark` and turning over `bybit`. */
export async function readWholeMarket(symbol: string, mark: number, bybit: number | null): Promise<WholeMarket> {
  const { coin, per } = contractCoin(symbol);
  const price = mark / per;
  const named = new URLSearchParams({ vs_currency: "usd", symbols: coin.toLowerCase(), include_tokens: "all" });
  const [listed, ...turnovers] = await Promise.all([
    ask(`https://api.coingecko.com/api/v3/coins/markets?${named}`),
    ...VENUES.map((v) => turnoverAt(v, coin, price)),
  ]);
  const found = [{ name: "Bybit", turnover: bybit }, ...VENUES.map((v, i) => ({ name: v.name, turnover: turnovers[i] ?? null }))].filter(
    (v) => v.turnover != null,
  );
  return {
    spot: Array.isArray(listed) ? spotOf(listed as Listed[], price) : null,
    futures: found.length > 0 ? found.reduce((sum, v) => sum + v.turnover!, 0) : null,
    venues: found.map((v) => v.name),
  };
}
