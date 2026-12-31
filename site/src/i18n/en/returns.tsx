// The return-curve page, plus every word the return chart shows: captions,
// empty states, the pointed day's figures and axis dates.
export const returns = {
  title: "Return Curves",
  lead: "Time-weighted return and realized PnL of your bots, updated within minutes of a real bot's trades and daily for a paper bot. Balances stay off the page.",
  noBots: "You have no bots yet.",
  noData: "No return data for this bot yet — it appears once the bot has traded.",
  botLabel: "Bot",
  loadingBots: "bots",
  tile: {
    return: (range: string) => `Return, ${range}`,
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
    total: "Total",
  },
  // Under the big figure: the whole window, or the day the pointer reads.
  windowPnl: (range: string) => `Net PnL, ${range}`,
  dayPnl: (day: string) => `${day}, net PnL of the day`,
  windowReturn: (range: string) => `Return, ${range}`,
  dayReturn: (day: string) => `${day}, return of the day`,
  cumulative: "Cumulative return",
  highest: (ret: string) => `Highest ${ret}`,
  lowest: (ret: string) => `Lowest ${ret}`,
  legend: {
    configSwitch: "Config switch",
    periods: "The strip shows which config ran when. Its days count its whole run, from when it was chosen until it was replaced or now, whatever period is shown.",
  },
  chart: {
    aria: "return curve",
    upTo: (day: string) => `Up to ${day}`,
    dayRow: "That day",
    pnlRow: "Day's net PnL",
    periodTitle: (template: string, from: string, to: string) => `${template} · ${from} → ${to}`,
    axisDate: (month: string, day: number) => `${month} ${day}`,
    caption: (c: { exchange: string; days: number; resetAt: string | null; updatedAt: string }) =>
      [
        c.exchange,
        `${c.days} ${c.days === 1 ? "day" : "days"} shown`,
        "time-weighted, deposit-adjusted",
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
      wipedOutHint: "The capital was lost earlier in this bot's history.",
    },
  },
};
