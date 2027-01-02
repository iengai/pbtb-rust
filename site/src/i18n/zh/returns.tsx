import { returns as en } from "../en/returns";

export const returns: typeof en = {
  lead: "实盘的收益率是所选期间赚的钱（含浮动盈亏）除以期初权益加期间转入，虚拟盘是时间加权。每天赚亏的金额只算当天已实现的。实盘有新成交后几分钟内更新，虚拟盘每天更新。",
  tile: {
    return: (range) => `${range}收益率`,
    returnSince: (day) => `${day}起累计收益率`,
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
    paidSince: (day) => `${day}起累计`,
    countedFrom: (day) => `${day} 起算`,
    total: "全部",
  },
  dailyPnl: "每天赚亏（已实现）",
  dailyReturn: "每天收益率",
  dayRead: (day, value) => `${day}：${value}`,
  chart: {
    aria: "收益曲线",
    upTo: (day: string) => `累计到${day}`,
    dayMade: (money, pct) => `当日 ${money}${pct == null ? "" : `（${pct}）`}`,
    dayRealized: (money) => `当日已实现 ${money}，这天或前一天收盘的浮动盈亏没有记录`,
    dayRow: "当日",
    pnlRow: "当日净利",
    periodTitle: (template, from, to, days) =>
      `${template} · ${from} → ${to ?? "现在"} · 跑了 ${days} 天`,
    axisDate: (month, day) => `${month}${day}日`,
    caption: (c) =>
      [
        c.exchange,
        `显示 ${c.days} 天`,
        c.onPaidIn ? "期间盈亏 ÷（期初权益 + 期间转入），含浮动盈亏" : "时间加权、已剔除出入金",
        ...(c.resetAt ? [`指数于 ${c.resetAt} 重新起算，此前账户爆仓后重新注资`] : []),
        `更新于 ${c.updatedAt} UTC`,
      ].join(" · "),
    empty: {
      noData: "数据还不够，暂时画不出曲线。",
      refunded: (date) => `账户于 ${date} 重新注资，此后的数据还不够，暂时画不出曲线。`,
      refundedHint: "该日期之前的收益，来自已经不存在的本金。",
      wipedOut: (range) => `本窗口（${range}）开始时账户已归零，无法计算收益率。`,
      wipedOutHint: "在那之前，里面的钱已经亏光或转走。",
    },
  },
};
