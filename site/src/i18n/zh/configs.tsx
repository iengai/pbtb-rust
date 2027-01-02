import { isPbtbEngine } from "../../data/runtime";
import { configs as en } from "../en/configs";

export const configs: typeof en = {
  liquidatedBadge: "回测中爆仓",
  wipedOut: "已爆仓",
  retiredBadge: "已退役",
  internalBadge: "内部配置 · 仅管理员可见",
  noBacktestYet: "本站还没有它的回测。",
  noBacktestBadge: "暂无回测",
  noBacktestNote: "已发布，但本站还没有它的回测。跑完回测后会显示在这里。",
  positions: { single: "单仓", multi: "多仓" },
  style: { grid: "追踪网格（v7 旧式，已弃用）", martingale: "追踪式马丁", ema_anchor: "EMA 锚定" },
  generation: (n) => `第 ${n} 代`,

  list: {
    title: "配置",
    lead: (shown, total) => (shown === total ? `共 ${total} 个` : `共 ${total} 个，符合筛选 ${shown} 个`),
    best: (template, gain) => `${template} 涨得最高，${gain}`,
    howToRead: (from, to) =>
      `往上是收益，往下是最大回撤，两边同一把尺：翻一倍升多高，亏一半就沉多深。${from} 到 ${to} 的回测，不是实盘。`,
    noMatch: "没有符合筛选的模板。",
    all: { published: "全部模板", retired: "已退役的模板" },
    open: "看完整回测",
    usedBy: "在用的机器人",
    catalogue: "目录",
    exchange: "交易所",
    tabs: { published: "已发布", retired: "已退役" },
    allPositions: "全部",
    allExchanges: "全部交易所",
    allEngines: "全部引擎",
    templates: "模板列表",
    empty: { published: "还没有发布任何模板。", retired: "没有已退役的模板。" },
    maxDd: "最大回撤",
    worstDd: (dd) => `各本金最差 ${dd}`,
    sortBy: "排序",
    sorts: { capital: "按最低资金", gain: "按收益", drawdown: "按回撤", sharpe: "按夏普" },
    direction: { desc: "从高到低，点一下反过来", asc: "从低到高，点一下反过来" },
    myBots: "我的机器人",
    showcaseBots: "公开展示",
  },

  detail: {
    template: "模板",
    templateCol: "模板",
    back: "返回配置",
    lead: (exchange, start, end, coins) => `基于 ${exchange} 数据回测 · ${start} → ${end} · ${coins} 个币种`,
    candleNote: (hours) => `按 ${hours} 小时K线回测：该交易所不提供更早的 1 分钟历史。按 ${hours} 小时模拟出的回撤比 1 分钟的偏高。`,
    copyNote: "描述里附有同参数在 Bybit 上多年的 1 分钟回测。",
    tierNote: (lab, source, hourly) =>
      `风险档「${lab}」来自策略实验室：同参数在 Bybit 上的 1 分钟回测（${source}）。仅按本页的小时级回测则为「${hourly}」。`,
    liquidatedNote: "账户在回测窗口结束前爆仓，以下指标只描述爆仓之前的表现",
    retiredNote: "已退役，仅运营者账户可用",
    applyCta: "应用到机器人…",
    aboutTitle: "关于该策略",
    noDescription: "暂无描述。",
    setupTitle: "设置",
    sides: "方向",
    coins: "币种",
    positions: "持仓方式",
    positionsHint: {
      single: "同一时间只持有一个币：总敞口上限全部放在这一个仓位上。",
      multi: "同时持有多个币，各占总敞口上限的一份。",
    },
    style: "下单逻辑",
    generation: "进化代数",
    engine: "引擎",
    engineValue: (version) => (isPbtbEngine(version) ? `自研引擎 ${version}` : `passivbot ${version}`),
    minCapital: "最低资金",
    minCapitalHint: "回测从这个资金起步。资金更多的账户用的是同一套参数。",
    minCapitalProfileHint: "但结果不一定相同：见下方的本金画像。",
    metricsTitle: "回测指标",
    metricsHint: "USD 数值来自回测结果",
  },

  profile: {
    title: "本金画像",
    hint: "同一套参数、同一段回测窗口，分别从各个本金起步。最低资金只表示从这个本金起可以使用，不代表更大的本金表现相同：小本金下不了贵币的第一单；只持一个仓位的模板在某个本金上可能走出不同的路径。请把最差的一行当作风险。",
    balance: "本金",
    traded: "实际交易的币（占成交）",
  },

  tiers: {
    guard: "极保守",
    steady: "稳健",
    balanced: "平衡",
    bold: "进取",
    extreme: "极限",
  },

  reference: {
    title: "同参数在 Bybit 上",
    hint: "同一套参数、窗口和本金，改用 Bybit 的K线。和本页对照：Bybit 小时级这一行显示交易所带来的差别，Bybit 1 分钟这一行显示小时级步长带来的差别。",
    run: "回测",
    label: (exchange, minutes, own) =>
      `${exchange === "hyperliquid" ? "Hyperliquid" : exchange === "bybit" ? "Bybit" : exchange} · ${
        minutes >= 60 ? `${minutes / 60} 小时` : `${minutes} 分钟`
      }K线${own ? "（本页）" : ""}`,
  },

  // --- 只有管理员看得到：母模板、子模板和内部名 ---
  family: {
    engine: "自研引擎",
    title: "自研引擎的配置",
    apart: (n) => `自研引擎的 ${n} 份配置按母模板分类，在这里看`,
    lead: "一个策略一类，一份母模板。全部条件只写在母模板上，分出去的每一份只写它和来源不一样的地方。",
    size: (n, running) => (n > 0 ? (running > 0 ? `1 个母模板，${running} 个变体在跑` : "1 个母模板，没有变体在跑") : "1 个母模板，还没有变体"),
    idle: (n) => `没有盘在跑的（${n} 类）`,
    none: "还没有自研引擎的模板。",
    against: (name) => `相对于 ${name}`,
    origin: (from) => `改自 ${from}`,
    same: (name) => `和 ${name} 一致，没有变量`,
    whole: "展开全部条件",
    resting: (n) => `没有盘在跑的 ${n} 份`,
    twins: (n) => `策略相同的模板还有 ${n} 份`,
    compare: "和谁比",
    withSource: "和分出来的那份比",
    withMother: "都和母模板比",
    marks: {
      parentEdited: "改自的那份后来又改过",
      parentArchived: "改自的那份已归档",
      untested: "合并后的组合，合并时没有跑过",
    },
    relatives: "关联的模板和机器人",
    record: "内部资料",
    onlyYou: "只有你的账号看得到这一块。",
    label: "内部名",
    notes: "内部备注",
    publicTitle: (title) => `对外名：${title}`,
    publicName: "对外名",
    save: "保存",
    saved: "已保存。",
    parent: "母模板",
    earlier: "旧版",
    all: (n) => `和母模板的全部差异（${n}）`,
    absent: "没有",
  },

  chart: {
    aria: "回测与实盘收益曲线",
    brushAria: "期间",
    hint: "每条曲线都从所选期间内自己的第一个点起算 0%；实盘例外，始终从那段运行自己的开头算起。点选预设期间，或在图下方的缩略条上拖动选取任意区间。对数轴上相同的倍数间距相同。",
    whole: "全部",
    over: (from, to) => `回测权益，${from} → ${to}`,
    scaleLabel: "坐标",
    scale: { log: "对数", linear: "线性" },
    backtest: "回测权益",
    balance: "回测余额",
    notEnough: "回测数据点不足，暂时画不出曲线。",
  },

  audience: {
    retire: "退役",
    publish: "发布",
    title: {
      retire: (template) => `退役 ${template}`,
      publish: (template) => `发布 ${template}`,
    },
    body: {
      retire: "普通用户将不再看到它，也无法再应用；你自己仍然看得到。已经在用它的机器人保留现有配置。",
      publish: "所有账户都能再次看到并应用它。",
    },
    publicNote: "公开的配置目录约半分钟内随之更新。",
    done: {
      retire: (template) => `已退役 ${template}。`,
      publish: (template) => `已发布 ${template}。`,
    },
  },

  apply: {
    title: (template) => `应用 ${template}`,
    botLabel: "机器人",
    chooseBot: "选择一个机器人…",
    warning: (bot) => (
      <>
        这会用模板的策略、方向、币种和风险设置覆盖 <b>{bot}</b> 现有的配置，并在该机器人下次启动或重启时生效。
      </>
    ),
    proceed: "继续",
    applyTo: (bot) => `应用到 ${bot}`,
    done: (template, bot) => `已把 ${template} 应用到 ${bot}，下次启动或重启时生效。`,
  },

  metric: {
    gain: "收益",
    adg: "日均收益 (ADG)",
    adg_w: "日均收益（加权）",
    drawdown_worst: "最大回撤",
    sharpe_ratio: "夏普比率",
    sortino_ratio: "索提诺比率",
    calmar_ratio: "卡玛比率",
    positions_held_per_day: "每日持仓数",
    position_held_hours_mean: "平均持仓时长（小时）",
    loss_profit_ratio: "亏损/盈利比",
    backtest_completion_ratio: "回测完成度",
    drawdown_worst_mean_1pct: "回撤（最差 1% 均值）",
    omega_ratio: "欧米伽比率",
    sterling_ratio: "斯特林比率",
    position_unchanged_hours_max: "最长未变持仓（小时）",
    equity_balance_diff_neg_max: "最大浮亏",
    exposure_ratios_mean_long: "平均多头敞口",
    exposure_ratios_mean_short: "平均空头敞口",
  },
};
