// SPDX-License-Identifier: AGPL-3.0-only

import { useQuery } from "@tanstack/react-query";

import { type Range, type Report, percent } from "../../routes/campaign-model";
import { campaignProblem, campaignsKey } from "../../routes/campaigns";
import type { CampaignSource } from "../../routes/campaign-source";
import { ErrorState } from "../error-state";
import { Skeleton } from "../skeleton";
import { BarChart } from "./chart";
import { RecipientList } from "./recipients";

const day = new Intl.DateTimeFormat("en-GB", { dateStyle: "medium", timeZone: "UTC" });
// Hours are the viewer's own clock; a day is a UTC day, as the server buckets it.
const hour = new Intl.DateTimeFormat("en-GB", { dateStyle: "medium", timeStyle: "short" });

/** Totals (all time), the first opens and first clicks over time, and who opened. */
export function Opens({
  ws,
  id,
  report: r,
  range,
  source,
  canExport,
}: {
  ws: string;
  id: string;
  report: Report;
  range: Range;
  source: CampaignSource;
  canExport: boolean;
}) {
  const t = useQuery({
    queryKey: [...campaignsKey(ws), id, "report", "timeline", range.from, range.to],
    queryFn: async () => {
      const res = await source.timeline(ws, id, { range });
      if (!res.ok) throw new Error(campaignProblem(res.error, "The chart could not be loaded."));
      return res.data;
    },
    retry: false,
  });
  const figures: [string, string | number][] = [
    ["Emails sent", r.sent],
    ["Total opens", r.total_opens],
    ["Unique opens", r.unique_opens],
    ...(r.unique_opens > 0 ? ([["Average opens per opener", (r.total_opens / r.unique_opens).toFixed(1)]] as [string, string][]) : []),
    ["Open rate", percent(r.open_rate)],
  ];
  return (
    <>
      <p className="mt-4 text-fg-muted">Totals are all time; the date range below narrows the chart and the list.</p>
      <dl className="mt-2 grid grid-cols-[1fr_auto] gap-x-6 gap-y-1">
        {figures.map(([label, v]) => (
          <div key={label} className="contents">
            <dt>{label}</dt>
            <dd className="m-0 tabular-nums">{v}</dd>
          </div>
        ))}
      </dl>
      {t.isPending ? (
        <Skeleton label="Loading the chart" rows={2} />
      ) : t.isError ? (
        <ErrorState title="The chart could not be loaded." onRetry={() => void t.refetch()}>
          {t.error.message}
        </ErrorState>
      ) : t.data.buckets.every((b) => b.opens === 0 && b.clicks === 0) ? (
        <p className="mt-4">Nothing to chart yet: no opens or clicks have been recorded.</p>
      ) : (
        <BarChart
          title="First opens and first clicks"
          unit={t.data.bucket}
          labels={t.data.buckets.map((b) => (t.data.bucket === "day" ? day : hour).format(new Date(b.at)))}
          series={[
            { label: "First opens", color: "opens", values: t.data.buckets.map((b) => b.opens) },
            { label: "First clicks", color: "clicks", values: t.data.buckets.map((b) => b.clicks) },
          ]}
        />
      )}
      <h3 className="mt-6 font-medium">Who opened</h3>
      <RecipientList ws={ws} id={id} kind="opened" range={range} source={source} canExport={canExport} />
    </>
  );
}
