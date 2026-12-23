import type { ReactNode } from "react";
import { LangSwitch } from "../i18n/locale";
import { Buoy, Sea } from "./Sea";
import { Logo } from "./icons";

// The screens before there is an account to show: one calm sea with a frosted
// card standing in it. `brand` is for those outside the site's header, which
// carry the name and the language switch themselves.
export function AuthScene({ title, lead, brand, children }: { title: ReactNode; lead?: ReactNode; brand?: boolean; children?: ReactNode }) {
  return (
    <div className={`auth${brand ? " full" : ""}`}>
      <Sea height={2000} zero={400}>
        <Buoy x={0.14} y={400} size={34} bob />
        <Buoy x={0.86} y={400} size={22} paper bob delay={1.6} />
      </Sea>
      <div className="auth-body">
        {brand && (
          <div className="auth-brand">
            <Logo />
            <b>PBTB Console</b>
            <LangSwitch />
          </div>
        )}
        <div className="auth-card frost">
          <h1>{title}</h1>
          {lead && <p>{lead}</p>}
          {children}
        </div>
      </div>
    </div>
  );
}
