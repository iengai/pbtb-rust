import type { PaperFill } from "../api/types";

const HEADER = [
  "time_utc",
  "ts_ms",
  "symbol",
  "side",
  "position_side",
  "qty",
  "price",
  "fee",
  "pnl",
  "reason",
  "maker",
  "source",
  "funding_rate",
];

// A field with a comma, a quote or a line break is quoted, its quotes doubled (RFC 4180).
function cell(v: string | number | boolean | null): string {
  if (v === null) return "";
  const s = String(v);
  return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

/** The fills as CSV, oldest first, times in UTC so a spreadsheet reads them the same anywhere. */
export function paperFillsCsv(fills: PaperFill[]): string {
  const rows = fills.map((f) =>
    [
      new Date(f.ts_ms).toISOString(),
      f.ts_ms,
      f.symbol,
      f.side,
      f.position_side,
      f.qty,
      f.price,
      f.fee,
      f.pnl,
      f.reason,
      f.maker,
      f.source,
      f.funding_rate ?? null,
    ]
      .map(cell)
      .join(","),
  );
  return [HEADER.join(","), ...rows].join("\r\n") + "\r\n";
}
