// The `/api/v1` client. One token, one host; a refusal from the API is routed
// to the auth layer so the console shows the login page instead of a dead
// screen, and every other error keeps the server's `{error}` text verbatim.

import { API_URL } from "../auth/oauth";
import type {
  Alert,
  BotAccount,
  BotDetail,
  BotOverview,
  BotSummary,
  GoLiveBody,
  Me,
  PaperAccount,
  LiveFills,
  PaperFills,
  RestartStatus,
  ShowcaseCandidate,
  StartStatus,
  StopStatus,
  TemplateDescription,
  TemplateListing,
  Ticker,
} from "./types";
import type { BotReturnSeries } from "../chart/returnCurve";
import type { TemplateBacktest, TemplateSummary } from "../data/static";

export class ApiError extends Error {
  status: number;
  retryable: boolean;
  body: Record<string, unknown>;
  constructor(status: number, body: Record<string, unknown>, fallback: string) {
    // A coded refusal (`error` is a code such as `insufficient_level`) also
    // carries a `message` in words; that is the fallback text, the code is
    // what the UI translates.
    super(
      typeof body.message === "string" ? body.message : typeof body.error === "string" ? body.error : fallback,
    );
    this.status = status;
    this.retryable = body.retryable === true;
    this.body = body;
  }
}

/**
 * The server refused the token. For "expired" and "scope" the auth layer has
 * dropped the session; for "unlinked" it keeps it, because the token is good
 * and what is missing is an account — the signup page's job.
 */
export class AuthRefused extends Error {
  kind: "unlinked" | "expired" | "scope";
  constructor(kind: "unlinked" | "expired" | "scope") {
    super(
      kind === "unlinked"
        ? "This Google account has no account here yet."
        : kind === "scope"
          ? "The session lacks a scope this action needs — sign in again."
          : "The session has expired — sign in again.",
    );
    this.kind = kind;
  }
}

type Handlers = {
  token: () => Promise<string | null>;
  refuse: (reason: "unlinked" | "expired" | "scope") => void;
};
let handlers: Handlers = { token: async () => null, refuse: () => {} };
export function setAuthHandlers(h: Handlers): void {
  handlers = h;
}

let writes = 0;
/** Whether a request that changes something still waits for its answer. */
export const writing = () => writes > 0;

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  if (method === "GET") return send(method, path);
  writes++;
  try {
    return await send(method, path, body);
  } finally {
    writes--;
  }
}

