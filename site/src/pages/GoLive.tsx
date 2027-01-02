import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api, ApiError } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import type { BotDetail, BotSummary } from "../api/types";
import type { Records } from "../data/family";
import { labelled, recordName } from "./TemplateFamily";
import { ErrorBanner, Loading, Modal, PublicTitle, Status, templateTitle } from "../components/ui";
import { isPbtbEngine } from "../data/runtime";
import { liveCandidates } from "../data/goLive";
import { statusOf } from "../data/status";
import { useLang, useT } from "../i18n/locale";

const NEW = "";

// A paper bot's strategy onto a real account: on a stopped live bot, which
// keeps its key and loses its config, or on a new bot with the key typed here.
// Either way the live bot is left switched off, and the paper bot goes on.
export function GoLiveDialog({
  bot,
  records,
  onClose,
  onMoved,
}: {
  bot: BotDetail;
  records: Records;
  onClose: () => void;
  onMoved: (live: BotSummary, notice: string) => void;
}) {
  const t = useT();
  const list = useLoad(() => api.listBots(), "bots:golive");
  // The bot id picked, NEW for a new bot, null until one is picked.
  const [target, setTarget] = useState<string | null>(null);
  const [name, setName] = useState(() => `${bot.name.replace(/[-_ ]?paper$/i, "") || bot.name}-live`);
  const [apiKey, setApiKey] = useState("");
  const [secret, setSecret] = useState("");
  const [leverage, setLeverage] = useState("");
  const [taken, setTaken] = useState<string | null>(null);
  // The picked bot whose present config is on screen: only that one may be replaced.
  const [seen, setSeen] = useState<string | null>(null);
  const action = useAction();
  const egress = import.meta.env.VITE_EGRESS_IP as string | undefined;
  const creds = t.bots.add.creds.bybit;
  // A passivbot config carries its own leverage; the self-built engine's does not.
  const asksLeverage = isPbtbEngine(bot.config?.engine);
  const lev = Number(leverage);
  const levOk = !asksLeverage || (Number.isInteger(lev) && lev >= 1 && lev <= 125);
  const { usable, busy } = liveCandidates(list.data?.bots ?? [], bot.exchange);
  const picked = usable.find((b) => b.bot_id === target);
  const targetOk =
    target === NEW ? name.trim() && apiKey.trim() && secret.trim() : picked !== undefined && seen === target;

  const onSeen = useCallback(() => setSeen(target), [target]);

  const pick = (id: string) => {
    setTarget(id);
    setSeen(null);
    action.clear();
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    void action.run(async () => {
      const lever = asksLeverage ? { leverage: lev } : {};
      if (picked) {
        const r = await api.goLive(bot.bot_id, { bot_id: picked.bot_id, ...lever });
        onMoved(r.bot, t.bots.goLive.replaced(r.bot.name));
        return;
      }
      try {
        const r = await api.goLive(bot.bot_id, {
          name: name.trim(),
          api_key: apiKey.trim(),
          secret_key: secret.trim(),
          ...lever,
        });
        onMoved(r.bot, t.bots.goLive.created(r.bot.name));
      } catch (err) {
        if (err instanceof ApiError && err.status === 409 && err.body.status === "already_exists") {
          setTaken(name.trim());
          return;
        }
        throw err;
      }
    });
  };

  const option = (id: string, label: string, b?: BotSummary, disabled = false) => (
    <label className="check" key={id} style={disabled ? { opacity: 0.6 } : undefined}>
      <input type="radio" name="live-target" checked={target === id} disabled={disabled} onChange={() => pick(id)} />
      <span style={{ flex: 1, minWidth: 0, overflowWrap: "anywhere" }}>{label}</span>
      {b && <Status status={statusOf(b)} />}
    </label>
  );

  return (
    <Modal title={t.bots.goLive.title(bot.name)} onClose={onClose}>
      <form className="form" onSubmit={submit}>
        <div style={{ fontSize: 14 }}>{t.bots.goLive.body}</div>
        <ErrorBanner error={list.error} onRetry={list.reload} />
        {!list.data && !list.error && <Loading what={t.bots.goLive.loading} />}
        {list.data && (
          <div className="field" role="radiogroup" aria-label={t.bots.goLive.targetLabel}>
            <div style={{ fontSize: 15, fontWeight: 500 }}>{t.bots.goLive.targetLabel}</div>
            {usable.map((b) => option(b.bot_id, b.name, b))}
            {option(NEW, t.bots.goLive.newBot)}
            {busy.map((b) => option(b.bot_id, b.name, b, true))}
            {busy.length > 0 && <div className="hint">{t.bots.goLive.busyHint}</div>}
          </div>
        )}
        {picked && <Replaced records={records} key={picked.bot_id} bot={picked} onSeen={onSeen} />}
        {target === NEW && (
          <>
            <div className="field">
              <label htmlFor="live-name">{t.bots.goLive.nameLabel}</label>
              <input
                id="live-name"
                className="input"
                value={name}
                onChange={(e) => {
                  setName(e.target.value);
                  setTaken(null);
                }}
                autoComplete="off"
              />
              {taken && (
                <div className="hint" style={{ color: "var(--down)" }}>
                  {t.bots.goLive.taken(taken)}
                </div>
              )}
            </div>
            <div className="field">
              <label htmlFor="live-key">{creds.keyLabel}</label>
              <input
                id="live-key"
                className="input mono"
                value={apiKey}
                onChange={(e) => setApiKey(e.target.value)}
                placeholder={creds.keyPlaceholder}
                autoComplete="off"
                spellCheck={false}
              />
              <div className="hint">
                {creds.keyHint(egress ? <span className="mono">{egress}</span> : t.bots.add.egressFallback)}{" "}
                {t.bots.goLive.accountHint}
              </div>
            </div>
            <div className="field">
              <label htmlFor="live-secret">{creds.secretLabel}</label>
              <input
                id="live-secret"
                className="input mono"
                type="password"
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
                placeholder={creds.secretPlaceholder}
                autoComplete="off"
              />
              <div className="hint">{creds.secretHint}</div>
            </div>
          </>
        )}
        {asksLeverage && target !== null && (
          <div className="field">
            <label htmlFor="live-leverage">{t.bots.detail.leverage}</label>
            <input
              id="live-leverage"
              className="input"
              inputMode="numeric"
              value={leverage}
              onChange={(e) => setLeverage(e.target.value)}
              placeholder="1–125"
              autoComplete="off"
            />
            <div className="hint">
              {t.bots.goLive.leverageHint} {t.bots.goLive.engineLimits}
            </div>
          </div>
        )}
        <ErrorBanner error={action.error} onDismiss={action.clear} />
        <div className="actions">
          <button type="button" className="btn ghost" onClick={onClose}>
            {t.common.cancel}
          </button>
          <button type="submit" className="btn primary" disabled={!targetOk || !levOk || action.busy}>
            {picked ? t.bots.goLive.replace(picked.name) : t.bots.goLive.submit}
          </button>
        </div>
      </form>
    </Modal>
  );
}

// What the picked bot loses, read fresh: the list does not carry configs.
function Replaced({ bot, records, onSeen }: { bot: BotSummary; records: Records; onSeen: () => void }) {
  const t = useT();
  const { lang } = useLang();
  const detail = useLoad(() => api.getBot(bot.bot_id), `golive:${bot.bot_id}`);
  const shown = detail.data !== null;
  useEffect(() => {
    if (shown) onSeen();
  }, [shown, onSeen]);
  if (!detail.data) {
    return detail.error ? (
      <ErrorBanner error={detail.error} onRetry={detail.reload} />
    ) : (
      <Loading what={t.bots.goLive.loadingConfig} />
    );
  }
  const config = detail.data.config;
  const record = records.get(config?.template_name ?? "");
  return (
    <div className="banner">
      <div className="body">
        <div>
          {config
            ? t.bots.goLive.replaces(bot.name, record ? recordName(record, lang) : templateTitle({ ...config, name: config.template_name }, lang))
            : t.bots.goLive.replacesNothing(bot.name)}
        </div>
        {record && <PublicTitle tpl={labelled(record)} />}
        <div style={{ marginTop: 8 }}>{t.bots.goLive.leftovers}</div>
      </div>
    </div>
  );
}
