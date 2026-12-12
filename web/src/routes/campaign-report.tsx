// SPDX-License-Identifier: AGPL-3.0-only

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams, useSearch } from "@tanstack/react-router";
import { useState } from "react";

import { Button } from "../components/button";
import { Devices } from "../components/campaign-report/devices";
import { Domains } from "../components/campaign-report/domains";
import { KindTab } from "../components/campaign-report/lists";
import { Links } from "../components/campaign-report/links";
import { Opens } from "../components/campaign-report/opens";
import { Overview } from "../components/campaign-report/overview";
import { RangeControl } from "../components/campaign-report/range";
import { ReportTabs, type Tab } from "../components/campaign-report/tabs";
import { Problem } from "../components/campaign-editor/section";
import { ErrorState } from "../components/error-state";
import { Skeleton } from "../components/skeleton";
import { atLeast } from "../lib/roles";
import { ALL_TIME, type Range } from "./campaign-model";
import { campaignSource } from "./campaign-source";
import { campaignProblem, campaignsKey } from "./campaigns";
import { useWorkspace } from "./workspace-layout";

/** `HH:MM:SS` on the viewer's clock: when this screen last read the report. */
const clock = new Intl.DateTimeFormat("en-GB", { timeStyle: "medium" });

/**
 * What a campaign did, as the server counts it: asked for when the page opens and on Refresh,
 * never on a timer. The totals are all time; the date range only narrows the chart and the lists.
 * The CSV control is for an admin: the server refuses anyone else.
 */
export default function CampaignReportPage() {
  const { workspace } = useWorkspace();
  const { campaignId } = useParams({ from: "/w/$slug/campaigns/$campaignId/report" });
  const { tab } = useSearch({ from: "/w/$slug/campaigns/$campaignId/report" });
  const qc = useQueryClient();
  const ws = workspace?.id ?? "";
  const source = campaignSource;
  const [range, setRange] = useState<Range>(ALL_TIME);
  const [now] = useState(() => new Date());

  const campaign = useQuery({
    queryKey: [...campaignsKey(ws), campaignId],
    enabled: workspace !== null,
    queryFn: async () => {
      const r = await source.get(ws, campaignId);
      if (!r.ok) throw new Error(campaignProblem(r.error, "The campaign could not be loaded."));
      return r.data;
    },
    retry: false,
  });
  const launched = campaign.data?.launched_at != null;
  const report = useQuery({
    // The workspace is in the key: one workspace's report never answers for another's.
    queryKey: [...campaignsKey(ws), campaignId, "report"],
    enabled: workspace !== null && launched,
    queryFn: async () => {
      const r = await source.report(ws, campaignId);
      if (!r.ok) throw r.error;
      return r.data;
    },
    retry: false,
  });
  if (!workspace) return null;
  const canExport = atLeast(workspace.role, "admin");
  const active: Tab = tab;
  const r = report.data;
  const refreshing = report.isFetching || qc.isFetching({ queryKey: [...campaignsKey(ws), campaignId, "report"] }) > 0;

  return (
    <section className="mt-8">
      {campaign.isPending ? (
        <Skeleton label="Loading the report" rows={3} />
      ) : campaign.data === undefined ? (
        <ErrorState title="The campaign could not be loaded." onRetry={() => void campaign.refetch()}>
          {campaign.error.message}
        </ErrorState>
      ) : (
        <>
          <p>
            <Link to="/w/$slug/campaigns/$campaignId" params={{ slug: workspace.slug, campaignId }} className="text-accent-text underline">
              Back to the campaign
            </Link>
          </p>
          <h2 className="mt-2 text-2xl font-semibold wrap-anywhere">Report: {campaign.data.name}</h2>
          {!launched ? (
            <p className="mt-4">This campaign has not started sending, so it has no report yet.</p>
          ) : (
            <>
              <ReportTabs slug={workspace.slug} campaignId={campaignId} active={active} />
              {report.isError ? (
                <Problem error={report.error} slug={workspace.slug} templates={[]} />
              ) : r === undefined ? (
                <p className="mt-4 text-fg-muted">Loading the report…</p>
              ) : (
                <>
                  {/* Always mounted, so its choice survives a visit to Overview or Domains. */}
                  <div hidden={active === "overview" || active === "domains" || active === "devices"}>
                    <RangeControl value={range} onChange={setRange} now={now} />
                  </div>
                  {active === "overview" ? <Overview report={r} /> : null}
                  {active === "domains" ? <Domains ws={ws} id={campaignId} source={source} /> : null}
                  {active === "devices" ? <Devices ws={ws} id={campaignId} /> : null}
                  {active !== "overview" && active !== "domains" && active !== "devices" ? (
                    <>
                      {active === "opens" ? (
                        <Opens ws={ws} id={campaignId} report={r} range={range} source={source} canExport={canExport} />
                      ) : null}
                      {active === "links" ? (
                        <Links ws={ws} id={campaignId} report={r} range={range} source={source} canExport={canExport} />
                      ) : null}
                      {active === "bounces" ? (
                        <KindTab ws={ws} id={campaignId} kind="bounced" range={range} source={source} canExport={canExport} />
                      ) : null}
                      {active === "complaints" ? (
                        <KindTab ws={ws} id={campaignId} kind="complained" range={range} source={source} canExport={canExport} collected={r.feedback_collected} />
                      ) : null}
                      {active === "unsubscribes" ? (
                        <KindTab ws={ws} id={campaignId} kind="unsubscribed" range={range} source={source} canExport={canExport} />
                      ) : null}
                    </>
                  ) : null}
                </>
              )}
              <div className="mt-6 flex items-center gap-3">
                <Button
                  busy={refreshing}
                  onClick={() => (refreshing ? undefined : void qc.invalidateQueries({ queryKey: [...campaignsKey(ws), campaignId, "report"] }))}
                >
                  Refresh
                </Button>
                {r !== undefined && !report.isError ? (
                  <span className="text-fg-muted">As of {clock.format(report.dataUpdatedAt)}</span>
                ) : null}
              </div>
            </>
          )}
        </>
      )}
    </section>
  );
}
