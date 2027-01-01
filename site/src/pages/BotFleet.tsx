import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { NavLink, Outlet, useOutletContext, useSearchParams } from "react-router-dom";
import { api } from "../api/client";
import { type Loaded, useLoad } from "../api/hooks";
import type { BotAccount, BotOverview } from "../api/types";
import { useRangeLabel } from "../chart/ReturnSea";
import { withAccount } from "../chart/livePoint";
import { DEFAULT_RANGE, RANGES, selectWindow } from "../chart/returnCurve";
import { StatusSign } from "../components/icons";
import { ErrorBanner, Loading } from "../components/ui";
import { onPaidIn } from "../data/positions";
import { byStatus, statusOf } from "../data/status";
import { useT } from "../i18n/locale";
import { PriceFeed, RailPnl, ReturnFigure } from "./OpenPnl";

const POLL_MS = 15_000;
const ACCOUNTS_POLL_MS = 60_000;
// The collector brings a real bot's curve up within five minutes of a trade.
const CURVES_MS = 5 * 60_000;

type Fleet = Loaded<BotOverview[]> & {
  /** What each bot's account holds and has made; null until the first answer. */
  accounts: Loaded<BotAccount[] | null>;
  /** Fetches configs and curves again too, which a poll leaves as they are. */
  refresh: () => void;
  /** Leaves a deleted bot out before the next answer does. */
  drop: (id: string) => void;
  /** The chosen window, an index into RANGES: one for the list and every bot's page. */
  range: number;
  setRange: (i: number) => void;
};

// The bots with their configs and curves, which come in one answer when the page
// opens. A poll asks for the states alone and keeps the rest, unless the rest is
// some minutes old or the list has a bot it does not know.
export function BotFleet() {
  const have = useRef<BotOverview[] | null>(null);
  const haveAt = useRef(0);
  const [gone, setGone] = useState<string | null>(null);
  const [range, setRange] = useState(DEFAULT_RANGE);
  const { data, error, loading, reload } = useLoad(
    async () => {
      if (have.current && Date.now() - haveAt.current < CURVES_MS) {
        const { bots } = await api.listBots();
        // Read after the wait: a refresh meanwhile has emptied it.
        const known = new Map((have.current ?? []).map((b) => [b.bot_id, b]));
        const merged = bots.flatMap((b) => {
          const old = known.get(b.bot_id);
          return old ? [{ ...old, ...b }] : [];
        });
        if (merged.length === bots.length) return (have.current = merged);
      }
      const { bots } = await api.overview();
      haveAt.current = Date.now();
      return (have.current = bots);
    },
    "bots",
    POLL_MS,
  );
  const refresh = useCallback(() => {
    if (!have.current) return;
    have.current = null;
    reload();
  }, [reload]);
  // An id is the bot's name, so a later bot may take it: it is held back only
  // until an answer without it has come.
  useEffect(() => {
    if (gone && data && !data.some((b) => b.bot_id === gone)) setGone(null);
  }, [data, gone]);
  // Asked for once the list is there: beside it, an idle API would make both wait out a cold start.
  const ready = data != null;
  const accounts = useLoad(
    async () => (ready ? (await api.accounts()).accounts : null),
    ready ? "accounts" : "accounts:waiting",
    ACCOUNTS_POLL_MS,
  );
  const held = accounts.data;
  const bots = useMemo(
    () =>
      data
        ?.filter((b) => b.bot_id !== gone)
        .map((b) => ({ ...b, returns: withAccount(b.returns, held?.find((a) => a.bot_id === b.bot_id)) })) ?? null,
    [data, gone, held],
  );
  const fleet: Fleet = { accounts, data: bots, error, loading, reload, refresh, drop: setGone, range, setRange };
  return (
    <PriceFeed accounts={held ?? []}>
      <Outlet context={fleet} />
    </PriceFeed>
  );
}

export const useFleet = () => useOutletContext<Fleet>();

