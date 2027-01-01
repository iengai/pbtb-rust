import type { ReactNode } from "react";
import { useSearchParams } from "react-router-dom";
import type { Loaded } from "../api/hooks";
import type { BotAccount, PaperAccount, PaperFill } from "../api/types";
import { ErrorBanner, Loading } from "../components/ui";
import { Facts } from "../components/Sea";
import { useMarkPrices } from "../data/markPrices";
import { type PricedAccount, type PricedPosition, bybitSymbol, onPaidIn, priceAccount } from "../data/positions";
import { signed } from "../chart/water";
import { useT } from "../i18n/locale";
import { CoinChart } from "./CoinChart";
import { STALE_MS, coinOf, fmtNum, fmtPnl, fmtUsd, pnlTone, whenDay, whenMinute } from "./paperFormat";

const orDash = (v: number | null, fmt: (v: number) => string) => (v == null ? "—" : fmt(v));

function PositionRow({ position: p, open, onCoin }: { position: PricedPosition; open: boolean; onCoin: () => void }) {
  const t = useT().bots.paperAccount;
  const chart = useT().bots.coinChart;
  const short = p.position_side === "short";
  return (
    <div className="tr">
      <div className="what">
        <button
          type="button"
          className="coin"
          aria-pressed={open}
          title={open ? chart.close : chart.title(coinOf(p.symbol))}
          onClick={onCoin}
        >
          {coinOf(p.symbol)}
        </button>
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
 * A bot's page below its curve, laid out like an exchange's: the account's worth and its trades' sums on top, always in
 * view, and one zone at a time under it. A coin's chart opens between the two and stays there from zone to zone. A real account is read every few minutes, so its figures say when. The tab is in the address, so a reload or the way back keeps it.
 * Prices tick here alone, so the zones handed in are not drawn again with each one.
 */
export function AccountDesk({
  account,
  row,
  real,
  fills,
  chart,
  onChart,
  sums,
  buttons,
  zones,
}: {
  account: Loaded<PaperAccount | null>;
  /** The same account as the list of bots holds it, with what it has realized. */
  row: BotAccount | undefined;
  real: boolean;
  /** The bot's trades, for a coin's chart. */
  fills: PaperFill[] | undefined;
  /** The coin whose chart is open, as the bot's records spell it. */
  chart: string | null;
  onChart: (symbol: string | null) => void;
  /** What the bot's trades add up to, under the account's own figures. */
  sums: ReactNode;
  buttons: ReactNode;
  zones: Record<Exclude<Tab, "positions">, ReactNode>;
}) {
  const t = useT().bots.paperAccount;
  const [query, setQuery] = useSearchParams();
  const tab = TABS.find((x) => x === query.get("tab")) ?? "positions";
  const d = account.data;
  const { marks, live } = useMarkPrices(d ? d.positions.map((p) => bybitSymbol(p.symbol)) : []);
  const a = d && priceAccount(d, marks);
  const paidIn = onPaidIn(row, marks);
  const readAt = real && d ? whenMinute(d.saved_ms) : null;
  const stale = real && d != null && Date.now() - d.saved_ms > STALE_MS;

  return (
    <>
      <ErrorBanner error={account.error} onRetry={account.reload} />
      <div className="facts-row">
        <div className="stack">
          <Facts
            items={[
              ...(paidIn ? [{
                      k: t.paidIn,
                      v: fmtUsd(paidIn.paid - paidIn.out),
                      note: t.paidInSince(whenDay(paidIn.since_ms), paidIn.out > 0 ? { all: fmtUsd(paidIn.paid), out: fmtUsd(paidIn.out) } : null),
                    }] : []),
              {
                k: t.equity,
                v: orDash(a && a.equity, fmtUsd),
                note: paidIn?.open ? t.overPaidIn(fmtPnl(paidIn.gain), paidIn.out > 0 ? null : signed(paidIn.pct)) : undefined,
              },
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
              {
                k: t.balance,
                v: orDash(a && a.balance, fmtUsd),
                note: readAt && <span className={stale ? "stale" : undefined}>{t.readAt(readAt)}</span>,
              },
            ]}
          />
          {sums}
        </div>
        {buttons}
      </div>
      {chart && (
        <CoinChart
          key={bybitSymbol(chart)}
          symbol={chart}
          account={d}
          real={real}
          fills={fills}
          onClose={() => onChart(null)}
        />
      )}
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
          {tab === "positions" ? (
            <Positions account={account} priced={a} readAt={readAt} real={real} chart={chart} onChart={onChart} />
          ) : (
            zones[tab]
          )}
        </div>
      </div>
    </>
  );
}

function Positions({
  account,
  priced: a,
  readAt,
  real,
  chart,
  onChart,
}: {
  account: Loaded<PaperAccount | null>;
  priced: PricedAccount | null;
  /** When a real account was read; null on a paper one, and while there is no account to show. */
  readAt: string | null;
  real: boolean;
  chart: string | null;
  onChart: (symbol: string | null) => void;
}) {
  const t = useT().bots.paperAccount;
  const charted = chart && bybitSymbol(chart);
  return (
    <section>
      {!a && account.loading && <Loading what={t.loading} />}
      {!a && !account.loading && !account.error && <div className="msg">{real ? t.noRealAccount : t.noAccount}</div>}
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
              <PositionRow
                position={p}
                key={`${p.symbol}-${p.position_side}`}
                open={charted === bybitSymbol(p.symbol)}
                onCoin={() => onChart(charted === bybitSymbol(p.symbol) ? null : p.symbol)}
              />
            ))}
          </div>
          <div className="hint" style={{ marginTop: 12 }}>
            {t.hint}
          </div>
        </>
      )}
      {readAt && (
        <div className="hint" style={{ marginTop: 6 }}>
          {t.readHint(readAt)}
        </div>
      )}
    </section>
  );
}
