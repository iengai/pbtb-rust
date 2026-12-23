import { type ReactNode, useState } from "react";
import { api } from "../api/client";
import { useAction, useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import { useNarrow } from "../chart/useWidth";
import { Chain, Sea } from "../components/Sea";
import { ErrorBanner, Loading, Modal, Toast } from "../components/ui";
import { useT } from "../i18n/locale";

function maskId(id: string): string {
  if (id.length <= 5) return id;
  return `${id.slice(0, 3)}${"•".repeat(Math.max(3, id.length - 5))}${id.slice(-2)}`;
}

type Ticket = { token: string; url: string | null; expires_in: number };

export function Account() {
  const t = useT();
  const narrow = useNarrow();
  const { session, signOut } = useAuth();
  const me = useLoad(() => api.me(), "me");
  const bots = useLoad(() => api.listBots(), "bots");
  const [unbinding, setUnbinding] = useState(false);
  const [ticket, setTicket] = useState<Ticket | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const action = useAction();

  const egress = import.meta.env.VITE_EGRESS_IP as string | undefined;
  const google = me.data?.identities.find((it) => it.provider === "workos");

  if (!me.data) {
    return (
      <div className="wrap">
        <ErrorBanner error={me.error} onRetry={me.reload} />
        {me.loading && <Loading what={t.account.loading} />}
      </div>
    );
  }

  const telegram = me.data.telegram;
  const vip = t.account.summary.vip(me.data.vip_level);
  const count = bots.data ? t.account.summary.count(bots.data.bots.length) : "…";
  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setNotice(t.account.egress.copied);
    } catch {
      setNotice(t.account.egress.copyFailed);
    }
  };
  const height = narrow ? 420 : 460;
  const zero = narrow ? 290 : 310;

  return (
    <>
      <Sea
        height={height}
        zero={zero}
        over={
          <div className="over">
            <div className="lead wide">
              <h1>{telegram ? t.account.linked : t.account.unlinked}</h1>
              <div className="sub">{telegram ? t.account.linkedLead : t.account.unlinkedLead}</div>
            </div>
          </div>
        }
      >
        <Chain
          height={height}
          zero={zero}
          rise={narrow ? 70 : 110}
          links={[
            { name: "Google", note: t.account.signIn.role, size: 40, solid: true },
            { name: "PBTB", note: `${vip} · ${count}`, size: 56, solid: true },
            {
              name: "Telegram",
              note: telegram ? maskId(telegram) : ticket ? t.account.telegram.waiting : t.account.telegram.off,
              size: 40,
              solid: telegram != null,
            },
          ]}
        />
      </Sea>
      <div className="wrap">
        {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
        <ErrorBanner error={me.error} onRetry={me.reload} />
        {!unbinding && <ErrorBanner error={action.error} onDismiss={action.clear} />}
        <div className="two-col even">
          <section>
            <h2>{t.account.telegram.title}</h2>
            {telegram ? (
              <>
                <p className="lede">{t.account.telegram.lead}</p>
                <button type="button" className="btn danger" onClick={() => setUnbinding(true)}>
                  {t.account.telegram.unbind}
                </button>
              </>
            ) : ticket ? (
              <>
                <p className="lede">{t.account.telegram.ticketLead(Math.round(ticket.expires_in / 60))}</p>
                {!ticket.url && <div className="mono token">/start {ticket.token}</div>}
                <div className="btn-row">
                  {ticket.url && (
                    <a className="btn primary" href={ticket.url} target="_blank" rel="noreferrer">
                      {t.account.telegram.open}
                    </a>
                  )}
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      setTicket(null);
                      me.reload();
                    }}
                  >
                    {t.account.telegram.done}
                  </button>
                  <button type="button" className="btn ghost" onClick={() => setTicket(null)}>
                    {t.common.cancel}
                  </button>
                </div>
                <div className="hint" style={{ marginTop: 10 }}>
                  {ticket.url ? t.account.telegram.ifNotOpen : t.account.telegram.sendThis}
                </div>
              </>
            ) : (
              <>
                <p className="lede">{t.account.telegram.none}</p>
                <button
                  type="button"
                  className="btn primary"
                  disabled={action.busy}
                  onClick={() =>
                    void action.run(async () => {
                      setTicket(await api.bindTicket());
                    })
                  }
                >
                  {t.account.telegram.bind}
                </button>
              </>
            )}
          </section>
          <section>
            <h2>{t.account.egress.title}</h2>
            {egress ? (
              <div className="egress">
                <span>{egress}</span>
                <button type="button" className="btn" onClick={() => void copy(egress)}>
                  {t.account.egress.copy}
                </button>
              </div>
            ) : (
              <div className="egress">
                <span className="muted">{t.account.egress.unpublished}</span>
              </div>
            )}
            <p className="lede">{egress ? t.account.egress.hint : t.account.egress.askOperator}</p>
          </section>
          <section>
            <h2>{t.account.summary.title}</h2>
            <Row k={t.account.signIn.title}>Google · {session?.claims.email ?? google?.subject ?? "—"}</Row>
            <Row k={t.account.summary.id}>{maskId(me.data.user_id)}</Row>
            <Row k={t.account.summary.level}>{vip}</Row>
            <Row k={t.account.summary.bots}>{count}</Row>
            <div className="hint">{t.account.signIn.lead}</div>
          </section>
          <section>
            <h2>{t.account.session.title}</h2>
            <p className="lede">{t.account.session.lead}</p>
            <button type="button" className="btn" onClick={signOut}>
              {t.account.session.signOut}
            </button>
            <div className="hint" style={{ marginTop: 10 }}>
              {t.account.session.scopes(me.data.scopes.join(", ") || t.account.session.noScopes)}
            </div>
          </section>
        </div>
      </div>
      {unbinding && (
        <Modal title={t.account.unbind.title} onClose={() => setUnbinding(false)}>
          <div>{t.account.unbind.body}</div>
          <ErrorBanner error={action.error} onDismiss={action.clear} />
          <div className="actions">
            <button type="button" className="btn ghost" onClick={() => setUnbinding(false)}>
              {t.common.cancel}
            </button>
            <button
              type="button"
              className="btn danger solid"
              disabled={action.busy}
              onClick={() =>
                void action.run(async () => {
                  await api.unbindTelegram();
                  setUnbinding(false);
                  me.reload();
                })
              }
            >
              {t.account.telegram.unbind}
            </button>
          </div>
        </Modal>
      )}
    </>
  );
}

function Row({ k, children }: { k: string; children: ReactNode }) {
  return (
    <div className="metric-row">
      <span className="muted">{k}</span>
      <span>{children}</span>
    </div>
  );
}