// Every bot beside the open one, a press away: a column on a wide window, a
// strip that scrolls sideways above the page on a narrower one.
export function BotRail({ id, children }: { id: string; children?: ReactNode }) {
  const t = useT();
  const { data, accounts, error, loading, reload, range } = useFleet();
  const rowOf = (bot: string) => accounts.data?.find((a) => a.bot_id === bot);
  const rangeLabel = useRangeLabel();
  const [query] = useSearchParams();
  const [unfolded, setUnfolded] = useState<{ live?: boolean; paper?: boolean }>({});
  const box = useRef<HTMLDivElement>(null);
  const bots = useMemo(
    () =>
      data &&
      byStatus(data).map((b) => {
        const win = b.returns && selectWindow(b.returns, range);
        return { ...b, status: statusOf(b), ret: win?.kind === "ok" ? (win.view.at(-1)?.return_pct ?? null) : null };
      }),
    [data, range],
  );

  const listed = bots?.some((b) => b.bot_id === id);
  useEffect(() => {
    const rail = box.current;
    const here = rail?.querySelector('[aria-current="page"]')?.getBoundingClientRect();
    if (!rail || !here) return;
    const view = rail.getBoundingClientRect();
    if (here.left < view.left || here.right > view.right) rail.scrollLeft += here.left - view.left - (view.width - here.width) / 2;
    if (here.top < view.top || here.bottom > view.bottom) rail.scrollTop += here.top - view.top - (view.height - here.height) / 2;
  }, [id, listed]);

  // The open tab goes along, so one zone can be compared from bot to bot.
  const tab = query.get("tab");
  const search = tab ? `?${new URLSearchParams({ tab })}` : "";
  const allOff = bots?.every((b) => b.status === "off");

  return (
    <aside className="rail">
      {children}
      <div className="rail-box" ref={box}>
        {!bots && loading && <Loading what={t.bots.list.loadingWhat} />}
        {!bots && !loading && <ErrorBanner error={error} onRetry={reload} />}
        {bots && (
          <nav aria-label={t.bots.rail.label}>
            <div className="rail-note">{t.bots.rail.returns(rangeLabel({ kind: "range", k: RANGES[range]!.k }))}</div>
            {(["live", "paper"] as const).map((g) => {
              const group = bots.filter((b) => b.paper === (g === "paper"));
              if (group.length === 0) return null;
              const folds = (b: (typeof group)[number]) => b.status === "off" && !allOff && b.bot_id !== id;
              const off = group.filter(folds).length;
              // Said of the group only where it holds for every bot in view.
              const paidIn = group.every((b) => (!unfolded[g] && folds(b)) || onPaidIn(rowOf(b.bot_id), {}) != null);
              return (
                <div key={g} className="rail-group" role="group" aria-label={t.bots.list.groups[g].title}>
                  <div className="rail-title" aria-hidden="true">
                    {t.bots.list.groups[g].title}
                    {paidIn && ` · ${t.bots.rail.onPaidIn}`}
                  </div>
                  {group
                    .filter((b) => unfolded[g] || !folds(b))
                    .map((b) => (
                      <NavLink
                        key={b.bot_id}
                        to={{ pathname: `/bots/${encodeURIComponent(b.bot_id)}`, search }}
                        className={({ isActive }) => (isActive ? "on" : "")}
                        title={`${b.name} · ${t.bots.status[b.status]}`}
                        onClick={(e) => {
                          // A press that opens a new tab leaves this page where it is.
                          if (!(e.metaKey || e.ctrlKey || e.shiftKey)) window.scrollTo(0, 0);
                        }}
                      >
                        <StatusSign status={b.status} />
                        <span className="ellipsis">{b.name}</span>
                        <span className="figs">
                          <ReturnFigure of={{ curve: b.ret, row: rowOf(b.bot_id), series: b.returns, range }} className="ret" />
                          <RailPnl row={rowOf(b.bot_id)} />
                        </span>
                      </NavLink>
                    ))}
                  {off > 0 && (
                    <button
                      type="button"
                      aria-expanded={unfolded[g] === true}
                      onClick={() => setUnfolded((u) => ({ ...u, [g]: !u[g] }))}
                    >
                      {unfolded[g] ? t.bots.list.hideOff : t.bots.rail.showOff(off)}
                    </button>
                  )}
                </div>
              );
            })}
          </nav>
        )}
      </div>
    </aside>
  );
}
