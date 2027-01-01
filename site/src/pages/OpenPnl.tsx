import { type ReactNode, createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import type { BotAccount } from "../api/types";
import { withPaidIn } from "../chart/paidInCurve";
import { useRangeLabel } from "../chart/ReturnSea";
import { type BotReturnSeries, type ChartWindow, selectWindow } from "../chart/returnCurve";
import { signed } from "../chart/water";
import { type MarkPrices, useMarkPrices } from "../data/markPrices";
import { bybitSymbol, onPaidIn, priceAccount } from "../data/positions";
import { useT } from "../i18n/locale";
import { STALE_MS, fmtPnl, fmtUsd, whenDay, whenMinute } from "./paperFormat";

const Prices = createContext<MarkPrices>({ marks: {}, live: false });

/** The prices as of some seconds ago, for pictures that need not be drawn again with every tick. */
const CalmPrices = createContext<Record<string, number>>({});
const CALM_MS = 15_000;

/**
 * One price stream for all the accounts listed under it. Prices tick here alone: what is handed in is not
 * drawn again with each one, only the figures that read them.
 */
export function PriceFeed({ accounts, children }: { accounts: BotAccount[]; children: ReactNode }) {
  const symbols = accounts.flatMap((a) => a.account?.positions.map((p) => bybitSymbol(p.symbol)) ?? []);
  const prices = useMarkPrices(symbols);
  const { marks } = prices;
  const [calm, setCalm] = useState(marks);
  const calmAt = useRef(0);
  const has = Object.keys(marks).length;
  const had = Object.keys(calm).length;
  useEffect(() => {
    if (marks === calm || (has === had && Date.now() - calmAt.current < CALM_MS)) return;
    calmAt.current = Date.now();
    setCalm(marks);
  }, [marks, calm, has, had]);
  return (
    <Prices.Provider value={prices}>
      <CalmPrices.Provider value={calm}>{children}</CalmPrices.Provider>
    </Prices.Provider>
  );
}

/** A bot's series as its page draws it: a real account's on the money put in, up to the live price, so it ends at the figure in large. */
export function useDrawnSeries<S extends BotReturnSeries | null | undefined>(series: S, row: BotAccount | undefined): S | BotReturnSeries | null {
  const { marks } = useContext(Prices);
  return useMemo(() => (series ? withPaidIn(series, row, marks) : series), [series, row, marks]);
}

export const useCalmPrices = () => useContext(CalmPrices);

const down = (v: number | null) => (v != null && v < 0 ? " down" : "");

/**
 * A bot's return over the chosen range where one figure stands for it: `curve`, its curve's, or of a real account the one
 * its page shows, at the live price, over a range that ends at `end` or, without it, at the series' last day. An account with no curve yet has the gain on the money its present config was given.
 */
export type ReturnOf = { curve: number | null; row: BotAccount | undefined; series: BotReturnSeries | null; range: number; end?: number };

function returnAt({ curve, row, series, range, end }: ReturnOf, marks: Record<string, number>): number | null {
  const now = onPaidIn(row, marks);
  const drawn = now && withPaidIn(series, row, marks);
  if (drawn?.paid_since == null) return now?.pct ?? curve;
  const win = selectWindow(drawn, range, end);
  return win.kind === "ok" ? win.stats.ret : null;
}

export function ReturnFigure({ of, className = "" }: { of: ReturnOf; className?: string }) {
  const { marks } = useContext(Prices);
  const { curve, row, series, range, end } = of;
  const v = useMemo(() => returnAt({ curve, row, series, range, end }, marks), [curve, row, series, range, end, marks]);
  return <span className={`${className}${v == null ? " none" : down(v)}`}>{signed(v)}</span>;
}

/** The figures of several bots at once, for a sentence that compares them. */
export function useReturns(bots: ReturnOf[]): (number | null)[] {
  const { marks } = useContext(Prices);
  return bots.map((b) => returnAt(b, marks));
}

/** The opening figure of a real bot's page over the drawn window, with the money it comes from. */
export function PaidInLead({ win, row, fallback }: { win: ChartWindow | null; row: BotAccount | undefined; fallback: ReactNode }) {
  const t = useT().bots.paidIn;
  const rangeLabel = useRangeLabel();
  const { marks } = useContext(Prices);
  const p = onPaidIn(row, marks);
  if (!p) return fallback;
  if (win?.kind === "ok" && win.made) {
    const { usdt, equity, paid } = win.made;
    return (
      <>
        <div className={`big${down(win.stats.ret)}`}>{signed(win.stats.ret)}</div>
        <div className="under">
          {(p.open ? t.made : t.madeRealized)(rangeLabel(win.stats.label), fmtPnl(usdt))}
          <br />
          {t.madeOn(whenDay(win.view[0]!.ts * 1000), fmtUsd(equity), paid >= 0.005 ? fmtUsd(paid) : null)}
        </div>
      </>
    );
  }
  return (
    <>
      <div className={`big${down(p.pct)}`}>{signed(p.pct)}</div>
      <div className="under">
        {(p.open ? t.lead : t.leadRealized)(
          t.paid(whenDay(p.since_ms), fmtUsd(p.paid - p.out)),
          fmtPnl(p.gain),
        )}
        <br />
        {p.out > 0 ? t.overAll(fmtUsd(p.paid), fmtUsd(p.out)) : t.overNet}
        <br />
        {t.curve(whenDay(p.since_ms))}
      </div>
    </>
  );
}

/** What a bot's open positions are worth now, over what it has realized. `row` is undefined until the accounts have come. */
export function OpenPnl({ row, paper }: { row: BotAccount | undefined; paper: boolean }) {
  const t = useT().bots.list.openPnl;
  const { marks } = useContext(Prices);
  const account = row?.account;
  const priced = account && priceAccount(account, marks);
  const pnl = priced?.pnl ?? null;
  const flat = priced?.positions.length === 0;
  const realized = row?.realized;
  return (
    <div className="open-pnl">
      {!priced ? (
        <span className="muted">—</span>
      ) : flat ? (
        <span className="muted">{t.flat}</span>
      ) : (
        <span className={`now${down(pnl)}`}>
          <small className="label">{t.label}</small> {pnl == null ? "…" : fmtPnl(pnl)}
          {pnl != null && priced.balance > 0 && <small> {signed((pnl / priced.balance) * 100)}</small>}
        </span>
      )}
      {realized && (
        <small>
          {t.realized} <span className={down(realized.net)}>{fmtPnl(realized.net)}</span>
          {realized.since_ms != null && ` ${t.from(whenDay(realized.since_ms))}`}
        </small>
      )}
      {!paper && account && Date.now() - account.saved_ms > STALE_MS && (
        <small className="stale">{t.stale(whenMinute(account.saved_ms))}</small>
      )}
    </div>
  );
}

/** A bot's open PnL in money alone, for the column beside a bot's page. */
export function RailPnl({ row }: { row: BotAccount | undefined }) {
  const t = useT().bots.list.openPnl;
  const { marks } = useContext(Prices);
  const priced = row?.account && priceAccount(row.account, marks);
  if (!priced) return null;
  if (priced.positions.length === 0) return <small>{t.flat}</small>;
  return <small className={priced.pnl != null && priced.pnl < 0 ? "down" : undefined}>{priced.pnl == null ? "…" : fmtPnl(priced.pnl)}</small>;
}

/** How old each kind of figure in the list is. */
export function Freshness({ accounts, failed, returnsAt }: { accounts: BotAccount[]; failed: boolean; returnsAt: number | null }) {
  const t = useT().bots.list.openPnl;
  const { live } = useContext(Prices);
  const open = accounts.some((a) => a.account?.positions.length);
  const readAt = Math.max(0, ...accounts.map((a) => (a.account?.source === "bybit" ? a.account.saved_ms : 0)));
  return (
    <div className="freshness">
      {failed ? <span>{t.failed}</span> : open && <span className={`feed${live ? " live" : ""}`}>{live ? t.prices : t.connecting}</span>}
      {readAt > 0 && <span>{t.read(whenMinute(readAt))}</span>}
      {returnsAt != null && <span>{t.returns(whenMinute(returnsAt * 1000))}</span>}
    </div>
  );
}
