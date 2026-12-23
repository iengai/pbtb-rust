import { useLoad } from "../api/hooks";
import { api } from "../api/client";
import type { PaperFill } from "../api/types";
import { AccountBadge, ErrorBanner, Loading, Tile } from "../components/ui";
import { useLang, useT } from "../i18n/locale";
import { paperFillsCsv } from "./paperFillsCsv";

// How many rows the page lists; the export carries every fill the API returned.
const LISTED = 100;
const POLL_MS = 60_000;

const fmtNum = (v: number, digits = 6) => Number(v.toPrecision(digits)).toString();
const fmtUsd = (v: number) => `${v < 0 ? "−" : ""}${Math.abs(v).toFixed(2)}`;
const coinOf = (symbol: string) => symbol.split(/[/:]/)[0]!.replace(/USDT$/, "");

function download(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** A paper bot's simulated trades: they reach no exchange, so the console is where they are read. */
export function PaperFillsCard({ botId }: { botId: string }) {
  const t = useT();
  const p = t.bots.paperFills;
  const { lang } = useLang();
  const fills = useLoad(() => api.paperFills(botId), `paper-fills:${botId}`, POLL_MS);
  const d = fills.data;
  const newestFirst: PaperFill[] = d ? [...d.fills].reverse().slice(0, LISTED) : [];
  const posLabel = (side: string) => (side === "long" ? t.bots.long : side === "short" ? t.bots.short : side);
  const when = (ms: number) =>
    new Date(ms).toLocaleString(lang === "zh" ? "zh-CN" : undefined, { hour12: false });

  return (
    <div className="card tight" style={{ marginTop: 18 }}>
      <div className="card-title chart">
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          {p.title}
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
          <div className="tiles" style={{ gridTemplateColumns: "repeat(auto-fit, minmax(140px, 1fr))" }}>
            <Tile k={p.trades} v={d.total} />
            <Tile k={p.fees} v={fmtUsd(d.fees)} />
            <Tile
              k={p.realizedPnl}
              v={d.realized_pnl == null ? "—" : fmtUsd(d.realized_pnl)}
              tone={d.realized_pnl == null ? undefined : d.realized_pnl >= 0 ? "up" : "down"}
            />
          </div>
          {d.fills.length === 0 ? (
            <div className="msg">{p.none}</div>
          ) : (
            <>
              <div className="table paper-fills">
                <div className="th">
                  <div>{p.time}</div>
                  <div>{p.coin}</div>
                  <div>{p.side}</div>
                  <div className="num">{p.qty}</div>
                  <div className="num">{p.price}</div>
                  <div className="num">{p.fee}</div>
                  <div className="num">{p.pnl}</div>
                  <div>{p.reason}</div>
                </div>
                {newestFirst.map((f, i) => (
                  <div className="tr" key={`${f.ts_ms}-${i}`}>
                    <div className="tnum">{when(f.ts_ms)}</div>
                    <div>{coinOf(f.symbol)}</div>
                    <div>
                      {f.side === "buy" ? p.buy : f.side === "sell" ? p.sell : f.side}
                      {f.position_side && ` · ${posLabel(f.position_side)}`}
                    </div>
                    <div className="num tnum">{fmtNum(f.qty)}</div>
                    <div className="num tnum">{fmtNum(f.price)}</div>
                    <div className="num tnum">{f.fee.toFixed(4)}</div>
                    <div
                      className="num tnum"
                      style={{
                        color: f.pnl ? (f.pnl > 0 ? "var(--pnl)" : "var(--pnl-neg)") : undefined,
                      }}
                    >
                      {f.pnl == null ? "—" : f.pnl === 0 ? "0" : fmtUsd(f.pnl)}
                    </div>
                    <div className="ellipsis muted" title={f.reason}>
                      {f.reason}
                    </div>
                  </div>
                ))}
              </div>
              <div className="hint" style={{ marginTop: 8 }}>
                {p.showing(newestFirst.length, d.total)}
                {d.truncated && ` ${p.truncated(d.fills.length)}`}
              </div>
            </>
          )}
        </>
      )}
    </div>
  );
}
