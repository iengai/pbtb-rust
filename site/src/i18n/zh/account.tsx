import { account as en } from "../en/account";

export const account: typeof en = {
  loading: "账户",
  linked: "Google 登录，Telegram 收通知",
  linkedLead: "在网页里操作机器人，有机器人意外停掉时 Telegram 会通知你。",
  unlinked: "还没有绑定 Telegram",
  unlinkedLead: "在网页里操作机器人，有机器人意外停掉时不会发 Telegram 通知。",
  signIn: {
    role: "登录身份",
    title: "登录方式",
    lead: "创建这个账户时使用的 Google 账户。它就是账户的身份，不能更换或解绑。",
  },
  telegram: {
    title: "Telegram",
    lead: "你的机器人意外停掉又没有自动恢复时，会通知这个 Telegram 账户。要更换请联系运维。",
    off: "未绑定",
    none: "想在机器人意外停掉时收到 Telegram 通知，请联系运维绑定账户。",
  },
  summary: {
    title: "账户",
    id: "账户 ID",
    level: "等级",
    vip: (level) => `VIP ${level}`,
    bots: "机器人",
    count: (n) => `${n} 个机器人`,
  },
  egress: {
    title: "交易所 IP 白名单",
    copy: "复制",
    copied: "IP 已复制。",
    copyFailed: "这里复制不了，请直接选中 IP 复制。",
    unpublished: "未公布",
    hint: "在你添加的每个 Bybit API Key 上，把这个 IP 加入白名单。Hyperliquid 的密钥没有 IP 白名单。",
    askOperator: "向运维索取 NAT 出口 IP，并在你添加的每个 Bybit API Key 上加入白名单。",
  },
  session: {
    title: "登录状态",
    lead: "会在后台自动续期，直到你退出。",
    scopes: (scopes) => `权限范围：${scopes}`,
    noScopes: "无",
    signOut: "退出登录",
  },
};