async function send<T>(method: string, path: string, body?: unknown): Promise<T> {
  const token = await handlers.token();
  if (!token) {
    handlers.refuse("expired");
    throw new AuthRefused("expired");
  }
  const init: RequestInit = {
    method,
    headers: { Authorization: `Bearer ${token}` },
    cache: "no-store",
  };
  if (body !== undefined) {
    init.headers = { ...init.headers, "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  let r: Response;
  try {
    r = await fetch(`${API_URL}api/v1${path}`, init);
  } catch (e) {
    throw new ApiError(0, { error: `network error: ${(e as Error).message}`, retryable: true }, "network error");
  }
  const json = (await r.json().catch(() => ({}))) as Record<string, unknown>;
  if (r.ok) return json as T;

  if (r.status === 401) {
    handlers.refuse("expired");
    throw new AuthRefused("expired");
  }
  if (r.status === 403 && !isEntitlementRefusal(json)) {
    // A 403 with `error="insufficient_scope"` is a good token short of a scope;
    // one without any error code is a verified subject nobody has linked.
    const www = r.headers.get("www-authenticate") ?? "";
    const kind = /error="insufficient_scope"/.test(www) ? "scope" : "unlinked";
    handlers.refuse(kind);
    throw new AuthRefused(kind);
  }
  throw new ApiError(r.status, json, `HTTP ${r.status}`);
}

/**
 * A 403 about the account's level or role rather than its token: the session
 * is fine, the action is not allowed. Rendered as an ordinary error, never as
 * a refusal that would send the user back to the login page.
 */
export function isEntitlementRefusal(body: Record<string, unknown>): boolean {
  return body.error === "insufficient_level" || body.error === "quota_exceeded" || body.error === "operator_only";
}

export const api = {
  me: () => request<Me>("GET", "/me"),
  /** Create the account behind the signed-in subject, or find the one it has. */
  signup: () =>
    request<{ status: "created" | "existing"; user_id: string; vip_level: number }>("POST", "/signup"),

  /** Every bot with its config and return series in one request: what a page opens with. */
  overview: () => request<{ bots: BotOverview[] }>("GET", "/overview"),
  /** What every bot holds and has made, for the list, a real bot's page and the returns page to price. */
  accounts: () => request<{ accounts: BotAccount[] }>("GET", "/accounts"),
  /** A Bybit contract's candles as `[start ms, open, high, low, close, volume, turnover]`, oldest first; 404 for one it does not list. */
  klines: (symbol: string, interval: string, limit: number, end?: number) => {
    const query = new URLSearchParams({ symbol, interval, limit: String(limit) });
    if (end != null) query.set("end", String(end));
    return request<{ klines: number[][] }>("GET", `/market/klines?${query}`);
  },
  /** A Bybit contract's market figures now; 404 for one it does not list. */
  ticker: (symbol: string) => request<Ticker>("GET", `/market/ticker?${new URLSearchParams({ symbol })}`),
  /** What the account has not confirmed yet, kept at the top of every page. */
  alerts: () => request<{ alerts: Alert[] }>("GET", "/alerts"),
  /** 404 once the alert is confirmed or its cause is gone. */
  confirmAlert: (id: string) => request<{ status: "confirmed" }>("POST", "/alerts/confirm", { id }),
  listBots: () => request<{ bots: BotSummary[] }>("GET", "/bots"),
  getBot: (id: string) => request<BotDetail>("GET", `/bots/${encodeURIComponent(id)}`),
  addBot: (body: { name: string; exchange: string; api_key: string; secret_key: string; overwrite?: boolean }) =>
    request<{ status: "added" | "overwritten"; bot: BotSummary }>("POST", "/bots", body),
  /** Put a paper bot's config on a new live bot (409 `already_exists` for a taken name) or on a stopped one that has its key; either is left switched off. */
  goLive: (id: string, body: GoLiveBody) =>
    request<{ status: "created" | "replaced"; bot: BotSummary }>("POST", `/bots/${encodeURIComponent(id)}/go-live`, body),
  deleteBot: (id: string) =>
    request<{ status: "deleted" }>("DELETE", `/bots/${encodeURIComponent(id)}`, { confirm: id }),
  startBot: (id: string) =>
    request<{ status: StartStatus; task_id?: string }>("POST", `/bots/${encodeURIComponent(id)}/start`),
  stopBot: (id: string) =>
    request<{ status: StopStatus; task_id?: string }>("POST", `/bots/${encodeURIComponent(id)}/stop`),
  restartBot: (id: string) =>
    request<{ status: RestartStatus; task_id?: string }>("POST", `/bots/${encodeURIComponent(id)}/restart`),
  setSide: (id: string, side: "long" | "short", enabled: boolean) =>
    request<{ status: "updated" }>("PUT", `/bots/${encodeURIComponent(id)}/sides`, { side, enabled }),
  setRuntime: (id: string, runtime: "py" | "rs") =>
    request<{ status: "updated" | "unchanged" }>("PUT", `/bots/${encodeURIComponent(id)}/runtime`, {
      runtime,
    }),
  /** The page of the leader a paper bot replicates, `null` to clear it; 409 `not_paper` for a bot on a real key. */
  setLeader: (id: string, url: string | null) =>
    request<{ status: "updated" | "unchanged" }>("PUT", `/bots/${encodeURIComponent(id)}/leader`, { url }),
  applyTemplate: (id: string, name: string) =>
    request<{ status: "applied" }>("POST", `/bots/${encodeURIComponent(id)}/template`, { name }),
  /** The bot's return series; 404 until the collector has written one. */
  botReturns: (id: string) => request<BotReturnSeries>("GET", `/bots/${encodeURIComponent(id)}/returns`),
  /** The exchange trades of a bot on a real key; 409 `paper` for a paper bot. */
  liveFills: (id: string) => request<LiveFills>("GET", `/bots/${encodeURIComponent(id)}/live-fills`),
  /** A paper bot's simulated trades; 409 `not_paper` for a bot on a real key. */
  paperFills: (id: string) => request<PaperFills>("GET", `/bots/${encodeURIComponent(id)}/paper-fills`),
  /** A paper bot's balance, open positions and waiting orders, null before its first run; 409 `not_paper` for a bot on a real key. */
  paperAccount: (id: string) =>
    request<{ bot_id: string; account: PaperAccount | null }>("GET", `/bots/${encodeURIComponent(id)}/paper-account`),

  /** The operator's own bots and whether each is on the public showcase page; 403 `operator_only` otherwise. */
  showcaseCandidates: () => request<{ bots: ShowcaseCandidate[] }>("GET", "/showcase"),
  /** `published`: whether the bot's file is on the public showcase now; `false` for a shown bot
   *  with no collected curve yet, null where the API writes no showcase files. */
  setShowcase: (id: string, shown: boolean) =>
    request<{ status: "updated" | "unchanged"; public: boolean; published: boolean | null }>(
      "PUT",
      `/bots/${encodeURIComponent(id)}/showcase`,
      { public: shown },
    ),

  /** The backtests kept off the public site (the self-built engine's templates), of the templates
   *  this account is listed; without their curves. */
  listBacktests: () => request<{ backtests: TemplateSummary[] }>("GET", "/backtests"),
  /** One of them with its curve; null for a template with none. */
  backtest: async (name: string): Promise<TemplateBacktest | null> => {
    try {
      return await request<TemplateBacktest>("GET", `/backtests/${encodeURIComponent(name)}`);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },

  listTemplates: () => request<{ templates: TemplateListing[] }>("GET", "/templates"),
  getTemplate: (name: string) =>
    request<TemplateDescription>("GET", `/templates/${encodeURIComponent(name)}`),
  /** Publish a template (`everyone`) or retire it (`operator`); the operator's account alone. */
  setTemplateAudience: (name: string, audience: TemplateListing["audience"]) =>
    request<{ status: "updated" | "unchanged"; audience: TemplateListing["audience"] }>(
      "PUT",
      `/templates/${encodeURIComponent(name)}/audience`,
      { audience },
    ),
  /** The operator's own name and notes of a template; a blank one is removed. */
  setTemplateLabels: (name: string, labels: { label: string; notes: string }) =>
    request<{ label: string | null; notes: string | null }>("PUT", `/templates/${encodeURIComponent(name)}/labels`, labels),
};

/** A 409 from start/stop/restart that the server marks `retry: true`. */
export function isRetryConflict(e: unknown): boolean {
  return e instanceof ApiError && e.status === 409 && e.body.retry === true;
}

export function errorText(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 409 && typeof e.body.status === "string") {
      return `The bot is ${String(e.body.status).replace(/_/g, " ")} right now — try again in a moment.`;
    }
    return e.message;
  }
  return e instanceof Error ? e.message : String(e);
}
