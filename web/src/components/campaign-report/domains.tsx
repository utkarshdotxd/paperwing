// SPDX-License-Identifier: AGPL-3.0-only

import { useQuery } from "@tanstack/react-query";

import { campaignProblem, campaignsKey } from "../../routes/campaigns";
import type { CampaignSource } from "../../routes/campaign-source";
import { ErrorState } from "../error-state";
import { Skeleton } from "../skeleton";
import { TableScroller } from "../table-scroller";

/** `null` is a contact that has been erased since; `other` is everything past the ten busiest. */
const name = (d: string | null) => (d === null ? "Erased contacts" : d === "other" ? "Other domains" : d);

/** The ten busiest recipient domains. Fetched only when its tab opens. */
export function Domains({ ws, id, source }: { ws: string; id: string; source: CampaignSource }) {
  const q = useQuery({
    queryKey: [...campaignsKey(ws), id, "report", "domains"],
    queryFn: async () => {
      const r = await source.domains(ws, id);
      if (!r.ok) throw new Error(campaignProblem(r.error, "The domains could not be loaded."));
      return r.data;
    },
    retry: false,
  });
  if (q.isPending) return <Skeleton label="Loading the domains" rows={3} />;
  if (q.isError) {
    return (
      <ErrorState title="The domains could not be loaded." onRetry={() => void q.refetch()}>
        {q.error.message}
      </ErrorState>
    );
  }
  if (q.data.domains.length === 0) return <p className="mt-4">No emails have been sent, so there are no domains yet.</p>;
  return (
    <div className="mt-4">
      <TableScroller label="Domains table">
        <table className="w-full text-left">
          <caption className="pb-2 text-left font-medium">By recipient domain, all time</caption>
          <thead>
            <tr>
              {["Domain", "Sent", "Opened", "Clicked", "Bounced"].map((h, i) => (
                <th key={h} scope="col" className={`pe-4 font-medium${i > 0 ? " text-right" : ""}`}>
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {q.data.domains.map((d) => (
              <tr key={d.domain ?? "\u0000erased"} className="border-t border-border">
                <th scope="row" className="py-1 pe-4 font-normal wrap-anywhere">
                  {name(d.domain)}
                </th>
                {[d.sent, d.unique_opens, d.unique_clicks, d.bounced].map((x, i) => (
                  <td key={i} className="py-1 pe-4 text-right tabular-nums">
                    {x}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </TableScroller>
    </div>
  );
}
