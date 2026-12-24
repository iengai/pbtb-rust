import { useEffect, useState } from "react";

const STREAM = "wss://stream.bybit.com/v5/public/linear";
// Bybit drops a connection that has been silent for a while; it asks for a ping every 20 s.
const PING_MS = 20_000;
// Longer than a ping's round trip, so a connection this silent is dead, not just without ticks.
const SILENT_MS = 45_000;
// Held symbols tick many times a second; prices older than this are not called live.
const STALE_MS = 10_000;
const WATCH_MS = 5_000;
const RETRY_MS = 3_000;
// Ticks arrive far faster than a reader can follow; the page takes the latest this often.
const SHOW_MS = 500;

export type MarkPrices = {
  /** Mark price by Bybit symbol; the last one known while the stream reconnects. */
  marks: Record<string, number>;
  live: boolean;
};

/** Live mark prices of Bybit's USDT perpetuals from its public stream, straight to the browser: no key, no API of ours. */
export function useMarkPrices(symbols: string[]): MarkPrices {
  const [state, setState] = useState<MarkPrices>({ marks: {}, live: false });
  const key = [...new Set(symbols)].sort().join(",");

  useEffect(() => {
    if (!key) return;
    const wanted = key.split(",");
    const latest: Record<string, number> = {};
    let socket: WebSocket | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let lastMessage = 0;
    let lastTick = 0;
    let fresh = false;
    // A symbol no longer held keeps no price to come back to.
    setState((s) => ({ marks: Object.fromEntries(Object.entries(s.marks).filter(([k]) => wanted.includes(k))), live: false }));

    const connect = () => {
      const ws = new WebSocket(STREAM);
      socket = ws;
      lastMessage = Date.now();
      ws.onopen = () => {
        // One request each: Bybit refuses a whole request over one symbol it does not list.
        for (const s of wanted) ws.send(JSON.stringify({ op: "subscribe", args: [`tickers.${s}`] }));
      };
      ws.onmessage = (e: MessageEvent<string>) => {
        lastMessage = Date.now();
        const m = JSON.parse(e.data) as { data?: { symbol?: string; markPrice?: string } };
        if (!m.data?.symbol) return;
        lastTick = lastMessage;
        // A delta carries only the fields that changed.
        const mark = Number(m.data.markPrice);
        if (mark > 0) {
          latest[m.data.symbol] = mark;
          fresh = true;
        }
      };
      ws.onclose = () => {
        if (socket !== ws) return;
        socket = null;
        setState((s) => ({ ...s, live: false }));
        retry = setTimeout(connect, RETRY_MS);
      };
    };
    connect();

    const show = setInterval(() => {
      if (!fresh) return;
      fresh = false;
      setState((s) => ({ marks: { ...s.marks, ...latest }, live: socket != null }));
    }, SHOW_MS);
    const ping = setInterval(() => {
      if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ op: "ping" }));
    }, PING_MS);
    const watch = setInterval(() => {
      const ws = socket;
      if (!ws) return;
      if (Date.now() - lastTick > STALE_MS) setState((s) => (s.live ? { ...s, live: false } : s));
      if (Date.now() - lastMessage < SILENT_MS) return;
      // `close` on a dead connection can take minutes to report back, so it is not waited for.
      ws.onclose = null;
      ws.close();
      connect();
    }, WATCH_MS);

    return () => {
      const ws = socket;
      socket = null;
      ws?.close();
      clearTimeout(retry);
      clearInterval(show);
      clearInterval(ping);
      clearInterval(watch);
    };
  }, [key]);

  return state;
}
