import { exchangeLabel } from "../data/exchange";
import { type ReactNode, useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { useLoad } from "../api/hooks";
import { Brush, ComboChart, PresetBar } from "../chart/ComboChart";
import {
  type ComboSeries,
  RUN_COLORS,
  type Scale,
  type Span,
  domainOf,
  initialSelection,
  presetSpan,
} from "../chart/combo";
import { fmtDate, fmtSignedPct } from "../chart/returnCurve";
import { type BotRuns, MAX_BOTS_PER_TEMPLATE, botsForTemplate, fmtCap } from "../chart/showcase";
import { type TemplateBacktest, staticData } from "../data/static";
import { useT } from "../i18n/locale";
import { wipedOut } from "./metrics";

type ListedBot = BotRuns & { key: string; color: string };

// A config page's opening chart: the backtest and the live runs of the config on the
// showcase bots on one chart, a period to choose, and the bot list with a
// checkbox per bot that draws all of that bot's runs. The bot with the newest
// run is drawn first; a config no public bot has run shows the backtest alone
// and no list.
export function ConfigChart({
  template,
  title,
  children,
}: {
  template: TemplateBacktest;
  title: ReactNode;
  /** What the page puts between the chart and the list of live runs. */
  children?: ReactNode;
}) {
  const t = useT();
  const bots = useLoad(() => staticData.showcaseBots(), "showcase:bots");
  const listed = useMemo<ListedBot[]>(
    () =>
      (bots.data ? botsForTemplate(bots.data, template.name) : []).map((g, i) => ({
        ...g,
        key: g.bot.id,
        color: RUN_COLORS[i % RUN_COLORS.length]!,
      })),
    [bots.data, template.name],
  );
  // Untouched, the selection is the bot with the newest run; a click takes over from there.
  const [picked, setPicked] = useState<Set<string> | null>(null);
  const selected = picked ?? initialSelection(listed);

  const backtest = useMemo<ComboSeries[]>(
    () => [
      {
        id: "equity",
        label: t.configs.chart.backtest,
        color: "var(--curve)",
        points: template.points.map((p) => ({ ts: p.ts, v: p.equity })),
      },
      {
        id: "balance",
        label: t.configs.chart.balance,
        color: "var(--sea-text)",
        dashed: true,
        points: template.points.map((p) => ({ ts: p.ts, v: p.balance })),
      },
    ],
    [template.points, t],
  );
  // One series per run, in its bot's colour: each run counts from its own
  // start, so a bot's runs cannot be joined into one line. That start is the
  // series' first point, so a period opening before the run re-bases it where
  // the caption does; a run on the money put in keeps it at any period. It stands before the first close, which carries its
  // day's midnight.
  const live = useMemo<{ key: string; series: ComboSeries }[]>(
    () =>
      listed.flatMap((g) =>
        g.runs.map((r) => ({
          key: g.key,
          series: {
            id: `${g.key}:${r.start}`,
            label: g.bot.name,
            color: g.color,
            fixed: r.on_paid_in,
            points: [{ ts: Math.min(r.start, r.points[0]!.ts - 86400), v: 1 }, ...r.points.map((p) => ({ ts: p.ts, v: 1 + p.return_pct / 100 }))],
          },
        })),
      ),
    [listed],
  );
  // The domain takes every run, ticked or not, so toggling one never moves
  // the axis under the reader.
  const domain = useMemo(() => domainOf([...backtest, ...live.map((l) => l.series)]), [backtest, live]);
  const [chosen, setChosen] = useState<Span | null>(null);
  // Log by default: a backtest that multiplies its capital is read as
  // multiples, and over a short period the two scales draw the same line.
  const [scale, setScale] = useState<Scale>("log");
  const span = chosen && domain ? chosen : domain ? presetSpan(domain, null) : null;
  const shown = useMemo(
    () => [...backtest, ...live.filter((l) => selected.has(l.key)).map((l) => l.series)],
    [backtest, live, selected],
  );

  const toggle = (key: string) =>
    setPicked((prev) => {
      const next = new Set(prev ?? selected);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });

  const controls = domain && span && (
    <PresetBar domain={domain} span={span} onSpan={setChosen} scale={scale} onScale={setScale} />
  );
  return (
    <>
      <ComboChart
        series={shown}
        span={span ?? { from: 0, to: 0 }}
        scale={scale}
        title={title}
        figure={wipedOut(template.metrics) ? t.configs.wipedOut : undefined}
        controls={controls}
      />
      <div className="wrap">
        {domain && span && (
          <section className="under-chart">
            <Brush overview={backtest[0]!} domain={domain} span={span} onSpan={setChosen} />
            <div className="legend">
              <span>
                <i className="swatch" style={{ background: "var(--curve)" }} /> {t.configs.chart.backtest}
              </span>
              <span>
                <i className="swatch dash" /> {t.configs.chart.balance}
              </span>
            </div>
            <div className="hint">{t.configs.chart.hint}</div>
          </section>
        )}
        {children}
        {listed.length > 0 && (
          <section>
            <div className="sec-head">
              <div>
                <h2>{t.showcase.runs.title}</h2>
              </div>
              <button type="button" className="btn" disabled={selected.size === 0} onClick={() => setPicked(new Set())}>
                {t.showcase.runs.clearAll}
              </button>
            </div>
            <p className="lede">{t.showcase.runs.lead(MAX_BOTS_PER_TEMPLATE)}</p>
            {listed.map(({ bot, runs, key, color }) => (
              <div key={key} className="run-row">
                <label>
                  <input
                    type="checkbox"
                    aria-label={bot.name}
                    checked={selected.has(key)}
                    onChange={() => toggle(key)}
                  />
                  <i className="swatch" style={{ background: color }} />
                </label>
                <Link to={`/p/bots/${encodeURIComponent(bot.id)}`} className="strong">
                  {bot.name}
                </Link>
                {bot.public_url && (
                  <a href={bot.public_url} target="_blank" rel="noopener noreferrer">
                    {t.showcase.onExchange(exchangeLabel(bot.exchange))} ↗
                  </a>
                )}
                <div className="run-segs">
                  {runs.map((r) => (
                    <span key={r.start} style={{ color: r.return_pct >= 0 ? "var(--up)" : "var(--down)" }}>
                      {t.showcase.runs.caption({
                        cap: fmtCap(r.cap_usdt),
                        start: fmtDate(r.start),
                        end: r.end != null ? fmtDate(r.end) : t.showcase.runs.ongoing,
                        days: r.days,
                        ret: fmtSignedPct(r.return_pct),
                      })}
                    </span>
                  ))}
                </div>
              </div>
            ))}
            <div className="note">{t.showcase.disclaimer}</div>
          </section>
        )}
      </div>
    </>
  );
}
