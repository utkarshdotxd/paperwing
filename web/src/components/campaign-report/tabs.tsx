// SPDX-License-Identifier: AGPL-3.0-only

import { Link } from "@tanstack/react-router";

export const TABS = ["overview", "opens", "links", "bounces", "complaints", "unsubscribes", "devices", "domains"] as const;
export type Tab = (typeof TABS)[number];

const LABEL: Record<Tab, string> = {
  overview: "Overview",
  opens: "Opens",
  links: "Links",
  bounces: "Bounces",
  complaints: "Complaints",
  unsubscribes: "Unsubscribes",
  devices: "Devices",
  domains: "Domains",
};

/** The tab is in the URL (`?tab=`), so one can be linked and a Refresh does not lose it. */
export function ReportTabs({ slug, campaignId, active }: { slug: string; campaignId: string; active: Tab }) {
  return (
    <nav aria-label="Report sections" className="mt-6 inline-flex max-w-full flex-wrap gap-1 rounded-full bg-sunken p-1">
      {TABS.map((t) => (
        <Link
          key={t}
          to="/w/$slug/campaigns/$campaignId/report"
          params={{ slug, campaignId }}
          search={{ tab: t }}
          replace
          aria-current={t === active ? "page" : undefined}
          className={`inline-flex min-h-8 items-center rounded-full px-3.5 no-underline ${
            t === active ? "bg-surface font-semibold text-fg shadow-card" : "font-medium text-fg-muted hover:text-fg"
          }`}
        >
          {LABEL[t]}
        </Link>
      ))}
    </nav>
  );
}
