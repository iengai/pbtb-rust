import type { Sizing } from "../../data/rules";
import { bots as en } from "../en/bots";

const trim = (v: number) => String(+v.toFixed(3));
const pct = (v: number) => `${trim(v * 100)}%`;
const span = (s: number) => (s >= 60 && s % 60 === 0 ? `${s / 60} 分钟` : `${s} 秒`);
const hours = (h: number) => (h % 24 === 0 ? `${h / 24} 天` : `${h} 小时`);
const usdt = (v: number) => (v >= 10_000 ? `${trim(v / 10_000)} 万` : trim(v));
const steps = (step: number, parts: number) =>
  parts <= 6 ? `${Array.from({ length: parts }, (_, i) => trim(step * (i + 1) * 100)).join("/")}%` : `每 ${pct(step)} 一档，共 ${parts} 档`;
const size = (s: Sizing | null, balance: string, equity: string) =>
  s?.balance_fraction != null
    ? `${balance}的 ${pct(s.balance_fraction)}`
    : s?.equity_fraction != null
      ? `${equity}的 ${pct(s.equity_fraction)}`
      : s?.quote != null
        ? ` ${trim(s.quote)} USDT`
        : "—";

// A setting no checklist line has words for, by its path in the config: its name, and how its value reads.
const SETTINGS: Record<string, [name: string, unit: string]> = {
  "strategy.ladder.initial": ["首单", "size"],
  "strategy.ladder.repeat.distance": ["加仓间距", "pct"],
  "strategy.ladder.repeat.qty_mult": ["每次加仓放大", "x"],
  "strategy.ladder.repeat.from": ["加仓间距从哪算", ""],
  "strategy.ladder.max_legs": ["最多开仓加补仓", "n"],
  "strategy.exit.take_profit": ["止盈", "pct"],
  "strategy.exit.stop_loss": ["止损", "pct"],
  "strategy.exit.max_hold_hours": ["持仓时限", "h"],
  "strategy.exit.timed": ["分段平仓", ""],
  "strategy.risk.max_positions": ["最多同时持仓", "n"],
  "strategy.risk.max_total_exposure": ["总敞口上限", "x"],
  "strategy.risk.max_symbol_exposure": ["单币敞口上限", "x"],
  "strategy.risk.max_symbol_loss": ["单币亏损上限", "pct"],
  "strategy.universe.include": ["币种名单", "list"],
  "strategy.universe.exclude": ["排除名单", "list"],
  "strategy.entry.cadence_minutes": ["开仓检查间隔", "min"],
  "strategy.entry.pullback": ["回落多少才开", "pct"],
  "paper.warmup_hours": ["虚拟盘启动时预读的行情", "h"],
};
const settingValue = (path: string, v: unknown): string => {
  const unit = SETTINGS[path]?.[1];
  if (unit === "size") return size(v as Sizing, "余额", "权益");
  if (unit === "list" && Array.isArray(v)) return v.join("、");
  if (typeof v !== "number") return typeof v === "string" ? v : JSON.stringify(v);
  if (unit === "pct") return pct(v);
  if (unit === "h") return hours(v);
  if (unit === "min") return `${trim(v)} 分钟`;
  return unit === "x" ? `${trim(v)} 倍` : String(v);
};

