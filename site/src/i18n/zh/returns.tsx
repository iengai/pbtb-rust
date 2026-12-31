import { returns as en } from "../en/returns";

export const returns: typeof en = {
  title: "收益曲线",
  lead: "你的机器人的时间加权收益率和已实现净利，实盘有新成交后几分钟内更新，虚拟盘每天更新。不展示账户余额。",
  noBots: "你还没有机器人。",
  noData: "这个机器人还没有收益数据——它有交易后就会有。",
  botLabel: "机器人",
  loadingBots: "机器人",
  tile: {
    return: (range) => `${range}收益率`,
    peak: "最高到过",
    days: "天数",
    bestDay: "最好一天",
    worstDay: "最差一天",
    totalPnl: "累计净利",
  },
  range: {
    sinceRefunding: "自重新注资起",
    refundedOn: (day) => `${day} 重新注资`,
    resetOn: (day) => `${day} 重置`,
    sinceReset: (day) => `${day} 重置以来`,
    dataFrom: (day) => `${day} 起才有数据`,
    total: "全部",
  },
  windowPnl: (range) => `${range}净利`,
  dayPnl: (day) => `${day}，当天净利`,
  windowReturn: (range) => `${range}收益率`,
  dayReturn: (day) => `${day}，当天收益率`,
  cumulative: "累计收益率",
  highest: (ret) => `最高 ${ret}`,
  lowest: (ret) => `最低 ${ret}`,
  legend: {
    configSwitch: "切换配置",
    periods: "这条是当时用的配置。天数是那个配置从开始用到换掉（当前的算到现在）一共跑了多少天，不随所选期间变。",
  },
  chart: {
    aria: "收益曲线",
    pnlRow: "当日净利",
    periodTitle: (template, from, to) => `${template} · ${from} → ${to}`,
    axisDate: (month, day) => `${month}${day}日`,
    caption: (c) =>
      [
        c.exchange,
        `显示 ${c.days} 天`,
        "时间加权、已剔除出入金",
        ...(c.resetAt ? [`指数于 ${c.resetAt} 重新起算，此前账户爆仓后重新注资`] : []),
        `更新于 ${c.updatedAt} UTC`,
      ].join(" · "),
    empty: {
      noData: "数据还不够，暂时画不出曲线。",
      refunded: (date) => `账户于 ${date} 重新注资，此后的数据还不够，暂时画不出曲线。`,
      refundedHint: "该日期之前的收益，来自已经不存在的本金。",
      wipedOut: (range) => `本窗口（${range}）开始时账户已归零，无法计算收益率。`,
      wipedOutHint: "本金在这个机器人更早的历史里已经亏光。",
    },
  },
};
