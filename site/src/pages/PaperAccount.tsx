import type { Loaded } from "../api/hooks";
import type { PaperAccount } from "../api/types";
import { AccountBadge, ErrorBanner, Loading } from "../components/ui";
import { Facts } from "../components/Sea";
import { useMarkPrices } from "../data/markPrices";
import { type PricedPosition, bybitSymbol, priceAccount } from "../data/positions";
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

/** A paper bot's open positions the way an exchange shows them, priced live. Nothing before its first run. */
export function PaperAccountCard({ account }: { account: Loaded<PaperAccount | null> }) {
  const t = useT().bots.paperAccount;
  const d = account.data;
  const { marks, live } = useMarkPrices(d ? d.positions.map((p) => bybitSymbol(p.symbol)) : []);
  if (!d && !account.loading && !account.error) return null;
  const a = d && priceAccount(d, marks);

  return (
    <section>
      <div className="sec-head">
        <div>
          <h2>{t.title}</h2>
          <AccountBadge paper />
        </div>
        {a && a.positions.length > 0 && (
          <span className={`feed${live ? " live" : ""}`}>{live ? t.live : t.connecting}</span>
        )}
      </div>
      <ErrorBanner error={account.error} onRetry={account.reload} />
      {!a && account.loading && <Loading what={t.loading} />}
      {a && (
        <>
          <Facts
            items={[
              { k: t.equity, v: orDash(a.equity, fmtUsd) },
              { k: t.balance, v: fmtUsd(a.balance) },
              {
                k: t.unrealized,
                v: <span className={`fill${pnlTone(a.pnl)}`}>{orDash(a.pnl, fmtPnl)}</span>,
              },
              {
                k: t.positionValue,
                v: orDash(a.value, fmtUsd),
                note: a.value && a.equity && a.equity > 0 ? t.timesEquity((a.value / a.equity).toFixed(2)) : undefined,
              },
            ]}
          />
          {a.positions.length === 0 ? (
            <div className="msg">{t.none}</div>
          ) : (
            <>
              <div className="rows positions" style={{ marginTop: 20 }}>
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
              <div className="hint" style={{ marginTop: 8 }}>
                {t.hint}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}
