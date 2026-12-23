import { useEffect, useRef, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router-dom";
import { api, AuthRefused } from "../api/client";
import { useAuth } from "../auth/AuthProvider";
import { completeLogin } from "../auth/oauth";
import { AuthScene } from "../components/AuthScene";
import { Notice } from "../components/ui";
import { useT } from "../i18n/locale";

// The OAuth redirect target: trades the code for a token, then asks the API
// who the token is before showing anything — a verified token with no account
// belongs on the signup page, not on an empty bot list.
export function Callback() {
  const { search } = useLocation();
  const navigate = useNavigate();
  const { adopt, refuse } = useAuth();
  const t = useT();
  const [error, setError] = useState<string | null>(null);
  const ran = useRef(false);

  useEffect(() => {
    if (ran.current) return; // StrictMode mounts twice; the code is single-use
    ran.current = true;
    (async () => {
      try {
        const session = await completeLogin(search);
        adopt(session);
        await api.me();
        navigate("/bots", { replace: true });
      } catch (e) {
        if (e instanceof AuthRefused) {
          refuse(e.kind);
          navigate(e.kind === "unlinked" ? "/signup" : "/", { replace: true });
          return;
        }
        setError(e instanceof Error ? e.message : String(e));
      }
    })();
  }, [search, adopt, refuse, navigate]);

  if (!error) return <AuthScene brand title={t.auth.completing} />;
  return (
    <AuthScene brand title={t.auth.callbackFailed}>
      <Notice>{error}</Notice>
      <Link to="/" className="btn lg primary">
        {t.auth.backToSignIn}
      </Link>
    </AuthScene>
  );
}
