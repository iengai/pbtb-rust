import type { Lang } from "../i18n/locale";

/** How an account's figures are written, in its positions and its trades alike. */
export const fmtNum = (v: number) => Number(v.toPrecision(6)).toString();
export const fmtUsd = (v: number) => `${v < 0 ? "−" : ""}${Math.abs(v).toFixed(2)}`;
export const fmtPnl = (v: number) => `${v > 0 ? "+" : ""}${fmtUsd(v)}`;
/** Funding, whose single settlements are often under a cent. */
export const fmtFunding = (v: number) => `${v > 0 ? "+" : v < 0 ? "−" : ""}${Math.abs(v).toFixed(4)}`;
/** A large amount in its reader's own units: 1.23亿, 123.46M. */
export const fmtBig = (v: number, lang: Lang) =>
  new Intl.NumberFormat(lang === "zh" ? "zh-CN" : "en", { notation: "compact", maximumFractionDigits: 2 }).format(v);
export const pnlTone = (v: number | null) => (v ? (v > 0 ? " buy" : " sell") : "");
export const coinOf = (symbol: string) => symbol.split(/[/:]/)[0]!.replace(/USDT$/, "");

const two = (n: number) => String(n).padStart(2, "0");
/** Local time the way an exchange's trade list writes it, the year only on another year's trades. */
export function when(ms: number) {
  const d = new Date(ms);
  const year = d.getFullYear() === new Date().getFullYear() ? "" : `${d.getFullYear()}-`;
  return `${year}${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}
/** The same to the minute. */
export const whenMinute = (ms: number) => when(ms).slice(0, -3);
/** Its day alone. */
export const whenDay = (ms: number) => when(ms).split(" ")[0]!;

/** The collector reads real accounts every five minutes; three missed reads are a fault, not a delay. */
export const STALE_MS = 15 * 60_000;
