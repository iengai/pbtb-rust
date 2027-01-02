// Every word the return chart and the returns tab show: captions, figures' names,
// empty states, the pointed day's figures and axis dates.
export const returns = {
  lead: "A real bot's return is what it made in the chosen range, open positions included, over its equity at the start and what was paid in since; a paper bot's is time-weighted. A day's money is what was realized that day. Updated within minutes of a real bot's trades and daily for a paper bot.",
  tile: {
    return: (range: string) => `Return, ${range}`,
    returnSince: (day: string) => `Return since ${day}`,
    peak: "Peak",
    days: "Days",
    bestDay: "Best day",
    worstDay: "Worst day",
    totalPnl: "Net PnL, all time",
  },
  // The window a curve covers, named for what it measures.
  range: {
    sinceRefunding: "since re-funding",
    refundedOn: (day: string) => `re-funded ${day}`,
    resetOn: (day: string) => `reset ${day}`,
    sinceReset: (day: string) => `since the reset on ${day}`,
    dataFrom: (day: string) => `data from ${day}`,
    paidSince: (day: string) => `since ${day}`,
    countedFrom: (day: string) => `counted from ${day}`,
    total: "Total",
  },
  dailyPnl: "Realized PnL by day",
  dailyReturn: "Return by day",
  dayRead: (day: string, value: string) => `${day}: ${value}`,
  chart: {
    aria: "return curve",
    upTo: (day: string) => `Up to ${day}`,
    // A day's own result; the second where the open PnL at one of its ends is not on record.
    dayMade: (money: string, pct: string | null) => `that day ${money}${pct == null ? "" : ` (${pct})`}`,
    dayRealized: (money: string, _pct: string | null) => `realized that day ${money}, the open PnL at one of its closes not on record`,
    dayRow: "That day",
    pnlRow: "Day's net PnL",
    periodTitle: (template: string, from: string, to: string | null, days: number) =>
      `${template} · ${from} → ${to ?? "now"} · ran ${days} ${days === 1 ? "day" : "days"}`,
    axisDate: (month: string, day: number) => `${month} ${day}`,
    caption: (c: { exchange: string; days: number; resetAt: string | null; updatedAt: string; onPaidIn: boolean }) =>
      [
        c.exchange,
        `${c.days} ${c.days === 1 ? "day" : "days"} shown`,
        c.onPaidIn ? "PnL over the equity at the start and what was paid in since, open PnL included" : "time-weighted, deposit-adjusted",
        ...(c.resetAt ? [`index restarted ${c.resetAt}, when the wiped account was re-funded`] : []),
        `updated ${c.updatedAt} UTC`,
      ].join(" · "),
    empty: {
      noData: "Not enough data to plot yet.",
      refunded: (date: string) =>
        `The account was re-funded on ${date} — not enough data since then to plot.`,
      refundedHint: "Everything before that date was earned on capital that no longer exists.",
      wipedOut: (range: string) =>
        `Account was already at zero when this ${range} window opened — no return to compute.`,
      wipedOutHint: "Its money was lost or taken out before then.",
    },
  },
};
