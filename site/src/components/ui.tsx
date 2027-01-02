import { type ReactNode, useEffect } from "react";
import { Link as RouterLink } from "react-router-dom";
import { ApiError, AuthRefused, errorText } from "../api/client";
import type { Phase } from "../api/types";
import { type Lang, useLang, useT } from "../i18n/locale";
import type { Messages } from "../i18n/messages";
import type { Status as BotStatus } from "../data/status";
import { Alert, StatusSign } from "./icons";

const STATUS_TONE: Record<BotStatus, string> = {
  running: "ok",
  starting: "warn",
  stopping: "warn",
  alarm: "bad",
  leaving: "warn",
  off: "",
  unknown: "",
};

export function Status({ status }: { status: BotStatus }) {
  const t = useT();
  return (
    <span className={`status ${STATUS_TONE[status]}`}>
      <StatusSign status={status} />
      {t.bots.status[status]}
    </span>
  );
}

export function Pill({ tone, children }: { tone?: "ok" | "warn" | "bad"; children: ReactNode }) {
  return (
    <span className={`pill${tone ? ` ${tone}` : ""}`}>
      <i />
      {children}
    </span>
  );
}

export function Badge({ children }: { children: ReactNode }) {
  return <span className="badge">{children}</span>;
}

// Whether a bot trades real money on its exchange account or simulated fills.
export function AccountBadge({ paper }: { paper: boolean }) {
  const t = useT();
  return <span className={paper ? "badge" : "badge live"}>{paper ? t.bots.paperBadge : t.bots.liveBadge}</span>;
}

// A bot holding a template, as the catalogue names it: the account's own with its
// phase as the dot and its page behind it, a showcase bot with its public page.
// `paper`, where given, draws it as a real-money or a paper bot.
export type HolderBot = { key: string; name: string; to: string; phase?: Phase | null; mine: boolean; paper?: boolean };

/** What the two outlines of a bot's name mean. */
export function HolderKey() {
  const t = useT();
  return (
    <div className="holders key">
      <span className="holder real">{t.bots.liveBadge}</span>
      <span className="holder paper">{t.bots.paperBadge}</span>
    </div>
  );
}


function holderTone(phase: Phase | null | undefined): "ok" | "warn" | "off" {
  return phase === "running" ? "ok" : phase === "starting" || phase === "stopping" ? "warn" : "off";
}

export function HolderBots({ bots }: { bots: HolderBot[] }) {
  const t = useT();
  const kind = (b: HolderBot) => (b.paper == null ? null : b.paper ? t.bots.paperBadge : t.bots.liveBadge);
  return (
    <div className="holders">
      {bots.map((b) => (
        <RouterLink
          key={b.key}
          to={b.to}
          className={`holder${b.mine ? " mine" : ""}${b.paper == null ? "" : b.paper ? " paper" : " real"}`}
          title={kind(b) ?? undefined}
          aria-label={kind(b) ? `${b.name} (${kind(b)})` : undefined}
        >
          <i className={b.mine ? holderTone(b.phase) : "pub"} />
          {b.name}
        </RouterLink>
      ))}
    </div>
  );
}

export function Chips({ items, max, tight }: { items: string[]; max?: number; tight?: boolean }) {
  const shown = max && items.length > max ? items.slice(0, max) : items;
  const rest = items.length - shown.length;
  return (
    <div className={`chips${tight ? " tight" : ""}`}>
      {shown.map((c) => (
        <Badge key={c}>{c}</Badge>
      ))}
      {rest > 0 && <Badge>+{rest}</Badge>}
    </div>
  );
}

// The API's `{error}` text verbatim, except for the fetch failure the client
// makes itself (status 0) and a 409 naming the bot's current phase, both ours
// to translate. A retryable fault (503) offers a retry.
export function errorMessage(error: unknown, t: Messages): string {
  if (error instanceof ApiError && error.status === 0) return t.common.networkError;
  if (error instanceof ApiError && error.status === 403) {
    const b = error.body;
    if (b.error === "insufficient_level") return t.common.insufficientLevel(Number(b.required), Number(b.current));
    if (b.error === "quota_exceeded") return t.common.quotaExceeded(Number(b.limit));
  }
  if (error instanceof ApiError && error.status === 409 && typeof error.body.status === "string") {
    const status = error.body.status;
    const phase = (t.common.phase as Record<string, string>)[status] ?? status.replace(/_/g, " ");
    return t.common.busyConflict(phase);
  }
  return errorText(error);
}

