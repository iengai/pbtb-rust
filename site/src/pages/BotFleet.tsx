import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { NavLink, Outlet, useOutletContext, useSearchParams } from "react-router-dom";
import { api } from "../api/client";
import { type Loaded, useLoad } from "../api/hooks";
import type { BotOverview } from "../api/types";
import { useRangeLabel } from "../chart/ReturnSea";
import { DEFAULT_RANGE, RANGES, selectWindow } from "../chart/returnCurve";
import { signed } from "../chart/water";
import { StatusSign } from "../components/icons";
import { ErrorBanner, Loading } from "../components/ui";
import { byStatus, statusOf } from "../data/status";
import { useT } from "../i18n/locale";

const POLL_MS = 15_000;

type Fleet = Loaded<BotOverview[]> & {
  /** Fetches configs and curves again too, which a poll leaves as they are. */
  refresh: () => void;
  /** Leaves a deleted bot out before the next answer does. */
  drop: (id: string) => void;
  /** The chosen window, an index into RANGES: one for the list and every bot's page. */
  range: number;
  setRange: (i: number) => void;
};

// The bots with their configs and curves, which come in one answer when the page
// opens. A poll asks for the states alone and keeps the rest, unless the list
// has a bot it does not know.
export function BotFleet() {
  const have = useRef<BotOverview[] | null>(null);
  const [gone, setGone] = useState<string | null>(null);
  const [range, setRange] = useState(DEFAULT_RANGE);
  const { data, error, loading, reload } = useLoad(
    async () => {
      if (have.current) {
        const { bots } = await api.listBots();
        // Read after the wait: a refresh meanwhile has emptied it.
        const known = new Map((have.current ?? []).map((b) => [b.bot_id, b]));
        const merged = bots.flatMap((b) => {
          const old = known.get(b.bot_id);
          return old ? [{ ...old, ...b }] : [];
        });
        if (merged.length === bots.length) return (have.current = merged);
      }
      return (have.current = (await api.overview()).bots);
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
  const bots = useMemo(() => data?.filter((b) => b.bot_id !== gone) ?? null, [data, gone]);
  const fleet: Fleet = { data: bots, error, loading, reload, refresh, drop: setGone, range, setRange };
  return <Outlet context={fleet} />;
}

export const useFleet = () => useOutletContext<Fleet>();

// Every bot beside the open one, a press away: a column on a wide window, a
// strip that scrolls sideways above the page on a narrower one.
export function BotRail({ id }: { id: string }) {
  const t = useT();
  const { data, error, loading, reload, range } = useFleet();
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
              return (
                <div key={g} className="rail-group" role="group" aria-label={t.bots.list.groups[g].title}>
                  <div className="rail-title" aria-hidden="true">
                    {t.bots.list.groups[g].title}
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
                        <b className={b.ret != null && b.ret < 0 ? "down" : undefined}>{signed(b.ret)}</b>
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
