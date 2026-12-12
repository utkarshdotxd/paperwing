// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";

import { api } from "../api/client";
import { Button } from "./button";

/**
 * What the product has to tell the workspace, above everything else: unread notices only. Without
 * the people reading it nothing changes, so a notice stays until it is marked read.
 */
export function NoticeBanner({ ws, slug }: { ws: string; slug: string }) {
  const qc = useQueryClient();
  const [all, setAll] = useState(false);
  const key = ["notices", ws];
  const notices = useQuery({
    queryKey: key,
    queryFn: async () => {
      const { data } = await api.GET("/api/v1/workspaces/{workspace_id}/notices", {
        params: { path: { workspace_id: ws } },
      });
      return data ?? null;
    },
    refetchInterval: 60_000,
    retry: false,
  });
  const read = useMutation({
    mutationFn: async () => {
      await api.POST("/api/v1/workspaces/{workspace_id}/notices/read", { params: { path: { workspace_id: ws } } });
    },
    onSuccess: () => qc.invalidateQueries({ queryKey: key }),
  });
  const unread = notices.data?.data.filter((n) => n.read_at === null) ?? [];
  if (unread.length === 0) return null;
  return (
    <section aria-label="Notices" className="mb-6 rounded-lg border border-border bg-surface shadow-card">
      <ul className="m-0 max-h-56 list-none divide-y divide-border overflow-y-auto p-0">
        {(all ? unread : unread.slice(0, 1)).map((n) => (
          <li key={n.id} className="flex gap-3 px-4 py-3">
            <span aria-hidden="true" className="mt-1.5 size-2 shrink-0 rounded-full bg-accent" />
            <div className="min-w-0 flex-1">
              <p className="m-0 font-semibold">{n.title}</p>
              <p className="m-0 text-sm text-fg-muted wrap-anywhere">{n.body}</p>
              {n.campaign_id ? (
                <Link
                  className="mt-1 inline-block text-sm font-medium text-accent-text"
                  to="/w/$slug/campaigns/$campaignId/report"
                  params={{ slug, campaignId: n.campaign_id }}
                  search={{ tab: "overview" }}
                >
                  Open the report
                </Link>
              ) : null}
            </div>
          </li>
        ))}
      </ul>
      <div className="flex flex-wrap items-center gap-2 border-t border-border px-4 py-2.5">
        <Button busy={read.isPending} onClick={() => read.mutate()}>
          Mark as read
        </Button>
        {unread.length > 1 ? (
          <Button variant="ghost" aria-expanded={all} onClick={() => setAll((a) => !a)}>
            {all ? "Show fewer" : `Show ${unread.length - 1} more`}
          </Button>
        ) : null}
      </div>
    </section>
  );
}
