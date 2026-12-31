import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import { CurvePaths, useEmptyText, useRangeLabel, useSpanText } from "../chart/ReturnSea";
import { type ChartWindow, DEFAULT_RANGE, RANGES, fmtMinute, selectWindow } from "../chart/returnCurve";
import { asSeries } from "../chart/showcase";
import { useReplay } from "../chart/useReplay";
import { useNarrow } from "../chart/useWidth";
import { type Pt, VIEW_W, at, rangeOf, signed, until, xOf } from "../chart/water";
import { Buoy, RangeSeg, ReplayButton, Sea } from "../components/Sea";
import { ErrorBanner, Loading } from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { type ShowcaseBot, type ShowcaseEntry, type ShowcaseIndex, staticData } from "../data/static";
import { useT } from "../i18n/locale";
import { ManagePanel } from "./ShowcaseManage";

type Ok = Extract<ChartWindow, { kind: "ok" }>;
type Entry = { bot: ShowcaseEntry; win: ChartWindow | null };

// The public listing: the operator's showcase bots, from the static index the
// collector publishes, one sea per bot and all on one scale. No token, no
// money: percentages and a link to each bot's copy-trading page on the
// exchange. `manage` opens the operator's switchboard with the page.
export function Showcase({ manage = false }: { manage?: boolean }) {
  const t = useT();
  const narrow = useNarrow();
  const [range, setRange] = useState(DEFAULT_RANGE);
  const [managing, setManaging] = useState(manage);
  const { data, error, loading, reload } = useLoad(async () => {
    const index = await staticData.showcase();
    if (!index) return null;
    // A bot file that fails to load costs its own curve, not the listing.
    const files = await Promise.all(index.bots.map((b) => staticData.showcaseBot(b.id).catch(() => null)));
    return { index, files };
  }, "showcase");
  const { session } = useAuth();
  const me = useLoad(() => (session ? api.me() : Promise.resolve(null)), session ? "me" : "me:none");
  const operator = me.data?.role === "operator";

  const entries = useMemo<Entry[]>(() => {
    const list = (data?.index.bots ?? []).map((bot, i) => {
      const file = data!.files[i];
      return { bot, win: file ? selectWindow(asSeries(file), range) : null };
    });
    const ret = (e: Entry) => (e.win?.kind === "ok" ? e.win.stats.ret : -Infinity);
    return list.sort((a, b) => ret(b) - ret(a));
  }, [data, range]);
  const drawn = entries.flatMap((e) => (e.win?.kind === "ok" ? [e.win] : []));
  const replay = useReplay(drawn.length ? `${range}` : "");
  const best = entries.find((e) => e.win?.kind === "ok");

  // One scale for every sea, set by the deepest and the tallest of them, so
  // two bots compare by eye across the page.
  const reach = Math.max(4, ...drawn.map((w) => extent(w).hi - extent(w).lo));
  const perPct = Math.min(narrow ? 5 : 9, (narrow ? 260 : 380) / reach);

  return (
    <>
      <div className="band">
        <div>
          <h1>
            {best?.win?.kind === "ok"
              ? t.showcase.leading(best.bot.name, signed(best.win.stats.ret))
              : t.showcase.title}
          </h1>
          <p>{t.showcase.lead}</p>
        </div>
        <div className="controls">
          <RangeSeg value={range} onChange={setRange} />
          {drawn.length > 0 && <ReplayButton replay={replay} days={RANGES[range]!.days ?? 0} />}
          {operator && (
            <button
              type="button"
              className="pillbtn frost"
              aria-expanded={managing}
              onClick={() => setManaging(!managing)}
            >
              {managing ? t.common.close : t.showcase.manage.cta}
            </button>
          )}
        </div>
      </div>
      {managing && <ManagePanel />}
      {(error || (loading && !data)) && (
        <div className="wrap">
          <ErrorBanner error={error} onRetry={reload} />
          {loading && !data && <Loading what={t.showcase.loading} />}
        </div>
      )}
      {entries.map((e, i) => (
        <Strip key={e.bot.id} entry={e} perPct={perPct} f={replay.f} first={i === 0} />
      ))}
      <div className="wrap">
        {!loading && !error && entries.length === 0 && <div className="msg">{t.showcase.nothing}</div>}
        {data && (
          <div className="note">
            {drawn.length > 1 && <div>{t.showcase.oneScale}</div>}
            {t.showcase.disclaimer} · {t.showcase.updated(fmtMinute(asOf(data)))}
          </div>
        )}
      </div>
    </>
  );
}