export const bots: typeof en = {
  long: "多",
  short: "空",
  continueLabel: "继续",
  liveBadge: "实盘",
  paperBadge: "虚拟盘",

  // --- Bots：列表页 ---
  list: {
    configDays: (days: number) => `已跑 ${days} 天`,
    title: "机器人",
    sick: (name, ret, down) => (ret ? `${name} 停了，${down ? "沉在" : "停在"} ${ret}` : `${name} 停了`),
    leading: (name, ret) => `${name} 领先，${ret}`,
    summary: (running, total) => `${total} 个里有 ${running} 个在跑`,
    best: (name, ret) => `${name} 最高，${ret}`,
    legend: "实心是实盘，空心是虚拟盘。",
    goTo: (name) => `去看 ${name}`,
    start: "启动",
    showOff: (n) => `已停用 ${n} 个，展开看看`,
    hideOff: "收起已停用的",
    kindLabel: "筛选",
    kinds: { all: "全部", live: "实盘", paper: "虚拟盘" },
    chart: (range) => `${range}收益率`,
    groups: {
      live: { title: "实盘", note: "用的是真钱" },
      paper: { title: "虚拟盘", note: "模拟成交，不动真钱" },
    },
    loadingWhat: "机器人列表",
    addBot: "添加机器人",
    th: {
      bot: "机器人",
      exposure: "最大敞口",
      trend: "走势",
      ret: "收益率",
      open: "浮动盈亏 (USDT)",
      status: "状态",
      config: "配置",
      runtime: "引擎",
    },
    openPnl: {
      label: "浮动",
      flat: "无持仓",
      realized: "已实现净利",
      from: (day: string) => `${day} 起`,
      stale: (time: string) => `持仓停在 ${time}`,
      prices: "实时价格",
      connecting: "正在连接行情…",
      failed: "浮动盈亏暂时读不到，会自动重试",
      read: (time: string) => `实盘持仓 ${time} 读取，约每 5 分钟一次`,
      returns: (time: string) => `收益率有新成交就更新，每天 UTC 收盘后也更新一次，最近一次 ${time}`,
    },
    noCap: "未设上限",
    implied: "推算",
    impliedCap: "配置没写总上限，这是所有仓位都开、每档加仓都成交时的大小。",
    empty: "还没有机器人，添加一个即可开始。",
    note:
      "“意外停了”是你让它跑、但它自己停下了的机器人。内存不足退出或重启后它会自己回来，其他情况请点启动。" +
      "收益率按时间加权，已剔除出入金，不含浮动盈亏；实盘是所选期间赚的钱（含浮动盈亏）除以期初权益加期间转入，期间转走的不减；最早只算到换成现在的配置那天；账户清空后重新入金、而且是在换之前 30 天内或换之后的，算到入金那天；没换过配置就算到添加机器人那天。图上的曲线用同一个算法。" +
      "浮动盈亏按 Bybit 实时标记价格计算，没有扣平仓手续费，百分比是相对账户余额；显示“—”的是还没读到持仓，Hyperliquid 账户暂不支持。" +
      "已实现净利扣掉了手续费和资金费：实盘从收益率最早能算到的那天算起，虚拟盘从开户算起。" +
      "最大敞口是配置允许单边持仓总价值达到账户资金的多少倍；" +
      "标“推算”的是配置没写总上限，按首单、加仓和持仓数算出的加满值。",
  },

  // --- 急涨策略的条件清单，数字都来自配置 ---
  rules: {
    strategy: { long: "急涨做多", short: "急涨做空" },
    filters: (strategy) => `门槛条件 · ${strategy}`,
    settings: "开仓、平仓和仓位",
    used: "用了",
    unused: "没用",
    yes: "是",
    setting: (path) => SETTINGS[path]?.[0] ?? path.replace(/^strategy\./, ""),
    settingValue,
    sign: { added: "＋", changed: "改", removed: "－" },
    unlike: "和多数同类不同",
    against: (names) => `对比的是同一策略里没停用的：${names.join("、")}。`,
    isParent: "这是母模板",
    fromParent: (parent) => `和母模板「${parent}」差在：`,
    fromLast: (parent) => `旧版母模板，和现在的母模板「${parent}」差在：`,
    identical: (parent) => `和母模板「${parent}」一致`,
    sameAsParent: (parent) => `门槛、开平仓和仓位都和母模板「${parent}」一样`,
    apart: (n) => `与母模板差 ${n} 条`,
    edited: "与模板不一致",
    variable: (what) => `变量条件：${what}`,
    added: "加上的",
    removed: (before) => `去掉了，母模板是 ${before}`,
    wasOther: (before) => `改了，母模板是 ${before}`,
    noPeers: "现在没有别的机器人在用这个策略。",
    names: {
      trigger: "触发条件",
      watch: "看盘频率",
      onlyCoins: "币种名单",
      notCoins: "排除名单",
      maxLoss: "单币亏损上限",
      maxTotal: "总敞口上限",
      maxSymbol: "单币敞口上限",
      change24h: "24h 涨跌",
      belowAth: "离历史高点",
      runup: "前期涨幅",
      circulating: "流通率",
      turnover: "成交额门槛",
      squeeze: "防逼空",
      release: "资金费恢复后补开",
      oiRise4h: "4 小时持仓量",
      copyOnly: "只开能带单的币",
      cryptoOnly: "只开加密货币",
      cooldown: "亏损后暂停",
      takeProfit: "止盈",
      scaleOut: "分批止盈",
      stop: "止损",
      hold: "持仓时限",
      size: "仓位设置",
    },
    text: {
      trigger: (v) =>
        `${span(v.window_seconds)}内涨 ${pct(v.rise)}${v.delay_seconds ? `，${span(v.delay_seconds)}后开` : ""}`,
      watch: (v) =>
        `每 ${span(v.check_seconds)}看一次价格` +
        (v.minute_lows_above == null ? "" : `，涨 ${pct(v.minute_lows_above)} 以上的币再核对分钟线低点`),
      onlyCoins: (v) => `只开这些币：${v.join("、")}`,
      notCoins: (v) => `不开这些币：${v.join("、")}`,
      maxLoss: (v) => `单币浮亏超过权益的 ${pct(v)} 就平掉`,
      maxTotal: (v) => `总敞口不超过权益的 ${trim(v)} 倍`,
      maxSymbol: (v) => `单币敞口不超过权益的 ${trim(v)} 倍`,
      change24h: (v) => `24h 涨跌 ≥ ${pct(v)}`,
      belowAth: (v) => `比历史高点低 ${pct(v)} 以上`,
      runup: (v) => `${v.days} 天涨幅 < ${pct(v.limit)}`,
      circulating: (v) => `流通率 > ${pct(v.above)}${v.diluted ? "（按最大供应量）" : ""}`,
      turnover: (v) => `日成交额 ≥ ${usdt(v)} U（14 天中位数）`,
      squeeze: (v) =>
        `防逼空：比${v.index === "snapshot" ? "同一时刻" : "前一分钟"}的指数低 ${pct(v.max_index_discount)} 以上` +
        (v.min_oi_rise_30m == null ? "" : `、且 30 分钟持仓量涨 ${pct(v.min_oi_rise_30m)} 以上`) +
        "就不开",
      release: (v) => `被防逼空拦下的，资金费率回到 ${pct(v.min_funding)} 以上再补开，最多等 ${hours(v.max_wait_hours)}`,
      oiRise4h: (v) => `开单前 4 小时持仓量涨 ${pct(v)} 以上不开`,
      copyOnly: "只开能带单的币",
      cryptoOnly: "只开加密货币",
      cooldown: (v) => `亏损平仓后 ${v} 小时内不再开这个币`,
      takeProfit: (v) => `止盈 ${pct(v)}`,
      scaleOut: (v) =>
        `止盈 ${steps(v.step, v.parts)}` +
        (v.readd == null ? "" : `，反向走 ${pct(v.readd)} 补回`) +
        (v.rest_all ? "，止盈单一次挂齐" : ""),
      stop: (v) => `止损 ${pct(v)}`,
      hold: (v) => `最多拿 ${hours(v)}`,
      size: (v) => `每单用${size(v.initial, "余额", "权益")}，最多 ${v.max_positions ?? "—"} 单`,
      other: (field, value) => `${field}：${value}`,
    },
    stages: "“实盘在用”：有实盘机器人在用这一条，数值也一样。“实验中”：只有虚拟盘在用。停用的机器人不算。",
    stage: { live: "实盘在用", trial: "实验中" },
  },

  // --- 实盘：按投入过的本金算的收益 ---
  paidIn: {
    paid: (day: string, net: string) => `${day}起净投入 ${net} USDT`,
    overNet: "收益率 = 盈亏 ÷ 净投入",
    overAll: (all: string, out: string) => `收益率 = 盈亏 ÷ ${all} USDT，也就是净投入加回转出的 ${out}`,
    lead: (paid: string, gain: string) => `${paid}，算上浮动盈亏 ${gain}`,
    leadRealized: (paid: string, gain: string) => `${paid}，已实现 ${gain}，浮动盈亏还没算上`,
    curve: (day: string) => `曲线是 ${day} 起的累计收益率，算法和 Bybit 一样，最后一点就是上面的数`,
    made: (range: string, gain: string) => `${range}盈亏 ${gain} USDT，含浮动盈亏`,
    madeRealized: (range: string, gain: string) => `${range}盈亏 ${gain} USDT，现在的浮动盈亏还没算上`,
    madeOn: (day: string, equity: string, paid: string | null) =>
      `除以 ${day} 收盘时的权益 ${equity} USDT${paid == null ? "" : `，加上之后转入的 ${paid}`}`,
  },

  // --- 详情页旁边用来切换的那一栏 ---
  rail: {
    label: "切换机器人",
    returns: (range) => `${range}收益率 · 浮动盈亏 (USDT)`,
    onPaidIn: "收益率按账户里的本金",
    resize: "拖动调整宽度，双击恢复",
    showOff: (n) => `已停用 ${n} 个`,
  },

  engine: {
    own: (line) => `自研引擎 ${line}`,
    passivbot: (version, build) => `passivbot${version ? ` ${version}` : ""}（${build}）`,
    builds: { py: "Python 版", rs: "Rust 版" },
  },

  status: {
    running: "运行中",
    starting: "启动中",
    stopping: "停止中",
    alarm: "意外停了",
    leaving: "在跑，不会自动重启",
    off: "已停用",
    unknown: "还没启动过",
  },

  // --- BotDetail：头部、图表、配置与危险操作 ---
  detail: {
    loadingWhat: "机器人",
    startRequested: "已请求启动，稍后会显示为运行中。",
    alreadyRunning: "机器人已在运行中。",
    alreadyStarting: "机器人正在启动中。",
    engineLine: (runtime) => `引擎：${runtime}`,
    alarm: "这个机器人本该在跑，但现在停了。",
    taskObserved: (when) => `上次状态变化：${when}`,
    noTaskObserved: "还没启动过",
    stopBot: "停止机器人",
    restartBot: "重启",
    runBot: "启动机器人",
    maxDrawdownTile: (window) => `${window}最大回撤`,
    netPnlTile: (window) => `${window}净利`,
    leverage: "杠杆",
    configRan: "已跑",
    configRanValue: (days: number, since: string) => `${days} 天（${since} 起）`,
    configSwitches: "切换配置次数",
    monthly: "按月收益",
    monthlyNote: "每个月相对上月最后一天。",
    noReturnData: "该机器人还没有收益数据。",
    noReturnDataHint: "机器人开始交易后就会有。",
    template: "模板",
    tunedOn: "回测于",
    tunedOnValue: (source) => `${source} 数据`,
    strategy: "策略",
    strategyEntry: (name, side) => `${name}（${side}）`,
    sides: "方向",
    sidePillLong: (on) => `多 ${on ? "开启" : "关闭"}`,
    sidePillShort: (on) => `空 ${on ? "开启" : "关闭"}`,
    riskLevel: "风险等级",
    riskValue: (long, short) => `多 ${long.toFixed(2)} · 空 ${short.toFixed(2)}`,
    coins: "币种",
    noConfig: "还没有配置，选择一个后机器人才能运行。",
    changeConfig: "更换配置",
    runtime: "执行程序",
    configHint: "改动会在机器人下次启动或重启时生效。在那之前仍按原来的配置跑。",
    deleteBot: "删除机器人和 API Key",
    deleteHint: "删除时需要输入机器人 ID，这会移除已存储的 API Key 和配置，但不会改动交易所账户。",
  },

  // --- BotDetail：虚拟盘搬到实盘 ---
  goLive: {
    open: "搬到实盘",
    title: (name) => `把 ${name} 搬到实盘`,
    body: "把这个机器人当前的配置放到一个实盘机器人上。搬完后实盘是停着的，你点启动才会开始交易。原来的虚拟盘不受影响，方便两边对照。",
    targetLabel: "搬到哪个实盘机器人",
    newBot: "新建一个实盘机器人",
    busyHint: "正在跑的要先到它自己的页面停掉，才能选。",
    loading: "实盘机器人",
    loadingConfig: "它现在的配置",
    replaces: (name, config) =>
      `${name} 现在的配置是“${config}”，会被整个换掉，单独改过的地方也会丢，控制台里不能撤销。名称、API 密钥和收益记录都保留。`,
    replacesNothing: (name) => `${name} 还没有配置。名称和 API 密钥都保留。`,
    leftovers: "请先到交易所确认这个账户没有剩下的持仓和挂单，否则新策略可能会接手它们，或者拒绝启动。",
    replace: (name) => `换掉 ${name} 的配置`,
    replaced: (name) => `${name} 已换成虚拟盘的配置，现在是停着的。点启动后开始用真钱交易。`,
    nameLabel: "实盘机器人名称",
    taken: (name) => `已经有叫 ${name} 的机器人了，换一个名称。`,
    accountHint: "请用没有持仓、也没有别的机器人在用的子账户。",
    leverageHint: "决定挂单占用多少保证金，不决定仓位大小。设得太低，最后几笔加仓会被拒。",
    engineLimits: "策略里如果有硬止损、扫描式加仓、入场区间或回撤入场，或者没有写死币种，自研引擎在实盘上会拒绝启动。",
    submit: "创建实盘机器人",
    created: (name) => `${name} 已建好，现在是停着的。点启动后开始用真钱交易。`,
  },

  // --- BotDetail：账户、分区标签和当前持仓 ---
  paperAccount: {
    tabs: { positions: "持仓", trades: "交易记录", returns: "收益", config: "配置" },
    loading: "当前持仓",
    live: "实时",
    connecting: "正在连接行情…",
    paidIn: "净投入 (USDT)",
    paidInSince: (day: string, moved: { all: string; out: string } | null) =>
      moved == null ? `${day}起` : `${day}起，投入 ${moved.all}，转出 ${moved.out}`,
    overPaidIn: (gain: string, pct: string | null) => `比净投入 ${gain}${pct == null ? "" : `（${pct}）`}`,
    equity: "账户权益 (USDT)",
    balance: "余额 (USDT)",
    unrealized: "未实现盈亏 (USDT)",
    positionValue: "仓位价值 (USDT)",
    timesEquity: (times) => `权益的 ${times} 倍`,
    coin: "币种",
    long: "多",
    short: "空",
    qty: "数量",
    entry: "持仓均价",
    mark: "标记价格",
    value: "仓位价值 (USDT)",
    pnl: "未实现盈亏",
    none: "现在没有持仓。",
    noAccount: "还没有账户记录，机器人第一次下单后会显示在这里。",
    noRealAccount: "现在没有账户数据。新加的账户要等几分钟才会读到；Hyperliquid 账户暂不支持。",
    readAt: (time: string) => `${time} 读取`,
    readHint: (time: string) => `余额和持仓约每 5 分钟从 Bybit 读一次，最近一次是 ${time}。刚成交的变化要等下一次读取才会显示。`,
    hint: "按 Bybit 实时标记价格计算，没有扣平仓手续费。百分比是相对开仓价值的涨跌，没有乘杠杆。点币名看 K 线图。",
  },

  // --- BotDetail：单个币的 K 线 ---
  coinChart: {
    title: (coin: string) => `${coin} K 线图`,
    loading: "K 线图",
    interval: "K 线周期",
    intervals: { "1": "1分", "5": "5分", "15": "15分", "60": "1小时", "240": "4小时", D: "日线" },
    source: "行情从哪里拉",
    local: "本地",
    server: "服务器",
    fellBack: "你的网络现在连不上 Bybit，已自动改从服务器拉行情。点“本地”可以再试一次。",
    absent: "Bybit 上没有这个币的永续合约。",
    reload: "控制台已更新，刷新页面后就能看图。",
    close: "关闭 K 线图",
    volume: "成交量",
    turnover: "成交额",
    change24h: "24h 涨跌",
    range24h: "24h 最高 / 最低",
    volume24h: "24h 成交量",
    markIndex: "标记价 / 指数价",
    bidAsk: "买一 / 卖一",
    openInterest: "市场持仓",
    turnover24h: "24h 成交额（USDT）",
    futures: "合约",
    spot: "现货",
    everywhere: "全网",
    futuresFrom: (venues: string[]) => `全网合约统计：${venues.join("、")}。`,
    spotFrom: "全网现货来自 CoinGecko。",
    funding: "资金费率",
    every: (hours: number) => `每 ${hours} 小时`,
    nextFunding: "下次结算",
    fundingDue: "预计资金费（收为正，USDT）",
    orders: "当前挂单",
    order: "挂单",
    price: "价格",
    away: "距现价",
    wholePosition: "全部仓位",
    noOrders: "这个币现在没有挂单。",
    ordersUnread: "挂单还没有读到。",
    readHint: (time: string) => `持仓和挂单是 ${time} 读取的，约每 5 分钟更新一次。`,
  },

  // --- BotDetail：实盘成交记录 ---
  liveFills: {
    hint: (time: string) => `这个账户在 Bybit 上的成交和资金费，约每 5 分钟更新一次，已读到 ${time}。点币名看这个币的 K 线图和记录，再点一下恢复全部。`,
    hintUnread: "这个账户在 Bybit 上的成交和资金费，约每 5 分钟更新一次。",
    periodLabel: "看哪一段的交易",
    current: "当前配置",
    currentFunds: "这笔本金",
    whole: "全部历史",
    sinceFunding: (time: string) => `从 ${time} 这笔本金入账那天起算，中间换过配置也算在内。`,
    sinceSwitch: (time: string) => `从 ${time} 切换配置起算。新配置要等重启后才生效，在那之前的成交还是旧配置的。`,
    sinceAdded: (time: string) => `没有切换配置的记录，从 ${time} 添加机器人起算。`,
    wholeNote: (time: string) => `这个账户近两年的全部成交，包含以前其他配置和手动的交易。上方的合计只从 ${time} 算起。`,
    from: (time: string) => `${time} 起`,
    none: "近两年没有成交。",
    noneSince: "从那以后还没有成交。",
    unread: "还没有从交易所读到记录。新加的账户要等几分钟；Hyperliquid 账户暂不支持。",
  },

  // --- BotDetail：虚拟盘成交记录 ---
  paperFills: {
    hint: "模拟成交和资金费，不会发到交易所，所以交易所里查不到，只记录在这里。点币名看这个币的 K 线图和记录，再点一下恢复全部。",
    loading: "交易记录",
    none: "还没有成交。",
    trades: "成交笔数",
    fees: "手续费",
    funding: "资金费（收为正）",
    realizedPnl: "已实现盈亏",
    net: "已实现净利",
    time: "时间（本地）",
    coin: "币种",
    side: "方向",
    kind: "类型",
    qty: "数量",
    price: "成交价",
    value: "成交额 (USDT)",
    fee: "手续费",
    pnl: "盈亏",
    action: {
      openLong: "开多",
      closeLong: "平多",
      openShort: "开空",
      closeShort: "平空",
      buy: "买入",
      sell: "卖出",
    },
    received: "收取",
    paid: "支付",
    kinds: {
      first: "首仓",
      add: "加仓",
      takeProfit: "止盈",
      stopLoss: "止损",
      trailing: "追踪平仓",
      unstuck: "解套减仓",
      reduce: "超限减仓",
      panic: "紧急平仓",
      timed: "到时平仓",
      signal: "信号平仓",
      risk: "风控平仓",
      liquidation: "爆仓",
      funding: "资金费",
      close: "平仓",
      other: "其他",
    },
    more: "显示更多",
    exportCsv: "导出 CSV",
    exportFiltered: "导出筛选结果",
    allCoins: "全部币种",
    allKinds: "全部类型",
    showFunding: "显示资金费",
    onlyCoin: (coin) => `看 ${coin} 的 K 线图和记录`,
    clear: (filter) => `清除${filter}筛选`,
    noMatch: "没有符合筛选的记录。",
    showing: (shown, total) => `显示最新 ${shown} 条，共 ${total} 条。`,
    matching: (sum) => `筛选结果的盈亏合计 ${sum} USDT（未减手续费）。`,
    truncated: (kept) => `只列出并导出最新的 ${kept} 条。`,
  },

  // --- BotDetail：停止确认 ---
  stopModal: {
    title: "停止这个机器人？",
    body: "机器人会停下并标记为已停用，不再自动重启。已有持仓按原样留在交易所。",
    stopped: "已请求停止。",
    notRunning: "机器人当时未在运行，现已标记为已停用。",
    alreadyStopping: "机器人正在停止中。",
  },

  // --- BotDetail：重启确认 ---
  restartModal: {
    title: "重启这个机器人？",
    body: "机器人会停下，再用当前配置重新启动，之后仍会自动保持运行。已有持仓按原样留在交易所。",
    restarting: "已请求重启。会先停下，随后依次显示为启动中、运行中。",
    started: "机器人当时未在运行，现已开始启动。",
  },

  // --- BotDetail：删除确认，需要照抄机器人 ID ---
  deleteModal: {
    body: (name) => (
      <>
        这会删除 <b>{name}</b>{" "}
        及其配置和已存储的交易所密钥，且无法撤销。输入机器人 ID 以确认：
      </>
    ),
    placeholder: "机器人 ID",
  },

  // --- BotDetail：应用模板 ---
  templateModal: {
    choose: "选择一个模板…",
    currentSuffix: "（当前）",
    levelSuffix: (level) => ` · VIP ${level}+`,
    warning: (name) => (
      <>
        切换到 <span className="mono">{name}</span>{" "}
        会用该模板的策略、方向、币种和风险设置覆盖当前设置，并在下次启动或重启时生效。
      </>
    ),
    apply: (name) => `应用 ${name}`,
    applied: (name) => `配置 ${name} 已应用，将在下次启动或重启时生效。`,
  },

  // --- BotDetail：启用或禁用某个方向 ---
  sidesModal: {
    hint: "启用或禁用策略的某个方向。下次启动或重启时生效。",
    saved: (long, short) => `方向已设置：多 ${long ? "开启" : "关闭"} · 空 ${short ? "开启" : "关闭"}。`,
  },

  // --- BotDetail：虚拟盘复刻的交易员 ---
  leader: {
    open: (exchange) => `交易员 ${exchange} 主页`,
    title: "交易员主页",
    hint: (exchange) => `这个虚拟盘复刻的是谁？填 TA 的 ${exchange} 带单主页，页面上就会出现打开它的按钮。只有你自己看得到；清空则去掉按钮。`,
    invalid: (exchange) => `请填 ${exchange} 网站上的 https 链接。`,
    saved: "交易员主页已保存。",
    cleared: "交易员主页已去掉。",
  },

  // --- BotDetail：选 passivbot 的 Python 版或 Rust 版 ---
  runtimeModal: {
    hint: "同一套策略由哪个版本的程序来跑。下次启动或重启时生效。",
    saved: (runtime) => `执行程序已设为 ${runtime}。`,
  },

  // --- AddBot：名称、API Key、API Secret ---
  add: {
    title: "添加机器人",
    lead: "每个交易所账户对应一个机器人。密钥加密存储，不会再次显示。",
    steps: {
      name: "名称",
      apiKey: "账户",
      secret: "密钥",
    },
    nameLabel: "机器人名称",
    exchangeLabel: "交易所",
    exchangeHint: "添加后不可更改：机器人的配置和密钥都属于同一个交易所。",
    egressFallback: "账户页面上显示的出口 IP",
    creds: {
      bybit: {
        keyLabel: "Bybit API Key",
        keyPlaceholder: "粘贴 API Key",
        keyHint: (ip) => <>需要读取 + 交易权限。IP 白名单：{ip}。</>,
        secretLabel: "API Secret",
        secretPlaceholder: "粘贴 API Secret",
        secretHint: "加密传输和保存，之后不会再显示。",
      },
      hyperliquid: {
        keyLabel: "账户地址",
        keyPlaceholder: "0x…（存放资金的钱包）",
        keyHint: () => <>机器人交易所用账户的地址。Hyperliquid 没有 IP 白名单。</>,
        secretLabel: "API 钱包私钥",
        secretPlaceholder: "0x…（64 位十六进制）",
        secretHint:
          "在 app.hyperliquid.xyz（More → API）创建 API 钱包并粘贴它的私钥，不要用账户本身的私钥：API 钱包能交易但不能提币。每个机器人用一个独立的 API 钱包。加密传输和保存，之后不会再显示。",
      },
    },
    replaceKey: "替换已存储的密钥",
    conflict: (name) => (
      <>
        <b>已存在名为“{name}”的机器人。</b>
        继续将替换它已存储的 API Key，配置和历史记录保留。
      </>
    ),
  },
};
