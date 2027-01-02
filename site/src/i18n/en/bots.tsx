import type { ReactNode } from "react";
import type { Release, Sizing, SqueezeGuard } from "../../data/rules";

const trim = (v: number) => String(+v.toFixed(3));
const pct = (v: number) => `${trim(v * 100)}%`;
const span = (s: number) => (s >= 60 && s % 60 === 0 ? `${s / 60} min` : `${s} s`);
const steps = (step: number, parts: number) =>
  parts <= 6 ? `${Array.from({ length: parts }, (_, i) => trim(step * (i + 1) * 100)).join("/")}%` : `every ${pct(step)}, ${parts} times`;
const size = (s: Sizing | null, balance: string, equity: string) =>
  s?.balance_fraction != null
    ? `${pct(s.balance_fraction)} ${balance}`
    : s?.equity_fraction != null
      ? `${pct(s.equity_fraction)} ${equity}`
      : s?.quote != null
        ? `${trim(s.quote)} USDT`
        : "—";

// The bots area: the listing, one bot's detail with all of its dialogs, and the
// three-step add flow. Bot names, ids, template names, coin symbols, exchange
// ids and runtime labels are data, not copy, so they are not in here.

// A setting no checklist line has words for, by its path in the config: its name, and how its value reads.
const SETTINGS: Record<string, [name: string, unit: string]> = {
  "strategy.ladder.initial": ["First order", "size"],
  "strategy.ladder.repeat.distance": ["Distance between adds", "pct"],
  "strategy.ladder.repeat.qty_mult": ["Each add times", "x"],
  "strategy.ladder.repeat.from": ["Distance counted from", ""],
  "strategy.ladder.max_legs": ["Orders at most", "n"],
  "strategy.exit.take_profit": ["Take-profit", "pct"],
  "strategy.exit.stop_loss": ["Stop-loss", "pct"],
  "strategy.exit.max_hold_hours": ["Time limit", "h"],
  "strategy.exit.timed": ["Timed exits", ""],
  "strategy.risk.max_positions": ["Positions at most", "n"],
  "strategy.risk.max_total_exposure": ["Total exposure cap", "x"],
  "strategy.risk.max_symbol_exposure": ["Exposure cap per coin", "x"],
  "strategy.risk.max_symbol_loss": ["Loss limit per coin", "pct"],
  "strategy.universe.include": ["Coin list", "list"],
  "strategy.universe.exclude": ["Excluded coins", "list"],
  "strategy.entry.cadence_minutes": ["Minutes between entry checks", "min"],
  "strategy.entry.pullback": ["Pullback before opening", "pct"],
  "paper.warmup_hours": ["History a paper bot reads at its start", "h"],
};
const settingValue = (path: string, v: unknown): string => {
  const unit = SETTINGS[path]?.[1];
  if (unit === "size") return size(v as Sizing, "of the balance", "of the equity");
  if (unit === "list" && Array.isArray(v)) return v.join(", ");
  if (typeof v !== "number") return typeof v === "string" ? v : JSON.stringify(v);
  if (unit === "pct") return pct(v);
  if (unit === "h") return `${trim(v)} h`;
  if (unit === "min") return `${trim(v)} min`;
  return unit === "x" ? `${trim(v)}x` : String(v);
};

