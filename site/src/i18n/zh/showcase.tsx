import { showcase as en } from "../en/showcase";

export const showcase: typeof en = {
  title: "公开展示",
  lead: "运营者自己的实盘账户。收益率是所选期间的盈亏（含浮动盈亏）除以期初权益加期间转入，只有百分比，没有金额。",
  leading: (name, ret) => `${name} 领先，${ret}`,
  peakAndDrop: (peak, drop) => `最高 ${peak}，最大回撤 ${drop}`,
  oneScale: "几条曲线用同一把尺，高低可以直接比。",
  details: "看详情",
  disclaimer: "真实账户的实盘结果。过往收益不代表未来收益。",
  nothing: "还没有公开的机器人。",
  notFound: "没有这个公开机器人。",
  loading: "公开展示",
  loadingBot: "机器人",
  onExchange: (exchange) => `在 ${exchange} 查看`,
  updated: (at) => `数据截至 ${at} UTC`,
  manage: {
    cta: "管理",
    title: "选哪些机器人公开",
    lead: "只有你能看到这一块。隐藏不会删除交易所链接。",
    operatorOnly: "公开展示只能由运营者账户管理。",
    loading: "机器人",
    link: "交易所链接",
    noLink: "没有交易所链接",
    toggle: (name) => `公开 ${name}`,
    empty: "还没有机器人。",
    note: "切换后约半分钟内，公开页面随之更新。",
    noCurveYet: (name) => `${name} 已设为公开，但还没有收益曲线；首次更新后就会出现，最晚一天内。`,
  },
  runs: {
    title: "实盘运行",
    lead: (max) =>
      `使用过该配置的公开机器人，每个机器人的多段运行合在一起显示；超过 ${max} 个机器人时只列最近用过的 ${max} 个。勾选即与回测画在一起。`,
    clearAll: "全部取消叠加",
    ongoing: "进行中",
    caption: (c) => `本金 ${c.cap} · ${c.start} → ${c.end} · ${c.days} 天 · ${c.ret}`,
  },
};
