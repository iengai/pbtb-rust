import { alerts as en } from "../en/alerts";

export const alerts: typeof en = {
  label: "提醒",
  confirm: "我知道了",
  decided: "已经决定好了",
  confirming: "正在确认…",
  firstTitle: "BTC 收上 200 日均线了",
  first: (since, days) =>
    `${days === 1 ? `${since} 收在均线上方` : `从 ${since} 起已连续 ${days} 天收在均线上方`}。现在不用做什么：连续满 14 天会再提醒一次，到时要决定做空的机器人怎么办。`,
  reviewTitle: (days) => `BTC 已连续 ${days} 天收在 200 日均线上方，该决定做空的机器人怎么办了`,
  reviewEndedTitle: (days) => `BTC 曾连续 ${days} 天收在 200 日均线上方，现在又跌回下方，做空的机器人怎么办还没决定`,
  review: (since) =>
    `这是你自己定的规则：到了这一步，要给每个做空的机器人选一个，真钱的先看：停开新单、减小仓位，或者照常跑。山寨币持续普涨时做空会亏，但站上均线不一定会普涨。机器人不会自己改变。从 ${since} 算起。`,
  figures: (close, average) => `最近收盘 ${close}，均线 ${average}。`,
  missedTitle: "每天的 BTC 检查没有跑",
  missed: (lastDay) =>
    `${lastDay ? `最后一次检查的是 ${lastDay}。` : "还没有任何检查记录。"}恢复之前，没有 BTC 提醒不代表没事。检查恢复后这条会自己消失。`,
  downTitle: (name, paper) => `${name}${paper ? "（虚拟盘）" : ""} 停了`,
  down: (ago) => `它是开着的，但任务在${ago}结束了，不会自己重新启动。`,
  openBot: "打开这个机器人",
  unavailable: "提醒没有加载出来，可能有你没看到的提醒。",
};
