import type { ReactNode } from "react";
import { useSearchParams } from "react-router-dom";
import type { Loaded } from "../api/hooks";
import type { PaperAccount } from "../api/types";
import { ErrorBanner, Loading } from "../components/ui";
import { Facts } from "../components/Sea";
import { useMarkPrices } from "../data/markPrices";
import { type PricedAccount, type PricedPosition, bybitSymbol, priceAccount } from "../data/positions";
import { useT } from "../i18n/locale";
import { coinOf, fmtNum, fmtPnl, fmtUsd, pnlTone } from "./paperFormat";

const orDash = (v: number | null, fmt: (v: number) => string) => (v == null ? "—" : fmt(v));

function PositionRow({ position: p }: { position: PricedPosition }) {
  const t = useT().bots.paperAccount;
  const short = p.position_side === "short";
  return (
    <div className="tr">
      <div className="what">
        <b>{coinOf(p.symbol)}</b>
        <span className={`tag solid ${short ? "sell" : "buy"}`}>{short ? t.short : t.long}</span>
      </div>
      <div className="num cell" data-label={t.qty}>
        {fmtNum(p.qty)}
      </div>
      <div className="num cell" data-label={t.entry}>
        {fmtNum(p.entry_price)}
      </div>
      <div className="num cell" data-label={t.mark}>
        {orDash(p.mark, fmtNum)}
      </div>
      <div className="num cell" data-label={t.value}>
        {orDash(p.value, fmtUsd)}
      </div>
      <div className={`num pnl fill${pnlTone(p.pnl)}`}>
        {orDash(p.pnl, fmtPnl)}
        {p.pnlPct != null && <small>{fmtPnl(p.pnlPct)}%</small>}
      </div>
    </div>
  );
}

const TABS = ["positions", "trades", "returns", "config"] as const;
type Tab = (typeof TABS)[number];

/**
 * A paper bot's page below its curve, laid out like an exchange's: the account's worth on top, always in
 * view, and one zone at a time under it. The tab is in the address, so a reload or the way back keeps it.
 * Prices tick here alone, so the zones handed in are not drawn again with each one.
 */
export function PaperDesk({
  account,
  buttons,
  zones,
}: {
  account: Loaded<PaperAccount | null>;
  buttons: ReactNode;
  zones: Record<Exclude<Tab, "positions">, ReactNode>;
}) {
  const t = useT().bots.paperAccount;
  const [query, setQuery] = useSearchParams();
  const tab = TABS.find((x) => x === query.get("tab")) ?? "positions";
  const d = account.data;
  const { marks, live } = useMarkPrices(d ? d.positions.map((p) => bybitSymbol(p.symbol)) : []);
  const a = d && priceAccount(d, marks);

  return (
    <>
      <ErrorBanner error={account.error} onRetry={account.reload} />
      <div className="facts-row">
        <Facts
          items={[
            { k: t.equity, v: orDash(a && a.equity, fmtUsd) },
            {
              k: t.unrealized,
              v: <span className={`fill${pnlTone(a && a.pnl)}`}>{orDash(a && a.pnl, fmtPnl)}</span>,
              note: a && a.positions.length > 0 && (
                <span className={`feed${live ? " live" : ""}`}>{live ? t.live : t.connecting}</span>
              ),
            },
            {
              k: t.positionValue,
              v: orDash(a && a.value, fmtUsd),
              note: a?.value && a.equity && a.equity > 0 ? t.timesEquity((a.value / a.equity).toFixed(2)) : undefined,
            },
            { k: t.balance, v: orDash(a && a.balance, fmtUsd) },
          ]}
        />
        {buttons}
      </div>
      <div className="zone">
        <div className="tabs" role="tablist">
          {TABS.map((x) => (
            <button
              key={x}
              type="button"
              role="tab"
              id={`tab-${x}`}
              aria-selected={x === tab}
              aria-controls="zone"
              onClick={() => setQuery(x === "positions" ? {} : { tab: x }, { replace: true })}
            >
              {t.tabs[x]}
              {x === "positions" && a && a.positions.length > 0 && <span className="count">{a.positions.length}</span>}
            </button>
          ))}
        </div>
        <div className="zone-body" role="tabpanel" id="zone" aria-labelledby={`tab-${tab}`}>
          {tab === "positions" ? <Positions account={account} priced={a} /> : zones[tab]}
        </div>
      </div>
    </>
  );
}

function Positions({
  account,
  priced: a,
}: {
  account: Loaded<PaperAccount | null>;
  priced: PricedAccount | null;
}) {
  const t = useT().bots.paperAccount;
  return (
    <section>
      {!a && account.loading && <Loading what={t.loading} />}
      {!a && !account.loading && !account.error && <div className="msg">{t.noAccount}</div>}
      {a && a.positions.length === 0 && <div className="msg">{t.none}</div>}
      {a && a.positions.length > 0 && (
        <>
          <div className="rows positions">
            <div className="th">
              <div>{t.coin}</div>
              <div className="num">{t.qty}</div>
              <div className="num">{t.entry}</div>
              <div className="num">{t.mark}</div>
              <div className="num">{t.value}</div>
              <div className="num">{t.pnl}</div>
            </div>
            {a.positions.map((p) => (
              <PositionRow position={p} key={`${p.symbol}-${p.position_side}`} />
            ))}
          </div>
          <div className="hint" style={{ marginTop: 12 }}>
            {t.hint}
          </div>
        </>
      )}
    </section>
  );
}
