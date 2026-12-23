import { type FormEvent, useState } from "react";
import { useNavigate } from "react-router-dom";
import { api, ApiError } from "../api/client";
import { useAction } from "../api/hooks";
import { useNarrow } from "../chart/useWidth";
import { BackLink, Chain, Sea } from "../components/Sea";
import { ErrorBanner } from "../components/ui";
import { EXCHANGES, type ExchangeId, exchangeLabel } from "../data/exchange";
import { useT } from "../i18n/locale";

// The three-step add flow: name and exchange, key, secret. The exchange
// decides what the two credentials are and is fixed for the bot's life. A 409
// for an existing name is shown as an overwrite confirmation and retried with
// `overwrite: true`.
export function AddBot() {
  const t = useT();
  const navigate = useNavigate();
  const narrow = useNarrow();
  const [step, setStep] = useState(0);
  const [name, setName] = useState("");
  const [exchange, setExchange] = useState<ExchangeId>("bybit");
  const [apiKey, setApiKey] = useState("");
  const [secret, setSecret] = useState("");
  const [conflict, setConflict] = useState<string | null>(null);
  const action = useAction();

  const egress = import.meta.env.VITE_EGRESS_IP as string | undefined;
  const steps = [t.bots.add.steps.name, t.bots.add.steps.apiKey, t.bots.add.steps.secret];
  const creds = t.bots.add.creds[exchange];

  const submit = (overwrite: boolean) =>
    action.run(async () => {
      try {
        const r = await api.addBot({
          name: name.trim(),
          exchange,
          api_key: apiKey.trim(),
          secret_key: secret.trim(),
          ...(overwrite ? { overwrite: true } : {}),
        });
        navigate(`/bots/${encodeURIComponent(r.bot.bot_id)}`, { replace: true });
      } catch (e) {
        if (e instanceof ApiError && e.status === 409 && e.body.status === "already_exists") {
          setConflict(name.trim());
          return;
        }
        throw e;
      }
    });

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    if (step < 2) {
      setStep(step + 1);
      return;
    }
    void submit(false);
  };

  const canContinue =
    step === 0 ? name.trim().length > 0 : step === 1 ? apiKey.trim().length > 0 : secret.trim().length > 0;

  const height = narrow ? 330 : 380;
  const zero = narrow ? 200 : 240;

  return (
    <>
      <Sea
        height={height}
        zero={zero}
        over={
          <div className="over">
            <div className="lead wide">
              <div className="title">
                <BackLink to="/bots" label={t.common.backToBots} />
                <h1>{t.bots.add.title}</h1>
              </div>
              <div className="sub">{t.bots.add.lead}</div>
            </div>
          </div>
        }
      >
        {/* The steps as beads: those reached are solid, those ahead hollow. */}
        <Chain
          height={height}
          zero={zero}
          rise={narrow ? 36 : 56}
          links={steps.map((s, i) => ({ name: s, size: i === step ? 44 : 28, solid: i <= step, now: i === step }))}
        />
      </Sea>
      <div className="wrap">
        <form className="sheet" onSubmit={onSubmit}>
          <div className="form">
            <div className="field">
              <label htmlFor="bot-name">{t.bots.add.nameLabel}</label>
              {step === 0 ? (
                <input
                  id="bot-name"
                  className="input"
                  value={name}
                  onChange={(e) => {
                    setName(e.target.value);
                    setConflict(null);
                  }}
                  autoFocus
                  autoComplete="off"
                />
              ) : (
                <div className="input ro">
                  {name}
                </div>
              )}
            </div>
            <div className="field">
              <label htmlFor="bot-exchange">{t.bots.add.exchangeLabel}</label>
              {step === 0 ? (
                <select
                  id="bot-exchange"
                  className="select"
                  value={exchange}
                  onChange={(e) => {
                    setExchange(e.target.value as ExchangeId);
                    setApiKey("");
                    setSecret("");
                  }}
                >
                  {EXCHANGES.map((e) => (
                    <option key={e} value={e}>
                      {exchangeLabel(e)}
                    </option>
                  ))}
                </select>
              ) : (
                <div className="input ro">
                  {exchangeLabel(exchange)}
                </div>
              )}
              {step === 0 && (
                <div className="hint">
                  {t.bots.add.exchangeHint}
                </div>
              )}
            </div>
            {step >= 1 && (
              <div className="field">
                <label htmlFor="bot-key">{creds.keyLabel}</label>
                {step === 1 ? (
                  <input
                    id="bot-key"
                    className="input mono"
                    value={apiKey}
                    onChange={(e) => setApiKey(e.target.value)}
                    placeholder={creds.keyPlaceholder}
                    autoFocus
                    autoComplete="off"
                    spellCheck={false}
                  />
                ) : (
                  <div className="input ro mono">
                    {apiKey.slice(0, 4)}…{apiKey.slice(-4)}
                  </div>
                )}
                <div className="hint">
                  {creds.keyHint(
                    egress ? <span className="mono">{egress}</span> : t.bots.add.egressFallback,
                  )}
                </div>
              </div>
            )}
            {step >= 2 && (
              <div className="field">
                <label htmlFor="bot-secret">{creds.secretLabel}</label>
                <input
                  id="bot-secret"
                  className="input mono"
                  type="password"
                  value={secret}
                  onChange={(e) => setSecret(e.target.value)}
                  placeholder={creds.secretPlaceholder}
                  autoFocus
                  autoComplete="off"
                />
                <div className="hint">
                  {creds.secretHint}
                </div>
              </div>
            )}
            <div className="form-actions">
              <button
                type="button"
                className="btn ghost"
                onClick={() => (step === 0 ? navigate("/bots") : setStep(step - 1))}
                disabled={action.busy}
              >
                {t.common.back}
              </button>
              {conflict ? (
                <button type="button" className="btn primary" disabled={action.busy} onClick={() => void submit(true)}>
                  {t.bots.add.replaceKey}
                </button>
              ) : (
                <button type="submit" className="btn primary" disabled={!canContinue || action.busy}>
                  {step < 2 ? t.bots.continueLabel : t.bots.add.title}
                </button>
              )}
            </div>
          </div>
          {conflict && (
            <div className="banner">
              <div className="body">{t.bots.add.conflict(conflict)}</div>
            </div>
          )}
          <ErrorBanner error={action.error} onDismiss={action.clear} />
        </form>
      </div>
    </>
  );
}
