import type { CSSProperties, ReactNode } from "react";
import { Link } from "react-router-dom";
import { type Pt, type Span, VIEW_W, pool, rangeOf, trail, xOf, yOf } from "../chart/water";
import type { Replay, Scrub } from "../chart/useReplay";
import { RANGES } from "../chart/returnCurve";
import { useT } from "../i18n/locale";

// One wave is 300 units long and the drawing repeats it eight times over twice
// the width it shows, so sliding it by half its width loops without a seam.
const SWELL = `M0 9${"q75 -9 150 0q75 9 150 0".repeat(8)}`;

export type Tick = { y: number; label: string; zero?: boolean };

// The picture every page opens with: sky above the 0% surface, water below it.
// `children` are drawn in the water's own layer, under the foam; `over` holds
// the headline and the controls.
export function Sea({
  height,
  zero,
  ticks = [],
  strip,
  children,
  over,
}: {
  height: number;
  /** The surface's distance from the top, in pixels. */
  zero: number;
  ticks?: Tick[];
  /** One of several seas stacked in a list: its sky starts from the ground's colour. */
  strip?: boolean;
  children?: ReactNode;
  over?: ReactNode;
}) {
  return (
    <section className={`sea${strip ? " strip" : ""}`} style={{ height }}>
      <div className="sky" style={{ height: zero }} />
      <div className="water" style={{ top: zero }} />
      <div className="shafts" style={{ top: zero }} aria-hidden="true" />
      <div className="crest" style={{ top: zero }} aria-hidden="true">
        <svg viewBox="0 0 2400 18" preserveAspectRatio="none">
          <path d={`${SWELL}V18H0z`} fill="var(--sea-1)" />
          <path d={SWELL} className="crest-line" />
        </svg>
      </div>
      <div className="grain" aria-hidden="true" />
      {ticks.map((k) => (
        <div key={k.y} className={`tick${k.zero ? " zero" : ""}`} style={{ top: k.y }}>
          <span>{k.label}</span>
        </div>
      ))}
      {children}
      <div className="foam" style={{ top: zero }} aria-hidden="true">
        <svg viewBox="0 0 2400 34" preserveAspectRatio="none">
          <path d={`${SWELL}V34H0z`} fill="var(--foam)" />
        </svg>
      </div>
      {over}
    </section>
  );
}

/** Real money is a solid bead, simulated fills a hollow one; a loss turns either coral. */
export function Bead({ paper, down, size }: { paper?: boolean; down?: boolean; size: number }) {
  return (
    <span
      className={`bead${paper ? " hollow" : ""}${down ? " down" : ""}`}
      style={{ width: size, height: size, "--halo": `${Math.round(size / 4)}px` } as CSSProperties}
    />
  );
}

// A bead placed in a sea at a share of its width and a height in pixels. It
// bobs while its bot runs; `alarm` rings around a bot that stopped when it
// should be running.
export function Buoy({
  x,
  y,
  size,
  paper,
  down,
  bob,
  alarm,
  delay = 0,
}: {
  x: number;
  y: number;
  size: number;
  paper?: boolean;
  down?: boolean;
  bob?: boolean;
  alarm?: boolean;
  delay?: number;
}) {
  return (
    <div className="buoy" style={{ left: `${x * 100}%`, top: y }} aria-hidden="true">
      <div className={bob ? "bob" : undefined} style={{ animationDelay: `${-delay}s` }}>
        {alarm && <span className="ring" style={{ width: size, height: size }} />}
        <Bead paper={paper} down={down} size={size} />
      </div>
    </div>
  );
}

export type ChainLink = { name: string; note?: ReactNode; size: number; solid: boolean; now?: boolean };

