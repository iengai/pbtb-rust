import { type PointerEvent, useCallback, useEffect, useRef, useState } from "react";

const calm = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

const ENTER_MS = 1300;
const REPLAY_MS = 9000;

export type Replay = {
  /** How much of the period is drawn, 0 to 1. */
  f: number;
  /** A replay the reader asked for is running. */
  playing: boolean;
  /** Starts the replay, or ends the one running. */
  toggle: () => void;
};

// The progress a picture is drawn at. It runs in quickly whenever `key`
// changes, and slowly when the reader asks for the replay. An empty key is a
// picture whose data is not in yet. A reader who prefers reduced motion gets
// the whole picture at once; a replay is their own request and still runs.
export function useReplay(key: string): Replay {
  const [f, setF] = useState(() => (calm() ? 1 : 0));
  const [playing, setPlaying] = useState(false);
  const stop = useRef<() => void>(() => {});

  const run = useCallback((ms: number, replay: boolean) => {
    stop.current();
    let start = 0;
    let frame = 0;
    const end = () => {
      cancelAnimationFrame(frame);
      clearTimeout(guard);
    };
    const finish = () => {
      end();
      setF(1);
      setPlaying(false);
    };
    const step = (now: number) => {
      start ||= now;
      const k = Math.min(1, (now - start) / ms);
      if (k === 1) return finish();
      setF(replay ? k : 1 - (1 - k) ** 3);
      frame = requestAnimationFrame(step);
    };
    // A background tab gets no animation frames: the picture is completed by
    // the clock, so a reader coming back never finds it half drawn.
    const guard = setTimeout(finish, ms + 1500);
    stop.current = end;
    setF(0);
    setPlaying(replay);
    frame = requestAnimationFrame(step);
  }, []);

  useEffect(() => {
    if (!key) return;
    if (calm()) {
      setF(1);
      return;
    }
    run(ENTER_MS, false);
    return () => stop.current();
  }, [key, run]);

  const toggle = useCallback(() => {
    if (!playing) return run(REPLAY_MS, true);
    stop.current();
    setF(1);
    setPlaying(false);
  }, [playing, run]);

  return { f, playing, toggle };
}

export type Scrub = {
  /** Where the pointer reads the picture, 0 to 1 from left to right; null when it does not. */
  at: number | null;
  handlers: {
    onPointerMove: (e: PointerEvent<HTMLElement>) => void;
    onPointerDown: (e: PointerEvent<HTMLElement>) => void;
    onPointerLeave: (e: PointerEvent<HTMLElement>) => void;
    onPointerCancel: () => void;
  };
};

// Reading a picture with the pointer. A touch reads the same way: a tap or a
// sideways drag moves the reading, which stays after the finger lifts until a
// press elsewhere.
export function useScrub(): Scrub {
  const [at, setAt] = useState<number | null>(null);
  const area = useRef<HTMLElement | null>(null);
  const reading = at != null;
  useEffect(() => {
    if (!reading) return;
    const outside = (e: globalThis.PointerEvent) => {
      if (!area.current?.contains(e.target as Node)) setAt(null);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [reading]);
  const move = (e: PointerEvent<HTMLElement>) => {
    area.current = e.currentTarget;
    const box = e.currentTarget.getBoundingClientRect();
    setAt(Math.min(1, Math.max(0, (e.clientX - box.left) / box.width)));
  };
  return {
    at,
    handlers: {
      onPointerMove: move,
      onPointerDown: move,
      onPointerLeave: (e) => e.pointerType === "mouse" && setAt(null),
      onPointerCancel: () => setAt(null),
    },
  };
}
