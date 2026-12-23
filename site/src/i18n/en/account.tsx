// The account page: the fixed Google sign-in, the Telegram account bound to
// it, the level, the egress address to whitelist, and the current session.
export const account = {
  loading: "account",
  // The headline: what the Telegram binding lets the account do.
  linked: "Google signs you in, Telegram drives",
  linkedLead: "Both ends are linked: your bots answer on this site and in the chat.",
  unlinked: "Telegram is not bound yet",
  unlinkedLead: "Your bots answer on this site only.",
  signIn: {
    role: "Your identity",
    title: "Sign-in",
    lead: "The Google account this account was created with. It is the account's identity and cannot be changed or unlinked.",
  },
  telegram: {
    title: "Telegram",
    lead: "The Telegram account that may drive your bots from the bot chat. One per account; unbind to bind another.",
    off: "Not bound",
    waiting: "Waiting for you",
    unbind: "Unbind",
    none: "Bind an account to start, stop and check your bots from the bot chat.",
    bind: "Bind a Telegram account",
    ticketLead: (minutes: number) =>
      `Open the link below from the Telegram account you want to bind. It works once and expires in ${minutes} minutes.`,
    open: "Open in Telegram",
    ifNotOpen: "If the link does not open, send the bot the /start command it carries.",
    sendThis: "Send this to the bot in a private chat.",
    done: "Done — check binding",
  },
  summary: {
    title: "Account",
    id: "Account id",
    level: "Level",
    vip: (level: number) => `VIP ${level}`,
    bots: "Bots",
    count: (n: number) => `${n} ${n === 1 ? "bot" : "bots"}`,
  },
  egress: {
    title: "Exchange IP whitelist",
    copy: "Copy",
    copied: "IP copied.",
    copyFailed: "Could not copy here; select the address instead.",
    unpublished: "Not published",
    hint: "Whitelist this IP on every Bybit API key you add. Hyperliquid keys have no IP whitelist.",
    askOperator:
      "Ask the operator for the NAT egress IP and whitelist it on every Bybit API key you add.",
  },
  session: {
    title: "Session",
    lead: "Renewed in the background until you sign out.",
    scopes: (scopes: string) => `Scopes: ${scopes}`,
    noScopes: "none",
    signOut: "Sign out",
  },
  unbind: {
    title: "Unbind Telegram?",
    body: "The bound Telegram account stops being able to drive your bots. Your account, bots and this sign-in are untouched; you can bind another Telegram account afterwards.",
  },
};
