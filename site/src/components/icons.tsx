// Inline SVG icons. Stroke icons inherit `currentColor`.

import type { Status } from "../data/status";

type P = { size?: number };

const stroke = (size: number) => ({
  width: size,
  height: size,
  viewBox: "0 0 20 20",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.6,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  "aria-hidden": true,
});

export const Play = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M6 4l10 6-10 6z" />
  </svg>
);
export const Stop = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <rect x="5" y="5" width="10" height="10" rx="1.5" />
  </svg>
);
export const Restart = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M15.5 10a5.5 5.5 0 1 1-1.6-3.9M15.5 4v3h-3" />
  </svg>
);
export const External = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M8 5H5v10h10v-3M11 4h5v5M16 4l-7 7" />
  </svg>
);
export const Trash = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M4 6h12M8 6V4h4v2M6 6l1 10h6l1-10" />
  </svg>
);
export const Alert = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M10 3l8 14H2z M10 8v4M10 14.5v.5" />
  </svg>
);
export const Chevron = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M5 7.5l5 5 5-5" />
  </svg>
);
export const Check = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M4.5 10.5l3.5 3.5 7.5-8" />
  </svg>
);
export const Cross = ({ size = 16 }: P) => (
  <svg {...stroke(size)}>
    <path d="M5 5l10 10M15 5L5 15" />
  </svg>
);
/** The mark: a curve rising out of the water. */
export const Logo = ({ size = 28 }: P) => (
  <svg width={size} height={size} viewBox="0 0 28 28" aria-hidden="true">
    <circle cx="14" cy="14" r="14" fill="var(--logo-sky)" />
    <path d="M0 14h28a14 14 0 0 1-28 0z" fill="var(--logo-sea)" />
    <path d="M3 18c5 0 6-9 11-9s5 5 11 1" fill="none" stroke="var(--logo-line)" strokeWidth="2.4" />
  </svg>
);
export const Google = ({ size = 18 }: P) => (
  <svg width={size} height={size} viewBox="0 0 18 18" aria-hidden="true">
    <path fill="#4285F4" d="M17.64 9.2c0-.64-.06-1.25-.16-1.84H9v3.48h4.84a4.14 4.14 0 01-1.8 2.72v2.26h2.92c1.7-1.57 2.68-3.88 2.68-6.62z" />
    <path fill="#34A853" d="M9 18c2.43 0 4.47-.8 5.96-2.18l-2.92-2.26c-.8.54-1.84.86-3.04.86-2.34 0-4.32-1.58-5.03-3.7H.96v2.33A9 9 0 009 18z" />
    <path fill="#FBBC05" d="M3.97 10.72A5.4 5.4 0 013.68 9c0-.6.1-1.18.29-1.72V4.95H.96A9 9 0 000 9c0 1.45.35 2.83.96 4.05l3.01-2.33z" />
    <path fill="#EA4335" d="M9 3.58c1.32 0 2.5.45 3.44 1.35l2.58-2.58C13.46.9 11.43 0 9 0A9 9 0 00.96 4.95l3.01 2.33C4.68 5.16 6.66 3.58 9 3.58z" />
  </svg>
);

// A bot's state as a sign told apart by shape as well as colour. Starting and
// stopping share the spinner; the words beside it tell them apart.
export const StatusSign = ({ status, size = 26 }: P & { status: Status }) => (
  <svg className={`sign ${status}`} width={size} height={size} viewBox="0 0 26 26" fill="none" aria-hidden>
    {status === "running" && <circle className="halo" cx="13" cy="13" r="10" />}
    <circle className="disc" cx="13" cy="13" r="10" />
    {(status === "running" || status === "leaving") && <path className="glyph" d="M10.6 8.8v8.4l6.8-4.2z" />}
    {status === "leaving" && <rect className="flag" x="16.5" y="16.5" width="8" height="8" rx="2" />}
    {(status === "starting" || status === "stopping") && <path className="turn" d="M13 3a10 10 0 0 1 10 10" />}
    {status === "alarm" && <path className="bang" d="M13 7.6v6.4M13 17.9v.2" />}
    {status === "off" && <rect className="glyph" x="9.5" y="9.5" width="7" height="7" rx="1.2" />}
    {status === "unknown" && <circle className="glyph" cx="13" cy="13" r="1.8" />}
  </svg>
);
