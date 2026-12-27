import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { api, ApiError, AuthRefused } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { Alert as AlertItem } from "../api/types";
import { useLang, useT } from "../i18n/locale";
import { Alert } from "./icons";
import { ErrorBanner, relativeTime } from "./ui";

const POLL_MS = 60_000;
/** How long reads may keep failing before the page says so. */
const FAILING_MS = 10 * 60_000;

const usd = (v: number) => v.toLocaleString("en-US", { maximumFractionDigits: 0 });
/** A UTC day as the exchange counts it, whatever the reader's time zone. */
const utcDay = (sec: number) => new Date(sec * 1000).toISOString().slice(0, 10);

/** The alerts nobody has confirmed, above every page of a signed-in reader. */
export function AlertBar() {
  const t = useT();
  const { data, error, reload } = useLoad(api.alerts, "alerts", POLL_MS);
  const failing = useLasting(error !== null && !(error instanceof AuthRefused), FAILING_MS);
  if (!failing && !data?.alerts.length) return null;
  return (
    <section className="alerts" aria-label={t.alerts.label}>
      {failing && <p className="hint">{t.alerts.unavailable}</p>}
      {data?.alerts.map((a) => <Row key={a.id ?? a.kind} alert={a} onConfirmed={reload} />)}
    </section>
  );
}

/** Whether `on` has held for `ms` without a break. */
function useLasting(on: boolean, ms: number): boolean {
  const [lasted, setLasted] = useState(false);
  useEffect(() => {
    if (!on) return;
    const id = setTimeout(() => setLasted(true), ms);
    return () => {
      clearTimeout(id);
      setLasted(false);
    };
  }, [on, ms]);
  return lasted;
}

function Row({ alert, onConfirmed }: { alert: AlertItem; onConfirmed: () => void }) {
  const t = useT();
  const { busy, error, run, clear } = useAction();
  const { title, body } = useWords(alert);
  const id = alert.id;
  const label = alert.kind === "btc_above_average" && alert.review ? t.alerts.decided : t.alerts.confirm;
  const confirm = () =>
    run(async () => {
      try {
        await api.confirmAlert(id!);
      } catch (e) {
        // Confirmed in another tab, or its cause is gone: the list is what is out of date.
        if (!(e instanceof ApiError && e.status === 404)) throw e;
      }
      onConfirmed();
    });
  return (
    <>
      <div className="banner alert" role="alert">
        <div className="ico">
          <Alert />
        </div>
        <div className="body">
          <strong>{title}</strong>
          <p>
            {body}
            {alert.kind === "bot_down" && (
              <>
                {" "}
                <Link to={`/bots/${encodeURIComponent(alert.bot_id)}`}>{t.alerts.openBot}</Link>
              </>
            )}
          </p>
        </div>
        {id && (
          <button type="button" className="btn act" disabled={busy} onClick={confirm}>
            {busy ? t.alerts.confirming : label}
          </button>
        )}
      </div>
      <ErrorBanner error={error} onRetry={confirm} onDismiss={clear} />
    </>
  );
}

function useWords(alert: AlertItem): { title: string; body: string } {
  const { alerts: t } = useT();
  const { lang } = useLang();
  switch (alert.kind) {
    case "btc_above_average": {
      const since = utcDay(alert.since);
      const figures = t.figures(usd(alert.close), usd(alert.average));
      if (!alert.review) return { title: t.firstTitle, body: `${t.first(since, alert.days)} ${figures}` };
      const title = alert.ended ? t.reviewEndedTitle(alert.days) : t.reviewTitle(alert.days);
      return { title, body: `${t.review(since)} ${figures}` };
    }
    case "check_missing":
      return { title: t.missedTitle, body: t.missed(alert.last_day === null ? null : utcDay(alert.last_day)) };
    case "bot_down":
      return { title: t.downTitle(alert.name, alert.paper), body: t.down(relativeTime(alert.since, lang)) };
  }
}
