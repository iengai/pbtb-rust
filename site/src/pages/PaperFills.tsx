import { useState } from "react";
import type { Loaded } from "../api/hooks";
import type { PaperFill, PaperFills } from "../api/types";
import { ErrorBanner, Loading } from "../components/ui";
import { Facts } from "../components/Sea";
import { useT } from "../i18n/locale";
import { fillAction, fillKind, filterChoices, filterFills, type KindChoice } from "./fillKind";
import { paperFillsCsv } from "./paperFillsCsv";
import { coinOf, fmtFunding, fmtNum, fmtPnl, fmtUsd, pnlTone } from "./paperFormat";

// How many rows the page lists at first and adds per press; the export carries every row the filters keep.
const PAGE = 20;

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

/** One trade or funding settlement: the order in its side's colour, what it did to the position in its result's. */
function FillRow({ fill: f }: { fill: PaperFill }) {
  const p = useT().bots.paperFills;
  const kind = fillKind(f);
  const funding = kind === "funding";
  const action = fillAction(f);
  // An opening fill realizes nothing, so its zero reads as no result.
  const result = funding || action === "closeLong" || action === "closeShort" || f.pnl ? f.pnl : null;
  return (
    <div className="tr">
      <div className="when">{when(f.ts_ms)}</div>
      <div className="what">
        <b>{coinOf(f.symbol)}</b>
        <span>
          {funding ? (
            f.pnl ? (
              <span className={`tag${pnlTone(f.pnl)}`}>{f.pnl > 0 ? p.received : p.paid}</span>
            ) : (
              <span className="muted">—</span>
            )
          ) : (
            <span className={`tag solid ${f.side === "buy" ? "buy" : "sell"}`}>{p.action[action]}</span>
          )}
        </span>
        <span title={f.reason}>
          {kind ? (
            <span className={`tag${funding ? "" : pnlTone(f.pnl)}`}>{p.kinds[kind]}</span>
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
      <div className="num value">
        {fmtUsd(f.price * f.qty)}
      </div>
      <div className="num cell" data-label={p.fee}>
        {funding ? "—" : f.fee.toFixed(4)}
      </div>
      <div className={`num pnl fill${pnlTone(result)}${result == null ? " none" : ""}`}>
        {result == null ? "—" : funding ? fmtFunding(result) : fmtPnl(result)}
      </div>
    </div>
  );
}

/** A paper bot's simulated trades: they reach no exchange, so the console is where they are read. */
export function PaperFillsCard({ botId, fills }: { botId: string; fills: Loaded<PaperFills | null> }) {
  const t = useT();
  const p = t.bots.paperFills;
  const [shown, setShown] = useState(PAGE);
  const [coin, setCoin] = useState<string | null>(null);
  const [kind, setKind] = useState<KindChoice | null>(null);
  const d = fills.data;
  const choices = filterChoices(d?.fills ?? []);
  const filtered = coin != null || kind != null;
  const kept = d ? filterFills(d.fills, { coin, kind }) : [];
  const newestFirst = [...kept].reverse().slice(0, shown);
  const keptPnl = kept.reduce<number | null>((sum, f) => (sum == null || f.pnl == null ? null : sum + f.pnl), 0);
  const file = [botId, "paper-fills", coin, kind].filter(Boolean).join("-");

  return (
    <section>
      <div className="sec-head">
        <div className="hint">{p.hint}</div>
        <button
          type="button"
          className="btn"
          disabled={kept.length === 0}
          onClick={() => download(`${file}.csv`, paperFillsCsv(kept))}
        >
          {filtered ? p.exportFiltered : p.exportCsv}
        </button>
      </div>
      <ErrorBanner error={fills.error} onRetry={fills.reload} />
      {!d && fills.loading && <Loading what={p.loading} />}
      {d && (
        <>
          <Facts
            items={[
              { k: p.trades, v: d.trades ?? d.total },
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
              ...(d.funding == null
                ? []
                : [
                    {
                      k: p.funding,
                      v: <span className={`fill${pnlTone(d.funding)}`}>{fmtFunding(d.funding)}</span>,
                    },
                  ]),
            ]}
          />
          {d.fills.length === 0 ? (
            <div className="msg">{p.none}</div>
          ) : (
            <>
              <div className="controls fill-filters">
                <select
                  className="pillbtn frost"
                  aria-label={p.coin}
                  value={coin ?? ""}
                  onChange={(e) => {
                    setCoin(e.target.value || null);
                    setShown(PAGE);
                  }}
                >
                  <option value="">{p.allCoins}</option>
                  {choices.coins.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
                <select
                  className="pillbtn frost"
                  aria-label={p.kind}
                  value={kind ?? ""}
                  onChange={(e) => {
                    setKind((e.target.value || null) as KindChoice | null);
                    setShown(PAGE);
                  }}
                >
                  <option value="">{p.allKinds}</option>
                  {choices.kinds.map((k) => (
                    <option key={k} value={k}>
                      {p.kinds[k]}
                    </option>
                  ))}
                </select>
              </div>
              {kept.length === 0 && <div className="msg">{p.noMatch}</div>}
              <div className="rows paper-fills" hidden={kept.length === 0}>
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
              {kept.length > newestFirst.length && (
                <button type="button" className="btn more" onClick={() => setShown((n) => n + PAGE)}>
                  {p.more}
                </button>
              )}
              <div className="hint" style={{ marginTop: 8 }}>
                {p.showing(newestFirst.length, filtered ? kept.length : d.total)}
                {filtered && keptPnl != null && kept.length > 0 && ` ${p.matching(fmtFunding(keptPnl))}`}
                {d.truncated && ` ${p.truncated(d.fills.length)}`}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}