export function ErrorBanner({
  error,
  onRetry,
  onDismiss,
}: {
  error: unknown;
  onRetry?: () => void;
  onDismiss?: () => void;
}) {
  const t = useT();
  if (!error) return null;
  // Refusals route to the login page; a banner would flash beneath it.
  if (error instanceof AuthRefused) return null;
  const retryable = error instanceof ApiError && error.retryable;
  return (
    <div className="banner error" role="alert">
      <div className="ico">
        <Alert />
      </div>
      <div className="body">{errorMessage(error, t)}</div>
      {retryable && onRetry && (
        <button type="button" className="btn act" onClick={onRetry}>
          {t.common.retry}
        </button>
      )}
      {!retryable && onDismiss && (
        <button type="button" className="btn ghost act" onClick={onDismiss}>
          {t.common.dismiss}
        </button>
      )}
    </div>
  );
}

export function Notice({ icon, children, tone }: { icon?: ReactNode; children: ReactNode; tone?: "info" }) {
  return (
    <div className={`banner${tone ? ` ${tone}` : ""}`}>
      {icon && <div className="ico">{icon}</div>}
      <div className="body">{children}</div>
    </div>
  );
}

/** What an action did, until the reader closes it. */
export function Toast({ text, onClose }: { text: string; onClose: () => void }) {
  const t = useT();
  return (
    <div className="toast" role="status">
      <span>{text}</span>
      <button type="button" onClick={onClose}>
        {t.common.dismiss}
      </button>
    </div>
  );
}

// `what` is already in the reader's language: the caller takes it from its own
// area of the catalog.
export function Loading({ what }: { what?: string }) {
  const t = useT();
  return <div className="msg">{what ? t.common.loadingWhat(what) : t.common.loading}</div>;
}

export function Modal({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="overlay" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={title}>
        <h2>{title}</h2>
        {children}
      </div>
    </div>
  );
}

export function relativeTime(sec: number | null | undefined, lang: Lang): string {
  if (!sec) return "—";
  const d = Math.max(0, Math.floor(Date.now() / 1000) - sec);
  const rtf = new Intl.RelativeTimeFormat(lang === "zh" ? "zh-CN" : "en", { numeric: "auto" });
  if (d < 60) return rtf.format(-d, "second");
  if (d < 3600) return rtf.format(-Math.floor(d / 60), "minute");
  if (d < 86400) return rtf.format(-Math.floor(d / 3600), "hour");
  return rtf.format(-Math.floor(d / 86400), "day");
}

// What to call a template on screen. A template is addressed by its id — an
// opaque `tpl-…` string, the S3 key and the URL — and read by its title, which
// is per-language data on the template itself. One published without a title
// has only its id to go by. `label` is the operator's own name for it, which
// only the operator's session holds.
export function templateTitle(
  tpl: { name?: string; title?: string | null; title_zh?: string | null; label?: string | null },
  lang: Lang,
): string {
  if (tpl.label) return tpl.label;
  const localized = lang === "zh" ? tpl.title_zh : tpl.title;
  return localized || tpl.title || tpl.name || "—";
}

/** The public title under the operator's own name for a template; null where the name on screen is the public one. */
export function publicTitle(tpl: Parameters<typeof templateTitle>[0], lang: Lang): string | null {
  const title = templateTitle({ ...tpl, label: null }, lang);
  return tpl.label && tpl.label !== title ? title : null;
}

export function PublicTitle({ tpl }: { tpl: Parameters<typeof templateTitle>[0] }) {
  const t = useT();
  const { lang } = useLang();
  const title = publicTitle(tpl, lang);
  return title && <div className="hint">{t.configs.family.publicTitle(title)}</div>;
}

// A template's engine line, from the version the API/backtest reports.
export function engineLabel(version: string | null | undefined): string {
  if (!version) return "—";
  return /^\d/.test(version) ? `v${version}` : version;
}

// A template's position class and lab generation, as badges beside its title.
// A template published without either shows neither.
export function TemplateTags({ tpl }: { tpl: { positions?: string | null; generation?: number | null } }) {
  const t = useT();
  const classes: Record<string, string> = t.configs.positions;
  return (
    <>
      {tpl.positions && <Badge>{classes[tpl.positions] ?? tpl.positions}</Badge>}
      {tpl.generation != null && <Badge>{t.configs.generation(tpl.generation)}</Badge>}
    </>
  );
}
