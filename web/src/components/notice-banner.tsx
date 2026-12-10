// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { api } from "../api/client";
import { Button } from "./button";

/**
 * What the product has to tell the workspace, above everything else: unread notices only. Without
 * the people reading it nothing changes, so a notice stays until it is marked read.
 */
export function NoticeBanner({ ws, slug }: { ws: string; slug: string }) {
  const qc = useQueryClient();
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
    <section aria-label="Notices" className="mt-4 rounded border border-border p-3">
      {unread.map((n) => (
        <div key={n.id} className="mb-2 last:mb-0">
          <p className="m-0 font-semibold">{n.title}</p>
          <p className="m-0 wrap-anywhere">{n.body}</p>
          {n.campaign_id ? (
            <Link
              className="text-accent-text underline"
              to="/w/$slug/campaigns/$campaignId/report"
              params={{ slug, campaignId: n.campaign_id }}
              search={{ tab: "overview" }}
            >
              Open the report
            </Link>
          ) : null}
        </div>
      ))}
      <Button busy={read.isPending} onClick={() => read.mutate()}>
        Mark as read
      </Button>
    </section>
  );
}
