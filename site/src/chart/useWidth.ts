import { useEffect, useLayoutEffect, useState } from "react";
import { DEFAULT_WIDTH, NARROW_QUERY } from "./frame";

/** Whether the viewport is at the stylesheet's phone breakpoint, kept current. */
export function useNarrow(): boolean {
  const [narrow, setNarrow] = useState(() => window.matchMedia(NARROW_QUERY).matches);
  useEffect(() => {
    const mq = window.matchMedia(NARROW_QUERY);
    const on = () => setNarrow(mq.matches);
    mq.addEventListener("change", on);
    return () => mq.removeEventListener("change", on);
  }, []);
  return narrow;
}

// The width of the element the returned callback ref is attached to, kept
// current as it resizes, and whether the viewport is at the phone breakpoint.
// A callback ref, because a chart's box mounts only once its data has arrived;
// measured before paint, so the first frame a reader sees is already drawn at
// the real width.
export function useWidth(): [(el: Element | null) => void, number, boolean] {
  const [el, setEl] = useState<Element | null>(null);
  const [width, setWidth] = useState(DEFAULT_WIDTH);
  const narrow = useNarrow();
  useLayoutEffect(() => {
    if (!el) return;
    const initial = el.getBoundingClientRect().width;
    if (initial) setWidth(Math.round(initial));
    const ro = new ResizeObserver((entries) => {
      const w = entries[0]?.contentRect.width;
      if (w) setWidth(Math.round(w));
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [el]);
  return [setEl, width, narrow];
}

const ROOM_BELOW = 26;

// Where a sea's drawing may start: under the headline and controls laid over
// it, whose height varies with the language, the names in them and how the
// controls wrap, and no higher than `least`. The ref goes on the `.over` box.
export function useRoom(least: number): [(el: HTMLElement | null) => void, number] {
  const [el, setEl] = useState<HTMLElement | null>(null);
  const [end, setEnd] = useState(0);
  useLayoutEffect(() => {
    if (!el) return;
    const measure = () => setEnd(el.offsetTop + el.offsetHeight);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [el]);
  return [setEl, Math.max(least, end + ROOM_BELOW)];
}
