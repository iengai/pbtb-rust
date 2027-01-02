import { useState } from "react";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import { ErrorBanner, Modal, PublicTitle, templateTitle } from "../components/ui";
import { exchangeLabel } from "../data/exchange";
import { byStatus } from "../data/status";
import { useLang, useT } from "../i18n/locale";

// What the dialogs need of a template: its id, its titles and the operator's own name for it.
export type TemplateRef = { name: string; title?: string | null; title_zh?: string | null; label?: string | null };

export function AudienceDialog({
  template,
  retire,
  onClose,
  onDone,
}: {
  template: TemplateRef;
  retire: boolean;
  onClose: () => void;
  onDone: (msg: string) => void;
}) {
  const t = useT();
  const { lang } = useLang();
  const action = useAction();
  const title = templateTitle(template, lang);
  const kind = retire ? "retire" : "publish";
  return (
    <Modal title={t.configs.audience.title[kind](title)} onClose={onClose}>
      <PublicTitle tpl={template} />
      <div className="banner">
        <div className="body">
          {t.configs.audience.body[kind]} {t.configs.audience.publicNote}
        </div>
      </div>
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        <button
          type="button"
          className={retire ? "btn danger solid" : "btn primary"}
          disabled={action.busy}
          onClick={() =>
            void action.run(async () => {
              await api.setTemplateAudience(template.name, retire ? "operator" : "everyone");
              onDone(t.configs.audience.done[kind](title));
            })
          }
        >
          {t.configs.audience[kind]}
        </button>
      </div>
    </Modal>
  );
}

export function ApplyDialog({
  template,
  onClose,
  onDone,
}: {
  template: TemplateRef;
  onClose: () => void;
  onDone: (msg: string) => void;
}) {
  const t = useT();
  const { lang } = useLang();
  const bots = useLoad(() => api.listBots(), "bots");
  const [botId, setBotId] = useState("");
  const [confirm, setConfirm] = useState(false);
  const action = useAction();
  const chosen = bots.data?.bots.find((b) => b.bot_id === botId);
  return (
    <Modal title={t.configs.apply.title(templateTitle(template, lang))} onClose={onClose}>
      <PublicTitle tpl={template} />
      <ErrorBanner error={bots.error} onRetry={bots.reload} />
      <div className="field">
        <label>{t.configs.apply.botLabel}</label>
        <select className="select" value={botId} onChange={(e) => setBotId(e.target.value)} disabled={!bots.data}>
          <option value="">{bots.data ? t.configs.apply.chooseBot : t.common.loading}</option>
          {byStatus(bots.data?.bots ?? []).map((b) => (
            <option key={b.bot_id} value={b.bot_id}>
              {b.name} · {exchangeLabel(b.exchange)} · {b.paper ? t.bots.paperBadge : t.bots.liveBadge}
            </option>
          ))}
        </select>
      </div>
      {chosen && (
        <div className="banner">
          <div className="body">{t.configs.apply.warning(chosen.name)}</div>
        </div>
      )}
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <div className="actions">
        <button type="button" className="btn ghost" onClick={onClose}>
          {t.common.cancel}
        </button>
        {!confirm ? (
          <button type="button" className="btn primary" disabled={!chosen} onClick={() => setConfirm(true)}>
            {t.configs.apply.proceed}
          </button>
        ) : (
          <button
            type="button"
            className="btn primary"
            disabled={action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.applyTemplate(botId, template.name);
                onDone(t.configs.apply.done(templateTitle(template, lang), chosen?.name ?? ""));
              })
            }
          >
            {t.configs.apply.applyTo(chosen?.name ?? "")}
          </button>
        )}
      </div>
    </Modal>
  );
}
