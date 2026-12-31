import { useState } from "react";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { ShowcaseCandidate } from "../api/types";
import { ErrorBanner, Loading, Toast } from "../components/ui";
import { exchangeLabel, exchangeLink } from "../data/exchange";
import { useT } from "../i18n/locale";

// The operator's switchboard for the public showcase: every bot of their own
// with its exchange link and whether the page shows it. A switch writes the
// bot's public file at once and the showcase CDN serves it within half a
// minute; a bot with no collected curve yet appears once
// the collector has built one, within a day.
export function ManagePanel() {
  const t = useT();
  const me = useLoad(() => api.me(), "me");
  const operator = me.data?.role === "operator";
  const list = useLoad(
    () => (operator ? api.showcaseCandidates() : Promise.resolve(null)),
    operator ? "showcase:candidates" : "showcase:candidates:none",
  );
  const action = useAction();
  const [pending, setPending] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const bots = list.data?.bots ?? [];

  const flip = (b: ShowcaseCandidate) =>
    void action.run(async () => {
      setPending(b.bot_id);
      setNotice(null);
      try {
        const res = await api.setShowcase(b.bot_id, !b.public);
        if (res.public && res.published === false) setNotice(t.showcase.manage.noCurveYet(b.name));
        list.reload();
      } finally {
        setPending(null);
      }
    });

  return (
    <section className="manage">
      <h2>{t.showcase.manage.title}</h2>
      {me.data && !operator ? (
        <p>{t.showcase.manage.operatorOnly}</p>
      ) : (
        <>
          <p>
            {t.showcase.manage.lead}
            <br />
            {t.showcase.manage.note}
          </p>
          <ErrorBanner error={me.error} onRetry={me.reload} />
          <ErrorBanner error={list.error} onRetry={list.reload} />
          <ErrorBanner error={action.error} onDismiss={action.clear} />
          {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
          {(me.loading || list.loading) && !list.data && <Loading what={t.showcase.manage.loading} />}
          {list.data && bots.length === 0 && <p>{t.showcase.manage.empty}</p>}
          <div className="switches">
            {bots.map((b) => {
              const link = exchangeLink(b.public_url, b.exchange);
              return (
                <div key={b.bot_id}>
                  <div>
                    <b>{b.name}</b>
                    <span className="hint">
                      {exchangeLabel(b.exchange)} ·{" "}
                      {link ? (
                        <a href={link} target="_blank" rel="noopener noreferrer" title={link}>
                          {t.showcase.manage.link} ↗
                        </a>
                      ) : (
                        (b.public_url ?? t.showcase.manage.noLink)
                      )}
                    </span>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    className="switch"
                    aria-checked={b.public}
                    aria-label={t.showcase.manage.toggle(b.name)}
                    aria-busy={pending === b.bot_id}
                    disabled={action.busy}
                    onClick={() => flip(b)}
                  />
                </div>
              );
            })}
          </div>
        </>
      )}
    </section>
  );
}
