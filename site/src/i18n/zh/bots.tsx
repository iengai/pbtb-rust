import { bots as en } from "../en/bots";

export const bots: typeof en = {
  enabled: "已启用",
  disabled: "已禁用",
  long: "多",
  short: "空",
  continueLabel: "继续",
  liveBadge: "实盘",
  paperBadge: "虚拟盘",

  // --- Bots：列表页 ---
  list: {
    title: "机器人",
    summary: (total, running, starting) =>
      `${total} 个机器人 · ${running} 个运行中` +
      (starting ? ` · ${starting} 个启动中` : "") +
      " · 时间加权收益率，已归一化",
    loadingWhat: "机器人列表",
    addBot: "添加机器人",
    th: {
      bot: "机器人",
      trend: "走势",
      ret: "收益率",
      actual: "实际",
      desired: "期望",
      config: "配置",
      runtime: "引擎",
    },
    empty: "还没有机器人，添加一个即可开始。",
    note:
      "“期望”是你设定的状态，“实际”是 ECS 最近上报的任务状态。" +
      "已启用但已停止的机器人，在内存不足退出或重启后会自行回来；其他情况请点启动。",
  },

  // --- BotDetail：头部、图表、配置与危险操作 ---
  detail: {
    loadingWhat: "机器人",
    loadingChart: "图表",
    startRequested: "已请求启动，任务稍后会上报为运行中。",
    alreadyRunning: "机器人已在运行中。",
    alreadyStarting: "机器人正在启动中。",
    desiredRuntime: (enabled, runtime) => (
      <>
        期望：{enabled}
        {" · "}引擎：{runtime}
      </>
    ),
    taskObserved: (when) => `上次观测到任务：${when}`,
    noTaskObserved: "尚未观测到任务",
    imageLine: (image: string, digest: string | null, td: string) =>
      `镜像：${image}${digest ? ` @ ${digest}` : ""} · 任务定义：${td}`,
    stopBot: "停止机器人",
    restartBot: "重启",
    runBot: "启动机器人",
    returnTile: (window) => `收益率 · ${window}`,
    maxDrawdownTile: (window) => `最大回撤 · ${window}`,
    netPnlTile: (window) => `净利 · ${window}`,
    leverage: "杠杆",
    configSwitches: "切换配置次数",
    cumulativeReturn: "累计收益率",
    noReturnData: "该机器人还没有收益数据。",
    noReturnDataHint: "机器人开始交易后，每日采集任务会发布收益序列。",
    switchDot: "橙色圆点表示切换配置。曲线后的色带是该配置的生效期间：悬停高亮，点击名称打开配置页。",
    configuration: "配置",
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
    configHint: "改动会在机器人下次启动或重启时生效。正在运行的任务仍使用启动时的配置。",
    balance: "余额",
    balanceHint: "余额查询尚未提供。",
    dangerZone: "危险操作",
    deleteBot: "删除机器人和 API Key",
    deleteHint: "删除时需要输入机器人 ID，这会移除已存储的 API Key 和配置，但不会改动交易所账户。",
  },

  // --- BotDetail：虚拟盘成交记录 ---
  paperFills: {
    title: "交易记录（虚拟盘）",
    hint: "模拟成交，不会发到交易所，所以交易所里查不到，只记录在这里。",
    loading: "交易记录",
    none: "还没有成交。",
    trades: "成交笔数",
    fees: "手续费",
    realizedPnl: "已实现盈亏",
    time: "时间（本地）",
    coin: "币种",
    side: "方向",
    qty: "数量",
    price: "价格",
    fee: "手续费",
    pnl: "盈亏",
    reason: "订单类型",
    buy: "买",
    sell: "卖",
    exportCsv: "导出 CSV",
    showing: (shown, total) => `显示最新 ${shown} 笔，共 ${total} 笔。`,
    truncated: (kept) => `只列出并导出最新的 ${kept} 笔。`,
  },

  // --- BotDetail：停止确认 ---
  stopModal: {
    title: "停止这个机器人？",
    body: "任务会停止，机器人被标记为已禁用，不再自动重启。已有持仓按原样留在交易所。",
    stopped: "已请求停止。",
    notRunning: "机器人当时未在运行，现已标记为已禁用。",
    alreadyStopping: "机器人正在停止中。",
  },

  // --- BotDetail：重启确认 ---
  restartModal: {
    title: "重启这个机器人？",
    body: "任务会停止并用当前配置重新启动，机器人保持已启用。已有持仓按原样留在交易所。",
    restarting: "已请求重启。任务先停止，随后会依次上报为启动中、运行中。",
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

  // --- BotDetail：机器人启动所用的镜像 ---
  runtimeModal: {
    hint: "机器人在其引擎线内启动时使用的镜像。正在运行的任务仍使用启动时的二进制。",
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
        secretHint: "通过 TLS 一次性发送给 API，加密存储，不会回显。",
      },
      hyperliquid: {
        keyLabel: "账户地址",
        keyPlaceholder: "0x…（存放资金的钱包）",
        keyHint: () => <>机器人交易所用账户的地址。Hyperliquid 没有 IP 白名单。</>,
        secretLabel: "API 钱包私钥",
        secretPlaceholder: "0x…（64 位十六进制）",
        secretHint:
          "在 app.hyperliquid.xyz（More → API）创建 API 钱包并粘贴它的私钥，不要用账户本身的私钥：API 钱包能交易但不能提币。每个机器人用一个独立的 API 钱包。通过 TLS 一次性发送，加密存储，不会回显。",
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
