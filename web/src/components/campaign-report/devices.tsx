// SPDX-License-Identifier: AGPL-3.0-only

import { useQuery } from "@tanstack/react-query";

import { api, problemText } from "../../api/client";
import { campaignsKey } from "../../routes/campaigns";
import { ErrorState } from "../error-state";
import { Skeleton } from "../skeleton";
import { TableScroller } from "../table-scroller";

const TITLE: Record<string, string> = { desktop: "Desktop", mobile: "Phone", tablet: "Tablet", other: "Other" };

/** What the people who opened read the email on. Fetched only when its tab opens. */
export function Devices({ ws, id }: { ws: string; id: string }) {
  const q = useQuery({
    queryKey: [...campaignsKey(ws), id, "report", "devices"],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/campaigns/{id}/report/devices", {
        params: { path: { workspace_id: ws, id } },
      });
      if (!data) throw new Error(problemText(error, {}, "The devices could not be loaded."));
      return data;
    },
    retry: false,
  });
  if (q.isPending) return <Skeleton label="Loading the devices" rows={3} />;
  if (q.isError) {
    return (
      <ErrorState title="The devices could not be loaded." onRetry={() => void q.refetch()}>
        {q.error.message}
      </ErrorState>
    );
  }
  const d = q.data;
  if (d.opened === 0) return <p className="mt-4">Nobody has opened this campaign yet.</p>;
  return (
    <div className="mt-4">
      <p className="text-fg-muted">
        Counted from the first time each person opened or clicked. Mail apps that hide what they are, and opens from before this
        was recorded, are listed as not recorded. Where people are is not collected.
      </p>
      <Table caption="By device" rows={d.devices.map((r) => [TITLE[r.name] ?? r.name, r.unique_opens])} />
      <Table caption="By mail app or browser" rows={d.clients.map((r) => [r.name, r.unique_opens])} />
      {d.unrecorded > 0 ? <p className="mt-2 tabular-nums">Not recorded: {d.unrecorded}</p> : null}
    </div>
  );
}

function Table({ caption, rows }: { caption: string; rows: [string, number][] }) {
  return (
    <div className="mt-4">
      <TableScroller label={`${caption} table`}>
        <table className="w-full text-left">
          <caption className="pb-2 text-left font-medium">{caption}</caption>
          <thead>
            <tr>
              <th scope="col" className="pe-4 font-medium">
                Reader
              </th>
              <th scope="col" className="pe-4 text-right font-medium">
                Opened
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, n]) => (
              <tr key={name} className="border-t border-border">
                <th scope="row" className="py-1 pe-4 font-normal">
                  {name}
                </th>
                <td className="py-1 pe-4 text-right tabular-nums">{n}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </TableScroller>
    </div>
  );
}
