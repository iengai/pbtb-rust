import { type ComponentType, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { AccountOrder, Funding, PaperAccount, PaperFill, PaperPosition, Ticker } from "../api/types";
import type CandleChart from "../chart/CandleChart";
import type { Level, Mark } from "../chart/CandleChart";
import { fillMarks, ordersOf } from "../chart/coinMarks";
import { Cross } from "../components/icons";
import { ErrorBanner, Loading } from "../components/ui";
import { NoSuchMarket } from "../data/candleSource";
import { INTERVALS, type Interval, type Source } from "../data/klines";
import { bybitSymbol, fundingDue, priceAccount } from "../data/positions";
import { useCandles } from "../data/useCandles";
import { useTicker } from "../data/useTicker";
import { useWholeMarket } from "../data/useWholeMarket";
import type { WholeMarket } from "../data/wholeMarket";
import { useLang, useT } from "../i18n/locale";
import { fillKind } from "./fillKind";
import { STALE_MS, coinOf, fmtBig, fmtFunding, fmtNum, fmtPnl, fmtUsd, pnlTone, whenMinute } from "./paperFormat";

// Kept from one coin to the next.
let lastInterval: Interval = "15";

/** The chart's code, loaded with the first coin pressed; `failed` where it cannot be had, as when a newer build has replaced this one's files. */
function useChartCode() {
  const [chart, setChart] = useState<{ view: ComponentType<Parameters<typeof CandleChart>[0]> } | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    import("../chart/CandleChart").then(
      (m) => alive && setChart({ view: m.default }),
      () => alive && setFailed(true),
    );
    return () => {
      alive = false;
    };
  }, []);
  return { Chart: chart?.view ?? null, failed };
}

function Choice<V extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: { v: V; name: string }[];
  value: V;
  onChange: (v: V) => void;
}) {
  return (
    <div className="choice" role="group" aria-label={label}>
      {options.map((o) => (
        <button key={o.v} type="button" aria-pressed={o.v === value} onClick={() => onChange(o.v)}>
          {o.name}
        </button>
      ))}
    </div>
  );
}

function useOrderName() {
  const kinds = useT().bots.paperFills.kinds;
  const t = useT().bots.coinChart;
  return (o: AccountOrder) => {
    const kind = fillKind({ reason: o.reason, pnl: null });
    return kind ? kinds[kind] : t.order;
  };
}

function Held({ position: p, last }: { position: PaperPosition; last: number | null }) {
  const t = useT().bots.paperAccount;
  const short = p.position_side === "short";
  const marks = last == null ? {} : { [bybitSymbol(p.symbol)]: last };
  const priced = priceAccount({ saved_ms: 0, balance: 0, positions: [p], source: "" }, marks).positions[0]!;
  return (
    <div className="held">
      <span className={`tag solid ${short ? "sell" : "buy"}`}>{short ? t.short : t.long}</span>
      <span>
        {t.qty} <b>{fmtNum(p.qty)}</b>
      </span>
      <span>
        {t.entry} <b>{fmtNum(p.entry_price)}</b>
      </span>
      <span>
        {t.value} <b>{priced.value == null ? "—" : fmtUsd(priced.value)}</b>
      </span>
      <span>
        {t.pnl}{" "}
        <b className={`fill${pnlTone(priced.pnl)}`}>
          {priced.pnl == null ? "—" : `${fmtPnl(priced.pnl)} (${fmtPnl(priced.pnlPct ?? 0)}%)`}
        </b>
      </span>
    </div>
  );
}

