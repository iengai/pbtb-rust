import { useState } from "react";
import { useLoad } from "../api/hooks";
import { api } from "../api/client";
import type { PaperFill } from "../api/types";
import { AccountBadge, ErrorBanner, Loading } from "../components/ui";
import { Facts } from "../components/Sea";
import { useT } from "../i18n/locale";
import { fillAction, fillKind } from "./fillKind";
import { paperFillsCsv } from "./paperFillsCsv";

// How many rows the page lists at first and adds per press; the export carries every fill the API returned.
const PAGE = 20;
const POLL_MS = 60_000;

const fmtNum = (v: number, digits = 6) => Number(v.toPrecision(digits)).toString();
const fmtUsd = (v: number) => `${v < 0 ? "−" : ""}${Math.abs(v).toFixed(2)}`;
const fmtPnl = (v: number) => `${v > 0 ? "+" : ""}${fmtUsd(v)}`;
const pnlTone = (v: number | null) => (v ? (v > 0 ? " buy" : " sell") : "");
const coinOf = (symbol: string) => symbol.split(/[/:]/)[0]!.replace(/USDT$/, "");

const two = (n: number) => String(n).padStart(2, "0");
/** Local time the way an exchange's trade list writes it, the year only on another year's trades. */
function when(ms: number) {
  const d = new Date(ms);
  const year = d.getFullYear() === new Date().getFullYear() ? "" : `${d.getFullYear()}-`;
  return `${year}${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}

function download(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** One trade: the order in its side's colour, what it did to the position in its result's. */
function FillRow({ fill: f }: { fill: PaperFill }) {
  const p = useT().bots.paperFills;
  const kind = fillKind(f);
  const action = fillAction(f);
  // An opening fill realizes nothing, so its zero reads as no result.
  const result = action === "closeLong" || action === "closeShort" || f.pnl ? f.pnl : null;
  return (
    <div className="tr">
      <div className="when">{when(f.ts_ms)}</div>
      <div className="what">
        <b>{coinOf(f.symbol)}</b>
        <span>
          <span className={`tag solid ${f.side === "buy" ? "buy" : "sell"}`}>{p.action[action]}</span>
        </span>
        <span title={f.reason}>
          {kind ? (
            <span className={`tag${pnlTone(f.pnl)}`}>{p.kinds[kind]}</span>
          ) : (
            <span className="muted">{f.reason === "unknown" ? "—" : f.reason}</span>
          )}
        </span>
      </div>
      <div className="num cell" data-label={p.price}>
        {fmtNum(f.price)}
      </div>
      <div className="num cell" data-label={p.qty}>
        {fmtNum(f.qty)}
      </div>
      <div className="num cell value" data-label={p.value}>
        {fmtUsd(f.price * f.qty)}
      </div>
      <div className="num cell" data-label={p.fee}>
        {f.fee.toFixed(4)}
      </div>
      <div className={`num pnl fill${pnlTone(result)}${result == null ? " none" : ""}`}>
        {result == null ? "—" : fmtPnl(result)}
      </div>
    </div>
  );
}

/** A paper bot's simulated trades: they reach no exchange, so the console is where they are read. */
export function PaperFillsCard({ botId }: { botId: string }) {
  const t = useT();
  const p = t.bots.paperFills;
  const [shown, setShown] = useState(PAGE);
  const fills = useLoad(() => api.paperFills(botId), `paper-fills:${botId}`, POLL_MS);
  const d = fills.data;
  const newestFirst: PaperFill[] = d ? [...d.fills].reverse().slice(0, shown) : [];

  return (
    <section>
      <div className="sec-head">
        <div>
          <h2>{p.title}</h2>
          <AccountBadge paper />
        </div>
        <button
          type="button"
          className="btn"
          disabled={!d || d.fills.length === 0}
          onClick={() => d && download(`${botId}-paper-fills.csv`, paperFillsCsv(d.fills))}
        >
          {p.exportCsv}
        </button>
      </div>
      <div className="hint" style={{ marginBottom: 12 }}>
        {p.hint}
      </div>
      <ErrorBanner error={fills.error} onRetry={fills.reload} />
      {!d && fills.loading && <Loading what={p.loading} />}
      {d && (
        <>
          <Facts
            items={[
              { k: p.trades, v: d.total },
              { k: p.fees, v: fmtUsd(d.fees) },
              {
                k: p.realizedPnl,
                v:
                  d.realized_pnl == null ? (
                    "—"
                  ) : (
                    <span className={`fill${pnlTone(d.realized_pnl)}`}>{fmtPnl(d.realized_pnl)}</span>
                  ),
              },
            ]}
          />
          {d.fills.length === 0 ? (
            <div className="msg">{p.none}</div>
          ) : (
            <>
              <div className="rows paper-fills" style={{ marginTop: 20 }}>
                <div className="th">
                  <div>{p.time}</div>
                  <div>{p.coin}</div>
                  <div>{p.side}</div>
                  <div>{p.kind}</div>
                  <div className="num">{p.price}</div>
                  <div className="num">{p.qty}</div>
                  <div className="num value">{p.value}</div>
                  <div className="num">{p.fee}</div>
                  <div className="num">{p.pnl}</div>
                </div>
                {newestFirst.map((f, i) => (
                  <FillRow fill={f} key={`${f.ts_ms}-${i}`} />
                ))}
              </div>
              {d.fills.length > newestFirst.length && (
                <button type="button" className="btn more" onClick={() => setShown((n) => n + PAGE)}>
                  {p.more}
                </button>
              )}
              <div className="hint" style={{ marginTop: 8 }}>
                {p.showing(newestFirst.length, d.total)}
                {d.truncated && ` ${p.truncated(d.fills.length)}`}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}