export const bots = {
  long: "Long",
  short: "Short",
  continueLabel: "Continue",
  liveBadge: "Live",
  paperBadge: "Paper",

  // --- Bots: the listing ---
  list: {
    configDays: (days: number) => `Running for ${days} ${days === 1 ? "day" : "days"}`,
    title: "Bots",
    // The headline: a bot that stopped while it should be running, else the
    // best performer. `ret` arrives signed.
    sick: (name: string, ret: string | null, down: boolean) =>
      ret ? `${name} has stopped, ${down ? "sunk at" : "resting at"} ${ret}` : `${name} has stopped`,
    leading: (name: string, ret: string) => `${name} leads at ${ret}`,
    summary: (running: number, total: number) => `${running} of ${total} running`,
    best: (name: string, ret: string) => `${name} is highest at ${ret}`,
    legend: "Solid is live, hollow is paper.",
    goTo: (name: string) => `See ${name}`,
    start: "Start",
    showOff: (n: number) => `Show ${n} switched off`,
    hideOff: "Hide switched off",
    kindLabel: "Filter",
    kinds: { all: "All", live: "Live", paper: "Paper" },
    chart: (range: string) => `Returns, ${range}`,
    groups: {
      live: { title: "Live", note: "Real money" },
      paper: { title: "Paper", note: "Simulated fills, no money moves" },
    },
    loadingWhat: "bots",
    addBot: "Add bot",
    th: {
      bot: "Bot",
      exposure: "Max exposure",
      trend: "Trend",
      ret: "Return",
      open: "Open PnL (USDT)",
      status: "Status",
      config: "Config",
      runtime: "Engine",
    },
    openPnl: {
      label: "Open",
      flat: "No position",
      realized: "Realized net",
      from: (day: string) => `since ${day}`,
      stale: (time: string) => `Positions as of ${time}`,
      prices: "Live prices",
      connecting: "Connecting to prices…",
      failed: "Open PnL can't be read right now; it retries by itself",
      read: (time: string) => `Live positions read at ${time}, about every 5 minutes`,
      returns: (time: string) => `Returns update after new trades and once a UTC day has closed, last at ${time}`,
    },
    noCap: "No cap set",
    implied: "est.",
    impliedCap: "The config sets no total cap. This is every position open with every add filled.",
    empty: "No bots yet. Add one to get started.",
    note:
      "“Down, should be on” is a bot you asked to run that has stopped. It comes back by itself after an " +
      "out-of-memory stop or a Restart; after anything else, start it. Returns are time-weighted, with deposits and open PnL left out; a real account's is what it made in the chosen range, open PnL included, over its equity at the start of the range and what was paid in during it, money taken out not subtracted. It reaches back no further than the switch to its present config, the re-funding of an emptied account where that came later or up to 30 days before, or, with neither, the day it was added. Its curve is worked out the same way. " +
      "Open PnL is priced at Bybit's live mark price, before closing fees, its percentage against the account's balance; “—” means no positions read yet, and Hyperliquid accounts are not supported. " +
      "Realized net is after fees and funding: a real bot's since the earliest day its return reaches back to, a paper bot's since its account opened. " +
      "Max exposure is the most the config lets a side's positions add up to, as a multiple of the account's funds; " +
      "“est.” is worked out from the first order, the adds and the number of positions, because the config sets no total cap.",
  },

  // --- What a spike strategy opens, skips and closes by; the numbers are the config's ---
  rules: {
    strategy: { long: "Buys sudden jumps", short: "Shorts sudden jumps" },
    filters: (strategy: string) => `Filters: ${strategy}`,
    settings: "Opening, closing and size",
    used: "used",
    unused: "not used",
    yes: "yes",
    setting: (path: string) => SETTINGS[path]?.[0] ?? path.replace(/^strategy\./, ""),
    settingValue,
    sign: { added: "+", changed: "±", removed: "−" },
    unlike: "unlike most of its siblings",
    against: (names: string[]) => `Compared with the switched-on bots of the same strategy: ${names.join(", ")}.`,
    isParent: "This is the parent template",
    fromParent: (parent: string) => `Differs from the parent “${parent}” in:`,
    fromLast: (parent: string) => `An earlier parent; differs from the present one, “${parent}”, in:`,
    identical: (parent: string) => `Same as the parent “${parent}”`,
    sameAsParent: (parent: string) => `Same filters, opening, closing and size as the parent “${parent}”`,
    apart: (n: number) => `${n} lines apart from the parent`,
    edited: "not as its template has it",
    variable: (what: string) => `variable: ${what}`,
    added: "added",
    removed: (before: string) => `taken out, parent has ${before}`,
    wasOther: (before: string) => `changed, parent has ${before}`,
    noPeers: "No other switched-on bot runs this strategy.",
    names: {
      trigger: "Trigger",
      watch: "Price checks",
      onlyCoins: "Coin list",
      notCoins: "Excluded coins",
      maxLoss: "Loss limit per coin",
      maxTotal: "Total exposure cap",
      maxSymbol: "Exposure cap per coin",
      change24h: "24h change",
      belowAth: "Below the high",
      runup: "Run-up",
      circulating: "Circulating supply",
      turnover: "Turnover floor",
      squeeze: "Squeeze guard",
      release: "Opens once funding is back",
      oiRise4h: "4h open interest",
      copyOnly: "Copy-trading coins only",
      cryptoOnly: "Crypto only",
      cooldown: "Pause after a loss",
      takeProfit: "Take-profit",
      scaleOut: "Stepped take-profit",
      stop: "Stop-loss",
      hold: "Time limit",
      size: "Size",
    },
    text: {
      trigger: (v: { rise: number; window_seconds: number; delay_seconds: number }) =>
        `Up ${pct(v.rise)} within ${span(v.window_seconds)}${v.delay_seconds ? `, opens ${span(v.delay_seconds)} later` : ""}`,
      watch: (v: { check_seconds: number; minute_lows_above: number | null }) =>
        `Checks prices every ${span(v.check_seconds)}` +
        (v.minute_lows_above == null ? "" : `, and the minute lows of coins up ${pct(v.minute_lows_above)} or more`),
      onlyCoins: (v: string[]) => `Only ${v.join(", ")}`,
      notCoins: (v: string[]) => `Never ${v.join(", ")}`,
      maxLoss: (v: number) => `Closes a coin whose open loss passes ${pct(v)} of the equity`,
      maxTotal: (v: number) => `Total exposure at most ${trim(v)}x the equity`,
      maxSymbol: (v: number) => `Exposure per coin at most ${trim(v)}x the equity`,
      change24h: (v: number) => `24h change at least ${pct(v)}`,
      belowAth: (v: number) => `At least ${pct(v)} below the all-time high`,
      runup: (v: { days: number; limit: number }) => `Up less than ${pct(v.limit)} over ${v.days} days`,
      circulating: (v: { above: number; diluted: boolean }) =>
        `Circulating supply above ${pct(v.above)}${v.diluted ? " of the maximum" : ""}`,
      turnover: (v: number) => `Daily turnover at least ${v.toLocaleString("en-US")} USDT (14-day median)`,
      squeeze: (v: SqueezeGuard) =>
        `Squeeze guard: skips when ${pct(v.max_index_discount)} or more under the index` +
        (v.index === "snapshot" ? " of the same moment" : " of the minute before") +
        (v.min_oi_rise_30m == null ? "" : ` and open interest is up ${pct(v.min_oi_rise_30m)} in 30 minutes`),
      release: (v: Release) =>
        `What the squeeze guard held back opens once funding is at least ${pct(v.min_funding)}, within ${v.max_wait_hours} hours`,
      oiRise4h: (v: number) => `Skips when open interest is up ${pct(v)} or more over the last 4 hours`,
      copyOnly: "Copy-trading coins only",
      cryptoOnly: "Crypto only",
      cooldown: (v: number) => `No new position for ${v} hours after a loss on the coin`,
      takeProfit: (v: number) => `Takes profit at ${pct(v)}`,
      scaleOut: (v: { step: number; parts: number; readd: number | null; rest_all: boolean }) =>
        `Takes profit at ${steps(v.step, v.parts)}` +
        (v.readd == null ? "" : `, adds back at ${pct(v.readd)} against`) +
        (v.rest_all ? ", all orders placed at once" : ""),
      stop: (v: number) => `Stops out at ${pct(v)} against`,
      hold: (v: number) => `Holds at most ${v % 24 === 0 ? `${v / 24} days` : `${v} hours`}`,
      size: (v: { initial: Sizing | null; max_positions: number | null }) =>
        `${size(v.initial, "of the balance", "of the equity")} a position, at most ${v.max_positions ?? "—"}`,
      other: (field: string, value: string) => `${field}: ${value}`,
    },
    stages: "Live: a switched-on live bot uses it with the same figures. On trial: only paper bots do.",
    stage: { live: "live", trial: "on trial" },
  },

  // A real bot: its return on the money paid in.
  paidIn: {
    paid: (day: string, net: string) => `${net} USDT net paid in since ${day}`,
    overNet: "Return = PnL ÷ net paid in",
    overAll: (all: string, out: string) => `Return = PnL ÷ ${all} USDT, the net paid in plus the ${out} taken out`,
    lead: (paid: string, gain: string) => `${gain} on ${paid}, open PnL included`,
    leadRealized: (paid: string, gain: string) => `${gain} realized on ${paid}, open PnL not counted yet`,
    curve: (day: string) => `The curve is the return to date since ${day}, worked out as Bybit does; it ends at the figure above`,
    made: (range: string, gain: string) => `${gain} USDT in ${range}, open PnL included`,
    madeRealized: (range: string, gain: string) => `${gain} USDT in ${range}, what is open now not counted yet`,
    madeOn: (day: string, equity: string, paid: string | null) =>
      `on the ${equity} USDT it was worth at the close of ${day}${paid == null ? "" : ` and ${paid} paid in since`}`,
  },

  // The bots beside an open one, to switch between them.
  rail: {
    label: "Switch bot",
    returns: (range: string) => `Returns, ${range} · Open PnL (USDT)`,
    onPaidIn: "return on the money in it",
    resize: "Drag to change the width, double-click to reset",
    showOff: (n: number) => `${n} switched off`,
  },

  // The program that trades for the bot. Its internal names (image, task
  // definition, repository) mean nothing to the reader and stay off the page.
  engine: {
    own: (line: string) => `Our own engine ${line}`,
    passivbot: (version: string | null, build: string) => `passivbot${version ? ` ${version}` : ""} (${build})`,
    builds: { py: "Python", rs: "Rust" },
  },

  // A bot's state in one phrase: what was asked for and what the task last
  // reported, together.
  status: {
    running: "Running",
    starting: "Starting",
    stopping: "Stopping",
    alarm: "Down, should be on",
    leaving: "Running, won't restart",
    off: "Off",
    unknown: "Not started yet",
  },

  // --- BotDetail: header, chart, configuration and danger zone ---
  detail: {
    loadingWhat: "bot",
    startRequested: "Start requested. It will show Running shortly.",
    alreadyRunning: "The bot is already running.",
    alreadyStarting: "The bot is already starting.",
    engineLine: (runtime: string) => `Engine: ${runtime}`,
    alarm: "This bot should be running, but it has stopped.",
    taskObserved: (when: string) => `Last status change ${when}`,
    noTaskObserved: "Not started yet",
    stopBot: "Stop bot",
    restartBot: "Restart",
    runBot: "Run bot",
    maxDrawdownTile: (window: string) => `Max drawdown, ${window}`,
    netPnlTile: (window: string) => `Net PnL, ${window}`,
    leverage: "Leverage",
    configRan: "Running for",
    configRanValue: (days: number, since: string) => `${days} ${days === 1 ? "day" : "days"} (since ${since})`,
    configSwitches: "Config switches",
    monthly: "By month",
    monthlyNote: "Each month against the close before it.",
    noReturnData: "No return data for this bot yet.",
    noReturnDataHint: "It appears once the bot has traded.",
    template: "Template",
    tunedOn: "Backtested on",
    tunedOnValue: (source: string) => `${source} data`,
    strategy: "Strategy",
    strategyEntry: (name: string, side: string) => `${name} (${side})`,
    sides: "Sides",
    sidePillLong: (on: boolean) => `Long ${on ? "on" : "off"}`,
    sidePillShort: (on: boolean) => `Short ${on ? "on" : "off"}`,
    riskLevel: "Risk level",
    riskValue: (long: number, short: number) => `Long ${long.toFixed(2)} · Short ${short.toFixed(2)}`,
    coins: "Coins",
    noConfig: "No config yet. Choose one to make this bot runnable.",
    changeConfig: "Change config",
    runtime: "Runtime",
    configHint:
      "Changes apply on the bot's next start or Restart. Until then it keeps running on the old one.",
    deleteBot: "Delete bot and API key",
    deleteHint:
      "Deleting asks you to type the bot id. It removes the stored API key and config; it does not touch " +
      "the exchange account.",
  },

  // --- BotDetail: a paper bot's strategy onto a real account ---
  goLive: {
    open: "Move to live",
    title: (name: string) => `Move ${name} to a real account`,
    body:
      "Puts this bot's current config on a live bot. That bot stays switched off and trades nothing until you run " +
      "it. This paper bot is left as it is, so the two can be compared.",
    targetLabel: "Which live bot",
    newBot: "Create a new live bot",
    busyHint: "A bot that is running has to be stopped on its own page before it can be picked.",
    loading: "live bots",
    loadingConfig: "its current config",
    replaces: (name: string, config: string) =>
      `${name} now has the config “${config}”. It is replaced, with any changes made to it, and the console cannot ` +
      "undo that. The name, API key and return history stay.",
    replacesNothing: (name: string) => `${name} has no config yet. Its name and API key stay.`,
    leftovers:
      "Check on the exchange that the account has no open positions or orders. The new strategy may take over what " +
      "is left there, or refuse to start.",
    replace: (name: string) => `Replace ${name}'s config`,
    replaced: (name: string) =>
      `${name} has the paper bot's config and is switched off. Run it to start trading real money.`,
    nameLabel: "Live bot name",
    taken: (name: string) => `A bot called ${name} already exists. Pick another name.`,
    accountHint: "Use a sub-account with no open positions and no other bot on it.",
    leverageHint:
      "Decides how much margin the resting orders lock up, not how large the position gets. Too low and the last " +
      "adds are refused.",
    engineLimits:
      "On a real account the engine refuses to start a strategy with a hard stop loss, scanned adds, an entry band " +
      "or pullback, or no fixed coin list.",
    submit: "Create live bot",
    created: (name: string) => `${name} is created and switched off. Run it to start trading real money.`,
  },

  // --- BotDetail: a bot's account, tabs and open positions ---
  paperAccount: {
    tabs: { positions: "Positions", trades: "Trades", returns: "Returns", config: "Configuration" },
    loading: "open positions",
    live: "Live",
    connecting: "Connecting to prices…",
    paidIn: "Net paid in (USDT)",
    paidInSince: (day: string, moved: { all: string; out: string } | null) =>
      moved == null ? `since ${day}` : `since ${day}, ${moved.all} in, ${moved.out} out`,
    overPaidIn: (gain: string, pct: string | null) => `${gain} on net paid in${pct == null ? "" : ` (${pct})`}`,
    equity: "Equity (USDT)",
    balance: "Balance (USDT)",
    unrealized: "Unrealized PnL (USDT)",
    positionValue: "Position value (USDT)",
    timesEquity: (times: string) => `${times}x equity`,
    coin: "Coin",
    long: "Long",
    short: "Short",
    qty: "Qty",
    entry: "Avg entry",
    mark: "Mark price",
    value: "Value (USDT)",
    pnl: "Unrealized PnL",
    none: "No open positions.",
    noAccount: "No account saved yet. It shows here once the bot places its first order.",
    noRealAccount: "No account figures right now. A new account takes a few minutes to be read; Hyperliquid accounts are not supported yet.",
    readAt: (time: string) => `Read at ${time}`,
    readHint: (time: string) =>
      `The balance and positions are read from Bybit about every 5 minutes, last at ${time}. A fill since then shows after the next read.`,
    hint: "Priced at Bybit's live mark price, before closing fees. Percentages are against the entry value, without leverage. Press a coin for its chart.",
  },

  // --- BotDetail: one coin's candles ---
  coinChart: {
    title: (coin: string) => `${coin} chart`,
    loading: "chart",
    interval: "Candle length",
    intervals: { "1": "1m", "5": "5m", "15": "15m", "60": "1h", "240": "4h", D: "1D" },
    source: "Prices come through",
    local: "My network",
    server: "Server",
    fellBack: "Your network cannot reach Bybit, so the prices come through the server. Press My network to try it again.",
    absent: "Bybit lists no perpetual for this coin.",
    reload: "The console has been updated. Reload the page to see the chart.",
    close: "Close the chart",
    volume: "Vol",
    turnover: "Turnover",
    change24h: "24h change",
    range24h: "24h high / low",
    volume24h: "24h volume",
    markIndex: "Mark / index",
    bidAsk: "Bid / ask",
    openInterest: "Open interest",
    turnover24h: "24h turnover (USDT)",
    futures: "Futures",
    spot: "Spot",
    everywhere: "All exchanges",
    futuresFrom: (venues: string[]) => `All futures counts ${venues.join(", ")}.`,
    spotFrom: "All spot: data from CoinGecko.",
    funding: "Funding rate",
    every: (hours: number) => `every ${hours}h`,
    nextFunding: "Next settlement",
    fundingDue: "Expected funding (received is positive, USDT)",
    orders: "Open orders",
    order: "Order",
    price: "Price",
    away: "From price",
    wholePosition: "Whole position",
    noOrders: "No open orders on this coin.",
    ordersUnread: "The open orders have not been read yet.",
    readHint: (time: string) => `Position and orders as read at ${time}, about every 5 minutes.`,
  },

  // --- BotDetail: a real account's trades ---
  liveFills: {
    hint: (time: string) =>
      `This account's fills and funding on Bybit, refreshed about every 5 minutes, read up to ${time}. Press a coin for its chart and its trades alone, and again for all of them.`,
    hintUnread: "This account's fills and funding on Bybit, refreshed about every 5 minutes.",
    periodLabel: "Which trades",
    current: "Current config",
    currentFunds: "Current funds",
    whole: "Whole history",
    sinceFunding: (time: string) => `Counted from ${time}, the day the present funds arrived, across any config switches since.`,
    sinceSwitch: (time: string) => `Counted from the config switch at ${time}. Until the bot restarted, it still traded the earlier config.`,
    sinceAdded: (time: string) => `No config switch is recorded, so counted from ${time}, when the bot was added.`,
    wholeNote: (time: string) =>
      `Every trade of this account in the last two years, those of earlier configs and by hand included. The sums above count from ${time} alone.`,
    from: (time: string) => `since ${time}`,
    none: "No trades in the last two years.",
    noneSince: "No trades since then yet.",
    unread: "Nothing has been read from the exchange yet. A new account takes a few minutes; Hyperliquid accounts are not supported yet.",
  },

  // --- BotDetail: a paper bot's simulated trades ---
  paperFills: {
    hint: "Simulated fills and funding: they never reach the exchange, so this is the only record of them. Press a coin for its chart and its trades alone, and again for all of them.",
    loading: "trade history",
    none: "No trades yet.",
    trades: "Trades",
    fees: "Fees",
    funding: "Funding (received +)",
    realizedPnl: "Realized PnL",
    net: "Realized net",
    time: "Time (local)",
    coin: "Coin",
    side: "Side",
    kind: "Type",
    qty: "Qty",
    price: "Price",
    value: "Value (USDT)",
    fee: "Fee",
    pnl: "PnL",
    action: {
      openLong: "Open long",
      closeLong: "Close long",
      openShort: "Open short",
      closeShort: "Close short",
      buy: "Buy",
      sell: "Sell",
    },
    received: "Received",
    paid: "Paid",
    kinds: {
      first: "First entry",
      add: "Add",
      takeProfit: "Take profit",
      stopLoss: "Stop loss",
      trailing: "Trailing close",
      unstuck: "Unstuck",
      reduce: "Auto-reduce",
      panic: "Panic close",
      timed: "Time exit",
      signal: "Signal exit",
      risk: "Risk close",
      liquidation: "Liquidation",
      funding: "Funding",
      close: "Close",
      other: "Other",
    },
    more: "Show more",
    exportCsv: "Export CSV",
    exportFiltered: "Export filtered",
    allCoins: "All coins",
    allKinds: "All types",
    showFunding: "Show funding",
    onlyCoin: (coin: string) => `${coin} chart and trades`,
    clear: (filter: string) => `Clear the ${filter.toLowerCase()} filter`,
    noMatch: "Nothing matches the filters.",
    showing: (shown: number, total: number) => `Newest ${shown} of ${total}.`,
    matching: (sum: string) => `PnL of the filtered rows: ${sum} USDT, before fees.`,
    truncated: (kept: number) => `Only the newest ${kept} are listed and exported.`,
  },

  // --- BotDetail: stop confirmation ---
  stopModal: {
    title: "Stop this bot?",
    body:
      "The bot stops and is marked Off, so it is not restarted automatically. Open positions " +
      "stay on the exchange as they are.",
    stopped: "Stop requested.",
    notRunning: "The bot was not running; it is now Off.",
    alreadyStopping: "The bot is already stopping.",
  },

  // --- BotDetail: restart confirmation ---
  restartModal: {
    title: "Restart this bot?",
    body:
      "The bot stops and starts again with the current config; it is still meant to run. Open positions stay " +
      "on the exchange as they are.",
    restarting: "Restart requested. It stops, then shows Starting and Running.",
    started: "The bot was not running; it is starting now.",
  },

  // --- BotDetail: delete confirmation, typed against the bot id ---
  deleteModal: {
    body: (name: ReactNode) => (
      <>
        This removes <b>{name}</b>, its config and its stored exchange keys. It cannot be undone. Type the
        bot id to confirm:
      </>
    ),
    placeholder: "bot id",
  },

  // --- BotDetail: apply a template ---
  templateModal: {
    choose: "Choose a template…",
    currentSuffix: " (current)",
    levelSuffix: (level: number) => ` · VIP ${level}+`,
    warning: (name: ReactNode) => (
      <>
        Switching to <span className="mono">{name}</span> replaces the bot's strategy, sides, coins and risk
        settings with the template's. It applies on the next start or Restart.
      </>
    ),
    apply: (name: string) => `Apply ${name}`,
    applied: (name: string) => `Config ${name} applied; it takes effect on the next start or Restart.`,
  },

  // --- BotDetail: enable or disable one side ---
  sidesModal: {
    hint: "Enable or disable one side of the strategy. Applies on the next start or Restart.",
    saved: (long: boolean, short: boolean) =>
      `Sides set: long ${long ? "on" : "off"} · short ${short ? "on" : "off"}.`,
  },

  // --- BotDetail: the leader a paper bot replicates ---
  leader: {
    open: (exchange: string) => `Leader on ${exchange}`,
    title: "Leader's page",
    hint: (exchange: string) =>
      `Whose trading does this paper bot replicate? Give their ${exchange} copy-trading page and a button here opens it. ` +
      "Only you see it; clear the field to take the button away.",
    invalid: (exchange: string) => `Give an https link on ${exchange}'s site.`,
    saved: "Leader's page saved.",
    cleared: "Leader's page removed.",
  },

  // --- BotDetail: the Python or the Rust build of passivbot ---
  runtimeModal: {
    hint: "Which build runs the strategy. Applies on the next start or Restart.",
    saved: (runtime: string) => `Runtime set to ${runtime}.`,
  },

  // --- AddBot: name and exchange, key, secret ---
  add: {
    title: "Add bot",
    lead: "One bot per exchange account. The key is stored encrypted and never shown again.",
    steps: {
      name: "Name",
      apiKey: "Account",
      secret: "Secret",
    },
    nameLabel: "Bot name",
    exchangeLabel: "Exchange",
    exchangeHint: "Fixed for the bot's life: its configs and keys belong to one exchange.",
    egressFallback: "the egress address shown on the Account page",
    // What the two credentials are on each exchange.
    creds: {
      bybit: {
        keyLabel: "Bybit API key",
        keyPlaceholder: "Paste the API key",
        keyHint: (ip: ReactNode) => <>Read + trade permissions. IP whitelist: {ip}.</>,
        secretLabel: "API secret",
        secretPlaceholder: "Paste the API secret",
        secretHint: "Sent and stored encrypted, never shown again.",
      },
      hyperliquid: {
        keyLabel: "Account address",
        keyPlaceholder: "0x… (the wallet that holds the funds)",
        keyHint: (_ip: ReactNode) => <>The address of the account the bot trades for. Hyperliquid has no IP whitelist.</>,
        secretLabel: "API wallet private key",
        secretPlaceholder: "0x… (64 hex characters)",
        secretHint:
          "Create an API wallet on app.hyperliquid.xyz (More → API) and paste its key, never the account's own: an API wallet can trade but cannot withdraw. One wallet per bot. Sent and stored encrypted, never shown again.",
      },
    },
    replaceKey: "Replace the stored key",
    conflict: (name: string) => (
      <>
        <b>A bot named “{name}” already exists.</b> Continuing will replace its stored API key. Its config
        and history stay.
      </>
    ),
  },
};
