import { useEffect, useState } from "react";

const STREAM = "wss://stream.bybit.com/v5/public/linear";
// Bybit drops a connection that has been silent for a while; it asks for a ping every 20 s.
const PING_MS = 20_000;
// No tick for this long on a stream that ticks many times a second means the connection is dead.
const SILENT_MS = 15_000;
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
    let lastTick = 0;
    let fresh = false;

    const connect = () => {
      const ws = new WebSocket(STREAM);
      socket = ws;
      lastTick = Date.now();
      ws.onopen = () => {
        // One request each: Bybit refuses a whole request over one symbol it does not list.
        for (const s of wanted) ws.send(JSON.stringify({ op: "subscribe", args: [`tickers.${s}`] }));
      };
      ws.onmessage = (e: MessageEvent<string>) => {
        const m = JSON.parse(e.data) as { data?: { symbol?: string; markPrice?: string } };
        if (!m.data?.symbol) return;
        lastTick = Date.now();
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
      if (!ws || Date.now() - lastTick < SILENT_MS) return;
      // `close` on a dead connection can take minutes to report back, so it is not waited for.
      ws.onclose = null;
      ws.close();
      setState((s) => ({ ...s, live: false }));
      connect();
    }, SILENT_MS / 3);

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