// The oldest of the curves' times: the listing's own only tells when it was last written.
const asOf = ({ index, files }: { index: ShowcaseIndex; files: (ShowcaseBot | null)[] }) =>
  Math.min(index.generated_at, ...files.flatMap((f) => (f ? [f.generated_at] : [])));

const extent = (win: Ok) =>
  rangeOf(
    win.view.map((p) => p.return_pct),
    2,
  );

// The room a strip's words need on their side of the surface.
const WORDS = 236;
const EDGE = 56;

// One bot's sea. Its words stand above the surface on a gain and under it on a
// loss, so the figure is always on its own side of 0%.
function Strip({ entry, perPct, f, first }: { entry: Entry; perPct: number; f: number; first: boolean }) {
  const t = useT();
  const narrow = useNarrow();
  const emptyText = useEmptyText();
  const rangeLabel = useRangeLabel();
  const spanText = useSpanText();
  const { bot, win } = entry;
  const to = `/p/bots/${encodeURIComponent(bot.id)}`;
  const ok = win?.kind === "ok" ? win : null;
  const pts = useMemo<Pt[]>(() => ok?.view.map((p) => ({ ts: p.ts, v: p.return_pct })) ?? [], [ok]);

  const words = (figure: string, down: boolean, top: number, line: string) => (
    <div className="words" style={{ top }}>
      <h2>
        <Link to={to}>{bot.name}</Link>
      </h2>
      <div className={`big${down ? " down" : ""}`}>{figure}</div>
      <p>{line}</p>
      <div className="links">
        <Link to={to}>{t.showcase.details}</Link>
        {bot.public_url && (
          <a href={bot.public_url} target="_blank" rel="noopener noreferrer">
            {t.showcase.onExchange(exchangeLabel(bot.exchange))} ↗
          </a>
        )}
      </div>
    </div>
  );

  if (!ok) {
    const text = win?.kind === "empty" ? emptyText(win)[0] : t.returns.chart.empty.noData;
    return (
      <Sea height={WORDS + EDGE + 20} zero={WORDS + 20} strip={!first}>
        {words("—", false, 24, text)}
      </Sea>
    );
  }

  const { hi, lo } = extent(ok);
  const sunk = ok.stats.ret < 0;
  const top = narrow ? WORDS + 20 : sunk ? EDGE : Math.max(EDGE, WORDS + 20 - hi * perPct);
  const bottom = narrow || !sunk ? EDGE : Math.max(EDGE, WORDS + 30 + lo * perPct);
  const y = (v: number) => top + (hi - v) * perPct;
  const height = Math.round(top + (hi - lo) * perPct + bottom);
  const x = xOf(ok.axis);
  const ts = pts[0]!.ts + f * (pts[pts.length - 1]!.ts - pts[0]!.ts);
  const now = at(pts, ts) ?? ok.stats.ret;

  return (
    <Sea height={height} zero={y(0)} strip={!first}>
      <div className="plot">
        <svg
          viewBox={`0 0 ${VIEW_W} ${height}`}
          preserveAspectRatio="none"
          role="img"
          aria-label={`${bot.name}: ${rangeLabel(ok.stats.label)} ${signed(ok.stats.ret)}`}
        >
          <CurvePaths pts={until(pts, ts)} x={x} y={y} pools />
        </svg>
        <Buoy x={x(ts) / VIEW_W} y={y(now)} size={narrow ? 18 : 24} down={now < 0} bob={f === 1} />
      </div>
      {words(
        signed(now),
        now < 0,
        narrow ? 20 : sunk ? y(0) + 24 : y(0) - WORDS + 8,
        `${spanText(ok)} · ${t.showcase.peakAndDrop(signed(ok.stats.peak), signed(ok.stats.maxDrawdown))}`,
      )}
    </Sea>
  );
}
