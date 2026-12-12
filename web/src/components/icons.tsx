// SPDX-License-Identifier: AGPL-3.0-only

import type { ReactNode, SVGProps } from "react";

/**
 * The few icons the shell needs: 24px grid, 1.75 stroke, round caps, the look of SF Symbols. Drawn
 * here, not a package: no dependency, no request, and `currentColor` so a theme change is free.
 * They are decoration. The word beside each one is the name, so they are `aria-hidden`.
 */
const PATHS = {
  logo: <path d="M3 5.5 21 3l-5.2 17.2-4.1-5.6L3 11.4l18-8.4M11.7 14.6 21 3" />,
  contacts: (
    <>
      <circle cx="9" cy="8" r="3.25" />
      <path d="M2.8 19.5c.6-3.3 3.1-5 6.2-5s5.6 1.7 6.2 5" />
      <path d="M16.5 4.9a3.25 3.25 0 0 1 0 6.2M18.2 14.8c1.7.6 2.7 2 3 4.2" />
    </>
  ),
  lists: <path d="M8.5 6.5H20M8.5 12H20M8.5 17.5H20M4 6.5h.01M4 12h.01M4 17.5h.01" />,
  segments: <path d="M3.5 5h17l-6.5 7.6V19l-4 1.5v-7.9z" />,
  tags: (
    <>
      <path d="M3.5 12.2V4.5a1 1 0 0 1 1-1h7.7a1 1 0 0 1 .7.3l7.4 7.4a1 1 0 0 1 0 1.4l-7.7 7.7a1 1 0 0 1-1.4 0L3.8 12.9a1 1 0 0 1-.3-.7z" />
      <circle cx="8" cy="8" r="1.2" />
    </>
  ),
  fields: <path d="M4 7h10M18 7h2M4 17h2M10 17h10M14 4v6M6 14v6" />,
  forms: (
    <>
      <rect x="4" y="3.5" width="16" height="17" rx="2.5" />
      <path d="M8 8.5h8M8 12.5h8M8 16.5h4" />
    </>
  ),
  import: <path d="M12 3.5v11M7.5 10.5 12 15l4.5-4.5M4.5 19.5h15" />,
  suppress: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="m6 6 12 12" />
    </>
  ),
  relays: (
    <>
      <rect x="3.5" y="4" width="17" height="6.5" rx="2" />
      <rect x="3.5" y="13.5" width="17" height="6.5" rx="2" />
      <path d="M7.5 7.25h.01M7.5 16.75h.01" />
    </>
  ),
  domains: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M3.5 12h17M12 3.5c2.4 2.4 3.6 5.2 3.6 8.5S14.4 18.1 12 20.5M12 3.5C9.6 5.9 8.4 8.7 8.4 12s1.2 6.1 3.6 8.5" />
    </>
  ),
  templates: (
    <>
      <rect x="3.5" y="4" width="17" height="16" rx="2.5" />
      <path d="M3.5 9.5h17M9.5 9.5V20" />
    </>
  ),
  campaigns: <path d="m21 3.5-9.2 9.2M21 3.5l-6.2 17-3-7.8-7.8-3z" />,
  flows: <path d="M13 2.8 4.5 13.5h6.2l-1 7.7 8.8-11h-6.4z" />,
  brand: (
    <>
      <path d="M12 3.5a8.5 8.5 0 1 0 0 17c1.4 0 2-.9 2-1.8 0-1.4-1.4-1.6-1.4-3 0-1 .8-1.7 1.9-1.7H17a3.5 3.5 0 0 0 3.5-3.5C20.5 6.9 16.7 3.5 12 3.5z" />
      <path d="M7.5 11h.01M10 7.5h.01M14.5 7.5h.01" />
    </>
  ),
  members: (
    <>
      <circle cx="12" cy="8" r="3.5" />
      <path d="M5 20c.5-3.6 3.2-5.5 7-5.5s6.5 1.9 7 5.5" />
    </>
  ),
  feedback: <path d="M3 12h4l3-7.5 4 15 3-7.5h4" />,
  limits: (
    <>
      <path d="M12 3.5 4.5 6.3v5.4c0 4.4 3 7.5 7.5 8.8 4.5-1.3 7.5-4.4 7.5-8.8V6.3z" />
      <path d="m9 12 2.2 2.2L15.5 10" />
    </>
  ),
  keys: (
    <>
      <circle cx="8" cy="15.5" r="3.75" />
      <path d="m10.7 12.8 8.8-8.8M16 7.5l2.5 2.5M13.5 10l1.5 1.5" />
    </>
  ),
  webhooks: (
    <>
      <circle cx="7" cy="17" r="2.5" />
      <circle cx="17" cy="17" r="2.5" />
      <circle cx="12" cy="6.5" r="2.5" />
      <path d="M12 9v3.2l-3.8 3.3M14.5 17h-5M12 12.2l3.8 3.3" />
    </>
  ),
  audit: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 7.5V12l3 2" />
    </>
  ),
  account: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <circle cx="12" cy="10" r="3" />
      <path d="M6.2 18.2c1.2-2 3.2-3 5.8-3s4.6 1 5.8 3" />
    </>
  ),
  sun: (
    <>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4" />
    </>
  ),
  moon: <path d="M20 14.2A8.2 8.2 0 0 1 9.8 4a8.5 8.5 0 1 0 10.2 10.2z" />,
  search: (
    <>
      <circle cx="11" cy="11" r="6.5" />
      <path d="m16 16 4.5 4.5" />
    </>
  ),
  menu: <path d="M4 7h16M4 12h16M4 17h16" />,
  close: <path d="m6 6 12 12M18 6 6 18" />,
  signout: <path d="M14 4.5h4.5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1H14M10 8l-4 4 4 4M6 12h10" />,
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof PATHS;

export function Icon({ name, ...rest }: { name: IconName } & SVGProps<SVGSVGElement>) {
  return (
    <svg
      viewBox="0 0 24 24"
      width="20"
      height="20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      {...rest}
    >
      {PATHS[name]}
    </svg>
  );
}
