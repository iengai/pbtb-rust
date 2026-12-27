import { type ReactNode, useState } from "react";
import { api } from "../api/client";
import { useLoad } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import { useNarrow } from "../chart/useWidth";
import { Chain, Sea } from "../components/Sea";
import { ErrorBanner, Loading, Toast } from "../components/ui";
import { useT } from "../i18n/locale";

function maskId(id: string): string {
  if (id.length <= 5) return id;
  return `${id.slice(0, 3)}${"•".repeat(Math.max(3, id.length - 5))}${id.slice(-2)}`;
}

export function Account() {
  const t = useT();
  const narrow = useNarrow();
  const { session, signOut } = useAuth();
  const me = useLoad(() => api.me(), "me");
  const bots = useLoad(() => api.listBots(), "bots");
  const [notice, setNotice] = useState<string | null>(null);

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
              note: telegram ? maskId(telegram) : t.account.telegram.off,
              size: 40,
              solid: telegram != null,
            },
          ]}
        />
      </Sea>
      <div className="wrap">
        {notice && <Toast text={notice} onClose={() => setNotice(null)} />}
        <ErrorBanner error={me.error} onRetry={me.reload} />
        <div className="two-col even">
          <section>
            <h2>{t.account.telegram.title}</h2>
            <p className="lede">{telegram ? t.account.telegram.lead : t.account.telegram.none}</p>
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
