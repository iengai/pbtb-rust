// The account page: the fixed Google sign-in, the Telegram account its
// stop notices go to, the level, the egress address to whitelist, and the current session.
export const account = {
  loading: "account",
  // The headline: whether stop notices reach Telegram.
  linked: "Google signs you in, Telegram tells you",
  linkedLead: "You run your bots on this site; Telegram tells you when one stops unexpectedly.",
  unlinked: "Telegram is not bound yet",
  unlinkedLead: "You run your bots on this site; no Telegram message is sent when one stops unexpectedly.",
  signIn: {
    role: "Your identity",
    title: "Sign-in",
    lead: "The Google account this account was created with. It is the account's identity and cannot be changed or unlinked.",
  },
  telegram: {
    title: "Telegram",
    lead: "This Telegram account is told when one of your bots stops unexpectedly and is not relaunched. Ask the operator to change it.",
    off: "Not bound",
    none: "Ask the operator to bind an account if you want to be told in Telegram when a bot stops unexpectedly.",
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
};
