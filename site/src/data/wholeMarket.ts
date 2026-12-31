import { contractCoin } from "./ticker";

/** A coin's 24-hour turnover across exchanges, Bybit among them; a figure is null where it could not be had. */
export type WholeMarket = {
  /** In USD, over every exchange CoinGecko follows. */
  spot: number | null;
  /** In USDT, the coin's perpetuals on the exchanges in `venues` added up. */
  futures: number | null;
  venues: Venued[];
};
type Venued = { name: string; turnover: number };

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

/** The body of an answer, or null on a 400 or 404, as for a symbol the site does not list; throws where it was not read. */
async function ask(url: string): Promise<unknown> {
  const r = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS) });
  if (r.status === 400 || r.status === 404) return null;
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
  return r.json();
}

const near = (price: number, ours: number) => Math.abs(price / ours - 1) <= SAME_COIN;

/**
 * What a venue turned over of the coin, in USDT, whether it counts the coin by one, by the thousand or as Bybit does;
 * null where it does not list it.
 */
async function turnoverAt(venue: Venue, coin: string, per: number, price: number): Promise<number | null> {
  for (const count of new Set([1, 1000, per])) {
    const body = await ask(venue.url(encodeURIComponent(count === 1 ? coin : `${count}${coin}`)));
    const q = body == null ? null : venue.quote(body as never);
    if (q && near(q.price / count, price)) return q.turnover;
  }
  return null;
}

type Listed = { current_price: number | null; total_volume: number | null };

/** The spot turnover of the coin of this price among all that share its name. */
export function spotOf(listed: Listed[], price: number): number | null {
  const same = listed.filter((c) => c.current_price != null && near(c.current_price, price)).map((c) => c.total_volume ?? 0);
  return same.length > 0 ? Math.max(...same) : null;
}

/**
 * What the coin of a Bybit contract turned over everywhere, its contract trading at `mark` and turning over `bybit`.
 * A site that was not read keeps its figure of `before`.
 */
export async function readWholeMarket(symbol: string, mark: number, bybit: number | null, before: WholeMarket | null): Promise<WholeMarket> {
  const { coin, per } = contractCoin(symbol);
  const price = mark / per;
  const named = new URLSearchParams({ vs_currency: "usd", symbols: coin.toLowerCase(), include_tokens: "all" });
  let unread = false;
  const [spot, ...turnovers] = await Promise.all([
    ask(`https://api.coingecko.com/api/v3/coins/markets?${named}`)
      .then((listed) => spotOf((listed ?? []) as Listed[], price))
      .catch(() => before?.spot ?? null),
    ...VENUES.map((v) =>
      turnoverAt(v, coin, per, price).catch(() => {
        const last = before?.venues.find((b) => b.name === v.name)?.turnover ?? null;
        unread ||= last == null;
        return last;
      }),
    ),
  ]);
  const venues = [{ name: "Bybit", turnover: bybit }, ...VENUES.map((v, i) => ({ name: v.name, turnover: turnovers[i] ?? null }))].filter(
    (v): v is Venued => v.turnover != null,
  );
  // Bybit alone is the whole only where the others say they do not list the coin.
  const known = venues.length > 1 || (venues.length === 1 && !unread);
  return { spot, futures: known ? venues.reduce((sum, v) => sum + v.turnover, 0) : null, venues: known ? venues : [] };
}
