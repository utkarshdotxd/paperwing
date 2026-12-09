// SPDX-License-Identifier: AGPL-3.0-only

import { useInfiniteQuery } from "@tanstack/react-query";

import { campaignProblem, campaignsKey, showInstant } from "../../routes/campaigns";
import { type Range, type RecipientKind } from "../../routes/campaign-model";
import type { CampaignSource } from "../../routes/campaign-source";
import { Button, buttonClass } from "../button";
import { ErrorState } from "../error-state";
import { Skeleton } from "../skeleton";
import { TableScroller } from "../table-scroller";

const EMPTY: Record<RecipientKind, string> = {
  opened: "Nobody has opened this campaign yet. Opens are approximate: some mail apps never load the tracking image.",
  clicked: "Nobody has clicked a link in this campaign yet.",
  bounced: "Nothing has bounced.",
  complained: "Nobody has reported this campaign as spam.",
  unsubscribed: "Nobody has unsubscribed from this campaign.",
};

const WHEN: Record<RecipientKind, string> = {
  opened: "First opened",
  clicked: "First clicked",
  bounced: "Bounced",
  complained: "Reported as spam",
  unsubscribed: "Unsubscribed",
};

/**
 * Who did it, newest first, a page at a time over the server's cursor. A new kind, variant, link
 * or range is a new list: it starts from the first page. A contact that has been erased still has
 * its row, with no address.
 */
export function RecipientList({
  ws,
  id,
  kind,
  variant,
  link,
  range,
  source,
  canExport,
}: {
  ws: string;
  id: string;
  kind: RecipientKind;
  variant?: number;
  link?: number;
  range: Range;
  source: CampaignSource;
  canExport: boolean;
}) {
  const q = { kind, ...(variant === undefined ? {} : { variant }), ...(link === undefined ? {} : { link }), range };
  const list = useInfiniteQuery({
    queryKey: [...campaignsKey(ws), id, "report", "recipients", kind, variant ?? null, link ?? null, range.from, range.to],
    initialPageParam: undefined as string | undefined,
    queryFn: async ({ pageParam }) => {
      const r = await source.recipients(ws, id, { ...q, ...(pageParam ? { cursor: pageParam } : {}) });
      if (!r.ok) throw new Error(campaignProblem(r.error, "The list could not be loaded."));
      return r.data;
    },
    getNextPageParam: (p) => p.next_cursor ?? undefined,
    retry: false,
    // Back to a range already seen starts again from the first page rather than showing its old pages.
    gcTime: 0,
  });
  const rows = list.data?.pages.flatMap((p) => p.data) ?? [];
  const many = new Set(rows.map((r) => r.variant)).size > 1;
  const detail = kind === "bounced" || kind === "complained" || rows.some((r) => r.detail !== null);
  const counted = kind === "opened" || kind === "clicked";

  return (
    <div className="mt-4">
      {canExport ? (
        <a href={source.csvUrl(ws, id, q)} download className={buttonClass("outline")}>
          Download CSV
        </a>
      ) : null}
      <div className="mt-4">
        {list.isPending ? (
          <Skeleton label="Loading the list" rows={3} />
        ) : list.isError ? (
          <ErrorState title="The list could not be loaded." onRetry={() => void list.refetch()}>
            {list.error.message}
          </ErrorState>
        ) : rows.length === 0 ? (
          <p>{range.from === null && range.to === null ? EMPTY[kind] : "Nothing in this date range."}</p>
        ) : (
          <>
            <TableScroller label={`${WHEN[kind]} table`}>
              <table className="w-full text-left">
                <caption className="sr-only">{WHEN[kind]}</caption>
                <thead>
                  <tr className="border-b border-border">
                    <th scope="col" className="pe-4 font-medium">
                      Email
                    </th>
                    {many ? (
                      <th scope="col" className="pe-4 font-medium">
                        Variant
                      </th>
                    ) : null}
                    <th scope="col" className="pe-4 font-medium">
                      {WHEN[kind]}
                    </th>
                    {counted ? (
                      <th scope="col" className="pe-4 text-right font-medium">
                        {kind === "opened" ? "Opens" : "Clicks"}
                      </th>
                    ) : null}
                    {detail ? (
                      <th scope="col" className="pe-4 font-medium">
                        {kind === "bounced" || kind === "complained" ? "Reason" : "Link"}
                      </th>
                    ) : null}
                  </tr>
                </thead>
                <tbody>
                  {rows.map((r) => (
                    <tr key={r.message_id} className="border-b border-border">
                      <td className="py-1 pe-4 wrap-anywhere">{r.email ?? "Erased contact"}</td>
                      {many ? <td className="py-1 pe-4 tabular-nums">{r.variant + 1}</td> : null}
                      <td className="py-1 pe-4 tabular-nums text-fg-muted">{showInstant(r.at)}</td>
                      {counted ? <td className="py-1 pe-4 text-right tabular-nums">{r.count}</td> : null}
                      {detail ? <td className="py-1 pe-4 wrap-anywhere">{r.detail ?? ""}</td> : null}
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableScroller>
            {list.hasNextPage ? (
              <div className="mt-4">
                <Button busy={list.isFetchingNextPage} onClick={() => void list.fetchNextPage()}>
                  Load more
                </Button>
              </div>
            ) : null}
          </>
        )}
      </div>
    </div>
  );
}
