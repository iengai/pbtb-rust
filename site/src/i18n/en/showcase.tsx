// The public showcase: the operator's bots without a sign-in, and the live
// runs a config page shows under its backtest.
export const showcase = {
  title: "Showcase",
  lead: "Real accounts of the operator's own bots. A return is what was made in the chosen range, open positions included, over the equity at its start and what was paid in since. Percentages only, no amounts.",
  leading: (name: string, ret: string) => `${name} leads at ${ret}`,
  peakAndDrop: (peak: string, drop: string) => `peak ${peak}, max drawdown ${drop}`,
  oneScale: "Every curve is on the same scale, so heights compare directly.",
  details: "Details",
  disclaimer: "Live results of real accounts. Past performance is not future returns.",
  nothing: "Nothing public yet.",
  notFound: "No such public bot.",
  loading: "showcase",
  loadingBot: "bot",
  onExchange: (exchange: string) => `View on ${exchange}`,
  updated: (at: string) => `as of ${at} UTC`,
  // The operator's switchboard: which of their own bots the public page shows.
  manage: {
    cta: "Manage",
    title: "Choose which bots are public",
    lead: "Only you see this. Hiding a bot keeps its exchange link.",
    operatorOnly: "The showcase is managed from the operator's account.",
    loading: "bots",
    link: "exchange link",
    noLink: "no exchange link",
    toggle: (name: string) => `Show ${name} publicly`,
    empty: "No bots yet.",
    note: "The public page follows a switch within about half a minute.",
    noCurveYet: (name: string) =>
      `${name} is set to public but has no curve yet; it appears after its first update, within a day.`,
  },
  runs: {
    title: "Live runs",
    lead: (max: number) =>
      `The showcase bots that ran this config, each with every span it ran it; the ${max} that ran it most recently when there are more. Tick a bot to draw its runs with the backtest.`,
    clearAll: "Untick all",
    ongoing: "ongoing",
    caption: (c: { cap: string; start: string; end: string; days: number; ret: string }) =>
      `capital ${c.cap} · ${c.start} → ${c.end} · ${c.days} days · ${c.ret}`,
  },
};