/** The contract's day, prices and open interest, and beside them what the coin turned over on Bybit and everywhere. */
function Market({ ticker: m, whole, coin }: { ticker: Ticker; whole: WholeMarket | null; coin: string }) {
  const t = useT().bots.coinChart;
  const { lang } = useLang();
  const price = (v: number | null) => (v == null ? "—" : fmtNum(v));
  const big = (v: number | null | undefined) => (v == null ? "—" : fmtBig(v, lang));
  const change = m.change_24h == null ? null : m.change_24h * 100;
  const figures: [name: string, figure: string, unit?: string][] = [
    [t.range24h, `${price(m.high_24h)} / ${price(m.low_24h)}`],
    [t.volume24h, big(m.volume_24h), coin],
    [t.markIndex, `${price(m.mark)} / ${price(m.index)}`],
    [t.bidAsk, `${price(m.bid)} / ${price(m.ask)}`],
    [t.openInterest, big(m.open_interest_value), `USDT · ${big(m.open_interest)} ${coin}`],
  ];
  return (
    <div className="market">
      <dl>
        <div>
          <dt>{t.change24h}</dt>
          <dd className={`fill${pnlTone(change)}`}>{change == null ? "—" : `${fmtPnl(change)}%`}</dd>
        </div>
        {figures.map(([name, figure, unit]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>
              {figure} {unit && <small>{unit}</small>}
            </dd>
          </div>
        ))}
      </dl>
      <table>
        {(whole?.futures ?? whole?.spot) != null && (
          <caption>
            {whole?.futures != null && t.futuresFrom(whole.venues.map((v) => v.name))} {whole?.spot != null && t.spotFrom}
          </caption>
        )}
        <thead>
          <tr>
            <th scope="col">{t.turnover24h}</th>
            <th scope="col">{t.futures}</th>
            <th scope="col">{t.spot}</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <th scope="row">Bybit</th>
            <td>{big(m.turnover_24h)}</td>
            <td>{big(m.spot_turnover_24h)}</td>
          </tr>
          <tr>
            <th scope="row">{t.everywhere}</th>
            <td>{big(whole?.futures)}</td>
            <td>{big(whole?.spot)}</td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

function FundingLine({ funding: f, mark, positions }: { funding: Funding; mark: number; positions: PaperPosition[] }) {
  const t = useT().bots.coinChart;
  const due = fundingDue(positions, f.rate, mark);
  return (
    <div className="held">
      <span>
        {t.funding} <b>{fmtFunding(f.rate * 100)}%</b>
        {f.interval_hours != null && ` ${t.every(f.interval_hours)}`}
      </span>
      <span>
        {t.nextFunding} <b>{whenMinute(f.next_ms)}</b>
      </span>
      {positions.length > 0 && (
        <span>
          {t.fundingDue} <b className={`fill${pnlTone(due)}`}>{fmtFunding(due)}</b>
        </span>
      )}
    </div>
  );
}

function Orders({ orders, last }: { orders: AccountOrder[]; last: number | null }) {
  const t = useT().bots.coinChart;
  const f = useT().bots.paperFills;
  const name = useOrderName();
  return (
    <div className="rows orders">
      <div className="th">
        <div>{t.orders}</div>
        <div className="num">{t.price}</div>
        <div className="num">{t.away}</div>
        <div className="num">{f.qty}</div>
      </div>
      {orders.map((o, i) => (
        <div className="tr" key={i}>
          <div className="what">
            <span className={`tag solid ${o.side === "buy" ? "buy" : "sell"}`}>
              {o.side === "buy" ? f.action.buy : f.action.sell}
            </span>
            <span className="tag">{name(o)}</span>
          </div>
          <div className="num">{fmtNum(o.price)}</div>
          <div className="num">{last ? `${fmtPnl((o.price / last - 1) * 100)}%` : "—"}</div>
          <div className="num">{o.qty > 0 ? fmtNum(o.qty) : t.wholePosition}</div>
        </div>
      ))}
    </div>
  );
}

const NO_FILLS: PaperFill[] = [];

/**
 * One coin's candles with what the bot did and holds on it: its trades as arrows, its average entry and its waiting
 * orders as lines, and the same in figures. The account is as old as its last read, the candles are live.
 */
export function CoinChart({
  symbol: raw,
  account,
  real,
  fills,
  onClose,
}: {
  /** As the bot's records spell it. */
  symbol: string;
  account: PaperAccount | null;
  real: boolean;
  fills: PaperFill[] | undefined;
  onClose: () => void;
}) {
  const t = useT().bots.coinChart;
  const kinds = useT().bots.paperFills.kinds;
  const entry = useT().bots.paperAccount.entry;
  const orderName = useOrderName();
  const symbol = bybitSymbol(raw);
  const [interval, setLength] = useState<Interval>(lastInterval);
  const { candles, error, source, fellBack, setSource, older } = useCandles(symbol, interval);
  const absent = error instanceof NoSuchMarket;
  const ticker = useTicker(absent ? null : symbol, source);
  const whole = useWholeMarket(symbol, ticker);
  const { Chart, failed } = useChartCode();
  const box = useRef<HTMLElement>(null);
  // The coin pressed may be a long way down the page from here, and the figures above the candles are still to come.
  useLayoutEffect(() => {
    box.current?.scrollIntoView({ block: "start" });
  }, [symbol]);

  const last = candles?.at(-1)?.close ?? null;
  const positions = useMemo(() => (account?.positions ?? []).filter((p) => bybitSymbol(p.symbol) === symbol), [account, symbol]);
  const orders = useMemo(() => account?.orders && ordersOf(account.orders, symbol), [account, symbol]);
  const from = candles?.[0]?.start_ms;
  const marks = useMemo<Mark[]>(
    () =>
      from == null
        ? []
        : fillMarks(fills ?? NO_FILLS, symbol, interval, from).map((m) => ({
            start_ms: m.start_ms,
            buy: m.buy,
            text: `${m.kind ? kinds[m.kind] : ""}${m.count > 1 ? ` ×${m.count}` : ""}`.trim(),
          })),
    [fills, symbol, interval, from, kinds],
  );
  // Compared by what they say, so a new read of the same account does not draw the lines again.
  const said = JSON.stringify([
    ...positions.map((p): Level => ({ price: p.entry_price, title: entry, tone: "text", dashed: false })),
    ...(orders ?? []).map(
      (o): Level => ({ price: o.price, title: orderName(o), tone: o.side === "buy" ? "buy" : "sell", dashed: true }),
    ),
  ]);
  const levels = useMemo(() => JSON.parse(said) as Level[], [said]);
  const stale = real && account != null && Date.now() - account.saved_ms > STALE_MS;

  return (
    <section className="coin-chart" ref={box} aria-label={t.title(coinOf(raw))}>
      <div className="chart-head">
        <h3>
          {coinOf(raw)}
          <b>{last == null ? "" : fmtNum(last)}</b>
        </h3>
        <Choice
          label={t.interval}
          options={INTERVALS.map((v) => ({ v, name: t.intervals[v] }))}
          value={interval}
          onChange={(v) => {
            lastInterval = v;
            setLength(v);
          }}
        />
        <Choice<Source>
          label={t.source}
          options={[
            { v: "local", name: t.local },
            { v: "server", name: t.server },
          ]}
          value={source}
          onChange={setSource}
        />
        <button type="button" className="close" aria-label={t.close} title={t.close} onClick={onClose}>
          <Cross size={16} />
        </button>
      </div>
      {fellBack && <div className="hint">{t.fellBack}</div>}
      {ticker && <Market ticker={ticker} whole={whole} coin={coinOf(raw)} />}
      {positions.map((p) => (
        <Held key={p.position_side} position={p} last={last} />
      ))}
      {ticker?.funding && <FundingLine funding={ticker.funding} mark={ticker.mark} positions={positions} />}
      {error != null && !absent && <ErrorBanner error={error} />}
      <div className="frame">
        {absent ? (
          <div className="msg">{t.absent}</div>
        ) : failed ? (
          <div className="msg">{t.reload}</div>
        ) : Chart && candles ? (
          candles.length > 0 && (
            <Chart
              candles={candles}
              interval={interval}
              marks={marks}
              levels={levels}
              label={t.title(coinOf(raw))}
              onOldest={older}
            />
          )
        ) : (
          error == null && <Loading what={t.loading} />
        )}
      </div>
      {orders && orders.length > 0 && <Orders orders={orders} last={last} />}
      {account && (
        <div className="hint">
          {!orders ? t.ordersUnread : orders.length === 0 && t.noOrders}{" "}
          {real && <span className={stale ? "stale" : undefined}>{t.readHint(whenMinute(account.saved_ms))}</span>}
        </div>
      )}
    </section>
  );
}
