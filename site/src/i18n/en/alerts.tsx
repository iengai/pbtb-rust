export const alerts = {
  label: "Alerts",
  confirm: "Got it",
  decided: "I have decided",
  confirming: "Confirming…",
  // Days are UTC, as the exchange closes them.
  firstTitle: "BTC closed above its 200-day average",
  first: (since: string, days: number) =>
    `${days === 1 ? `It closed above on ${since}` : `It has closed above for ${days} days in a row, since ${since}`}. Nothing to do yet: this comes back at 14 days in a row, when it is time to decide about the bots that short.`,
  reviewTitle: (days: number) => `BTC has closed above its 200-day average ${days} days in a row: decide about the bots that short`,
  reviewEndedTitle: (days: number) => `BTC closed above its 200-day average ${days} days in a row, and has dropped back below: decide about the bots that short`,
  review: (since: string) =>
    `By your own rule, this is when to choose for every bot that shorts, the ones on real money first: stop opening positions, trade smaller, or carry on. Shorts lose when altcoins keep rising together; closing above the average does not always lead to that. No bot changes by itself. Counted from ${since}.`,
  figures: (close: string, average: string) => `Last close ${close}, average ${average}.`,
  missedTitle: "The daily BTC check has not run",
  missed: (lastDay: string | null) =>
    `${lastDay ? `The last day checked is ${lastDay}.` : "No check has been stored."} Until it runs again, no BTC alert does not mean that all is well. This goes away once the check is back.`,
  downTitle: (name: string, paper: boolean) => `${name} has stopped${paper ? " (paper)" : ""}`,
  down: (ago: string) => `It is switched on, but its task ended ${ago} and nothing will start it again by itself.`,
  openBot: "Open the bot",
  unavailable: "Alerts could not be loaded, so there may be some you do not see here.",
};
