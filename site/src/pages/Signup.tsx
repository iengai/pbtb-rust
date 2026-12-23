import { Navigate, useNavigate } from "react-router-dom";
import { api } from "../api/client";
import { useAction } from "../api/hooks";
import { useAuth } from "../auth/AuthProvider";
import { AuthScene } from "../components/AuthScene";
import { ErrorBanner, Notice } from "../components/ui";
import { useT } from "../i18n/locale";

// A signed-in Google account that has no account here yet. Creating one is an
// explicit click, never a side effect of signing in: authenticating with
// Google is not, by itself, an account.
export function Signup() {
  const { session, reason, clearReason, signOut } = useAuth();
  const navigate = useNavigate();
  const action = useAction();
  const t = useT();
  if (!session) return <Navigate to="/" replace />;
  if (reason !== "unlinked") return <Navigate to="/bots" replace />;

  const who = session.claims.email ?? session.claims.sub ?? t.auth.signup.thisAccount;
  return (
    <AuthScene brand title={t.auth.signup.title} lead={t.auth.signup.lead(who)}>
      <Notice tone="info">
        <b>{t.auth.signup.whatTitle}</b>
        <div style={{ marginTop: 4 }}>{t.auth.signup.whatBody}</div>
      </Notice>
      <ErrorBanner error={action.error} onDismiss={action.clear} />
      <button
        type="button"
        className="btn lg primary"
        disabled={action.busy}
        onClick={() =>
          void action.run(async () => {
            await api.signup();
            clearReason();
            navigate("/bots", { replace: true });
          })
        }
      >
        {t.auth.signup.create}
      </button>
      <div className="fine">
        {t.auth.signup.notYou}{" "}
        <button type="button" className="btn link" onClick={signOut}>
          {t.auth.signup.signOut}
        </button>{" "}
        {t.auth.signup.andSignIn}
      </div>
    </AuthScene>
  );
}