// Beads on the surface joined by arcs, left to right: what is linked to what,
// or how far a form has come. An arc is solid when both its ends are.
export function Chain({ links, zero, height, rise }: { links: ChainLink[]; zero: number; height: number; rise: number }) {
  const at = (i: number) => (i + 0.5) / links.length;
  return (
    <div className="chain">
      <svg viewBox={`0 0 1000 ${height}`} preserveAspectRatio="none" aria-hidden="true">
        {links.slice(1).map((l, i) => (
          <path
            key={l.name}
            className={links[i]!.solid && l.solid ? "arc" : "arc open"}
            d={`M${at(i) * 1000} ${zero}Q${(at(i) + at(i + 1)) * 500} ${zero - rise} ${at(i + 1) * 1000} ${zero}`}
          />
        ))}
      </svg>
      {links.map((l, i) => (
        <div key={l.name}>
          <Buoy x={at(i)} y={zero} size={l.size} paper={!l.solid} bob={l.solid} alarm={false} delay={i * 1.1} />
          <div
            className={`chain-name${l.now ? " now" : ""}`}
            style={{ left: `${(i / links.length) * 100}%`, width: `${100 / links.length}%`, top: zero + 38 }}
          >
            <b>{l.name}</b>
            {l.note && <span>{l.note}</span>}
          </div>
        </div>
      ))}
    </div>
  );
}

export type Option<T> = { v: T; label: string };

/** A row of exclusive choices. */
export function Seg<T extends string | number>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: Option<T>[];
  value: T;
  onChange: (v: T) => void;
}) {
  return (
    <div className="seg frost" role="group" aria-label={label}>
      {options.map((o) => (
        <button key={o.v} type="button" aria-pressed={o.v === value} onClick={() => onChange(o.v)}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function RangeSeg({ value, onChange }: { value: number; onChange: (i: number) => void }) {
  const t = useT();
  return (
    <Seg
      label={t.common.sea.period}
      options={RANGES.map((r, i) => ({ v: i, label: r.days == null ? r.k : t.common.sea.days(r.days) }))}
      value={value}
      onChange={onChange}
    />
  );
}

export function ReplayButton({ replay, days }: { replay: Replay; days: number }) {
  const t = useT();
  return (
    <button type="button" className="pillbtn frost" onClick={replay.toggle}>
      <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
        <path d={replay.playing ? "M3 3h10v10H3z" : "M4 2l10 6-10 6z"} />
      </svg>
      {replay.playing ? t.common.sea.stopReplay : t.common.sea.replay(days)}
    </button>
  );
}

/** The transparent sheet over a picture that takes the pointer's reading. */
export function Reader({ scrub }: { scrub: Scrub }) {
  return <div className="reader" {...scrub.handlers} />;
}

export type Fact = { k: string; v: ReactNode; note?: ReactNode };

/** Figures in a row, each under its name. */
export function Facts({ items }: { items: Fact[] }) {
  return (
    <dl className="facts">
      {items.map((it) => (
        <div key={it.k}>
          <dt>{it.k}</dt>
          <dd>
            {it.v}
            {it.note && <span className="hint">{it.note}</span>}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/** The way back from a page to the list it belongs to. */
export function BackLink({ to, label }: { to: string; label: string }) {
  return (
    <Link className="backlink" to={to} aria-label={label} title={label}>
      <svg width="22" height="22" viewBox="0 0 22 22" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
        <path d="M13.5 4l-7 7 7 7" />
      </svg>
    </Link>
  );
}

// A row's trend: the curve over its own surface, `span` stretched to the row's width.
export function Trace({ pts, span, paper }: { pts: Pt[]; span: Span; paper?: boolean }) {
  if (pts.length < 2) return <span className="muted">—</span>;
  const x = xOf(span);
  const y = yOf(
    rangeOf(
      pts.map((p) => p.v),
      0.5,
    ),
    3,
    45,
  );
  const down = pts[pts.length - 1]!.v < 0;
  return (
    <svg className="trace" viewBox={`0 0 ${VIEW_W} 48`} preserveAspectRatio="none" aria-hidden="true">
      <path d={pool(pts, x, y, "up")} className="pool" />
      <path d={pool(pts, x, y, "down")} className="pool down" />
      <path d={`M0 ${y(0).toFixed(1)}H${VIEW_W}`} className="base" />
      <path d={trail(pts, x, y)} className={`line${paper ? " paper" : ""}${down ? " down" : ""}`} />
    </svg>
  );
}
