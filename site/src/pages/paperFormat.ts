/** How a paper account's figures are written, in its positions and its trades alike. */
export const fmtNum = (v: number) => Number(v.toPrecision(6)).toString();
export const fmtUsd = (v: number) => `${v < 0 ? "−" : ""}${Math.abs(v).toFixed(2)}`;
export const fmtPnl = (v: number) => `${v > 0 ? "+" : ""}${fmtUsd(v)}`;
/** Funding, whose single settlements are often under a cent. */
export const fmtFunding = (v: number) => `${v > 0 ? "+" : v < 0 ? "−" : ""}${Math.abs(v).toFixed(4)}`;
export const pnlTone = (v: number | null) => (v ? (v > 0 ? " buy" : " sell") : "");
export const coinOf = (symbol: string) => symbol.split(/[/:]/)[0]!.replace(/USDT$/, "");
