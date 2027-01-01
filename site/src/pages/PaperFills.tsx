import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Loaded } from "../api/hooks";
import type { LiveFills, PaperFill, PaperFills } from "../api/types";
import { Chevron, Cross } from "../components/icons";
import { Loading } from "../components/ui";
import { Facts, Seg } from "../components/Sea";
import { bybitSymbol } from "../data/positions";
import { useT } from "../i18n/locale";
import { fillAction, fillKind, filterChoices, filterFills, withoutFunding, type KindChoice } from "./fillKind";
import { paperFillsCsv } from "./paperFillsCsv";
import { coinOf, fmtFunding, fmtNum, fmtPnl, fmtUsd, pnlTone, when, whenMinute } from "./paperFormat";

// How many rows the page lists at first and adds per press; the export carries every row the filters keep.
const PAGE = 20;

function download(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** One filter of the list: a choice, and once one is made, the button that takes it back. */
function Filter<V extends string>({
  label,
  all,
  value,
  options,
  onChange,
}: {
  label: string;
  all: string;
  value: V | null;
  options: { v: V; name: string }[];
  onChange: (v: V | null) => void;
}) {
  const clear = useT().bots.paperFills.clear;
  const select = useRef<HTMLSelectElement>(null);
  return (
    <div className={`filter${value == null ? "" : " on"}`}>
      <select
        ref={select}
        aria-label={label}
        value={value ?? ""}
        onChange={(e) => onChange((e.target.value || null) as V | null)}
      >
        <option value="">{all}</option>
        {options.map((o) => (
          <option key={o.v} value={o.v}>
            {o.name}
          </option>
        ))}
      </select>
      {value == null ? (
        <Chevron size={14} />
      ) : (
        <button
          type="button"
          aria-label={clear(label)}
          title={clear(label)}
          onClick={() => {
            // This button leaves the page with the choice; the keyboard's place stays on the filter.
            select.current?.focus();
            onChange(null);
          }}
        >
          <Cross size={14} />
        </button>
      )}
    </div>
  );
}

/** One trade or funding settlement: the order in its side's colour, what it did to the position in its result's. */
function FillRow({ fill: f, only, onCoin }: { fill: PaperFill; only: boolean; onCoin: (button: HTMLElement) => void }) {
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
        <button
          type="button"
          className="coin"
          aria-pressed={only}
          title={only ? p.allCoins : p.onlyCoin(coinOf(f.symbol))}
          onClick={(e) => onCoin(e.currentTarget)}
        >
          {coinOf(f.symbol)}
        </button>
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

const Net = ({ v }: { v: number }) => <span className={`fill${pnlTone(v)}`}>{fmtPnl(v)}</span>;

/** The sums over some of a history's rows. */
type Totals = Pick<PaperFills, "total" | "trades" | "fees" | "funding" | "realized_pnl">;

/**
 * What a bot's trades add up to, for the top of its page: a paper bot's over its whole account, a real one's
 * from `LiveFills.current.since_ms` on, with that moment. Dashes hold its place while the trades load;
 * nothing is shown if no sums come of it.
 */
export function FillSums({
  totals,
  loading,
  since = null,
}: {
  totals: Totals | null;
  loading: boolean;
  /** From when a real bot's sums count, Unix milliseconds; it also gets the net the bot list shows. */
  since?: number | null;
}) {
  const t = useT().bots;
  const p = t.paperFills;
  if (!totals && !loading) return null;
  const pnl = totals?.realized_pnl ?? null;
  return (
    <div className="sums">
      <Facts
        items={[
          {
            k: p.trades,
            v: totals ? (totals.trades ?? totals.total) : "—",
            note: since != null && t.liveFills.from(whenMinute(since)),
          },
          { k: p.fees, v: totals ? fmtUsd(totals.fees) : "—" },
          { k: p.realizedPnl, v: pnl == null ? "—" : <Net v={pnl} /> },
          {
            k: p.funding,
            v:
              totals?.funding == null ? (
                "—"
              ) : (
                <span className={`fill${pnlTone(totals.funding)}`}>{fmtFunding(totals.funding)}</span>
              ),
          },
          ...(totals && since != null && pnl != null
            ? [{ k: p.net, v: <Net v={pnl - totals.fees + (totals.funding ?? 0)} /> }]
            : []),
        ]}
      />
    </div>
  );
}

/** The coin whose chart is open above the page's tabs, as the bot's records spell it, and the way to open another or, with null, none. */
type Charted = { chart: string | null; onChart: (symbol: string | null) => void };

/** A paper bot's simulated trades: they reach no exchange, so the console is where they are read. */
export function PaperFillsCard({
  botId,
  fills,
  chart,
  onChart,
}: {
  botId: string;
  fills: Loaded<PaperFills | null>;
} & Charted) {
  const p = useT().bots.paperFills;
  return <FillsCard name={`${botId}-paper-fills`} hint={p.hint} none={p.none} fills={fills} chart={chart} onChart={onChart} />;
}

/**
 * A real account's trades, read from its exchange by the collector. The list opens on the rows from
 * `current.since_ms` on: the present config's own, or those since the re-funding it was chosen for. The whole history, with whatever traded the account before, is a press away and in no sum.
 */
export function LiveFillsCard({
  botId,
  fills,
  chart,
  onChart,
}: {
  botId: string;
  fills: Loaded<LiveFills | null>;
} & Charted) {
  const p = useT().bots.liveFills;
  const [whole, setWhole] = useState(false);
  const d = fills.data;
  const through = d?.through_ms;
  const current = d?.current;
  const since = current && !whole ? current.since_ms : null;
  return (
    <>
      {current && d.total > current.total && (
        <div className="fills-period">
          <Seg
            label={p.periodLabel}
            options={[
              { v: "current", label: current.refunded ? p.currentFunds : p.current },
              { v: "whole", label: p.whole },
            ]}
            value={whole ? "whole" : "current"}
            onChange={(v) => setWhole(v === "whole")}
          />
          <span className="hint">
            {(whole ? p.wholeNote : current.refunded ? p.sinceFunding : current.switched ? p.sinceSwitch : p.sinceAdded)(
              when(current.since_ms),
            )}
          </span>
        </div>
      )}
      <FillsCard
        key={whole ? "whole" : "current"}
        name={`${botId}-fills`}
        hint={through ? p.hint(when(through)) : p.hintUnread}
        none={!through ? p.unread : since == null ? p.none : p.noneSince}
        fills={fills}
        chart={chart}
        onChart={onChart}
        since={since}
        total={since == null ? undefined : current?.total}
        summed={since != null}
      />
    </>
  );
}

function FillsCard({
  name,
  hint,
  none,
  fills,
  chart,
  onChart,
  since = null,
  total: counted,
  summed = true,
}: {
  /** What an exported file's name starts with. */
  name: string;
  hint: string;
  none: string;
  fills: Loaded<PaperFills | null>;
  /** Lists the rows from this moment on, Unix milliseconds; null lists all. */
  since?: number | null;
  /** How many rows there are from `since` on, also past the API's cap; the whole history's own count if left out. */
  total?: number;
  /** Whether the rows a filter keeps are summed. */
  summed?: boolean;
} & Charted) {
  const p = useT().bots.paperFills;
  const [shown, setShown] = useState(PAGE);
  const [coin, setCoinAlone] = useState<string | null>(null);
  const [kind, setKind] = useState<KindChoice | null>(null);
  const d = fills.data;
  const [funding, setFunding] = useState(true);
  const all = useMemo(() => (d?.fills ?? []).filter((f) => since == null || f.ts_ms >= since), [d, since]);
  const total = counted ?? d?.total ?? 0;
  const places = useMemo(() => new Map(all.map((f, i) => [f, i])), [all]);
  const listed = funding ? all : withoutFunding(all);
  const hasFunding = filterChoices(all).kinds.includes("funding");
  // The coins of the whole history: one that only paid funding stays a choice while the funding is hidden.
  const choices = { coins: filterChoices(all).coins, kinds: filterChoices(listed).kinds };
  const filtered = coin != null || kind != null || listed.length < all.length;
  const kept = filterFills(listed, { coin, kind });
  const newestFirst = [...kept].reverse().slice(0, shown);
  const keptPnl = kept.reduce<number | null>((sum, f) => (sum == null || f.pnl == null ? null : sum + f.pnl), 0);
  // Narrowing the list to a coin opens its chart, and going back to the whole list closes it. The chart outlives the
  // list, which comes back whole from another tab.
  const setCoin = (c: string | null) => {
    setCoinAlone(c);
    onChart(all.find((f) => coinOf(f.symbol) === c)?.symbol ?? null);
  };
  // The control just pressed and where it stood: the page changes around it, not under the reader.
  const pressed = useRef<{ control: HTMLElement; top: number } | null>(null);
  const hold = (control: HTMLElement) => {
    pressed.current = { control, top: control.getBoundingClientRect().top };
  };
  const filters = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!pressed.current) return;
    const { control, top } = pressed.current;
    pressed.current = null;
    window.scrollBy(0, control.getBoundingClientRect().top - top);
  }, [coin]);
  const toggleCoin = (f: PaperFill, button: HTMLElement) => {
    const next = coin == null ? coinOf(f.symbol) : null;
    const place = filterFills(listed, { coin: next, kind }).reverse().indexOf(f);
    // The page moves to a chart that opens; with none to open, the row pressed stays where it is.
    const opens = next != null && (chart == null || bybitSymbol(chart) !== bybitSymbol(f.symbol));
    if (!opens) hold(button);
    setCoin(next);
    setShown((n) => Math.max(n, place + 1));
  };
  const file = [name, coin, kind, listed.length < all.length && "no-funding"].filter(Boolean).join("-");

  return (
    <section>
      <div className="sec-head">
        <div className="hint">{hint}</div>
      </div>
      {!d && fills.loading && <Loading what={p.loading} />}
      {d && (
        <>
          {all.length === 0 ? (
            <div className="msg">{none}</div>
          ) : (
            <>
              <div className="fill-filters" ref={filters}>
                <Filter
                  label={p.coin}
                  all={p.allCoins}
                  value={coin}
                  options={choices.coins.map((c) => ({ v: c, name: c }))}
                  onChange={(c) => {
                    if (c == null && filters.current) hold(filters.current);
                    setCoin(c);
                    setShown(PAGE);
                  }}
                />
                <Filter
                  label={p.kind}
                  all={p.allKinds}
                  value={kind}
                  options={choices.kinds.map((k) => ({ v: k, name: p.kinds[k] }))}
                  onChange={(k) => {
                    setKind(k);
                    setShown(PAGE);
                  }}
                />
                {hasFunding && (
                  <button
                    type="button"
                    role="switch"
                    aria-checked={funding}
                    className="toggle"
                    onClick={() => {
                      setFunding(!funding);
                      if (kind === "funding") setKind(null);
                      setShown(PAGE);
                    }}
                  >
                    {p.showFunding}
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  disabled={kept.length === 0}
                  onClick={() => download(`${file}.csv`, paperFillsCsv(kept))}
                >
                  {filtered ? p.exportFiltered : p.exportCsv}
                </button>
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
                {newestFirst.map((f) => (
                  // Its place in the whole history, so a row the filters keep stays the same element.
                  <FillRow
                    fill={f}
                    key={places.get(f)}
                    only={coin != null}
                    onCoin={(button) => toggleCoin(f, button)}
                  />
                ))}
              </div>
              {kept.length > newestFirst.length && (
                <button type="button" className="btn more" onClick={() => setShown((n) => n + PAGE)}>
                  {p.more}
                </button>
              )}
              <div className="hint" style={{ marginTop: 8 }}>
                {p.showing(newestFirst.length, filtered ? kept.length : total)}
                {summed && filtered && keptPnl != null && kept.length > 0 && ` ${p.matching(fmtFunding(keptPnl))}`}
                {all.length < total && ` ${p.truncated(all.length)}`}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}
