// SPDX-License-Identifier: AGPL-3.0-only

import { type Report, percent } from "../../routes/campaign-model";
import { showInstant } from "../../routes/campaigns";
import { TableScroller } from "../table-scroller";

const NOT_COLLECTED = "Not collected";

/** The totals, all time: the date range below never changes them. */
export function Overview({ report: r }: { report: Report }) {
  const feedback = r.feedback_collected;
  // The six numbers a person opens this page for, large; everything else is the detail below.
  const key: [string, string | number][] = [
    ["Sent", r.sent],
    ["Open rate", percent(r.open_rate)],
    ["Click rate", percent(r.click_rate)],
    ["Bounce rate", percent(r.bounce_rate)],
    ["Spam complaint rate", feedback ? percent(r.complaint_rate) : NOT_COLLECTED],
    ["Unsubscribed", r.unsubscribed],
  ];
  const rows: [string, string | number][] = [
    ["Failed", r.failed],
    ["Bounced", r.bounced],
    ["Bounced after sending", feedback ? r.late_hard_bounces : NOT_COLLECTED],
    ["Soft bounces (temporary)", feedback ? r.soft_bounces : NOT_COLLECTED],
    ["Reported as spam", feedback ? r.complaints : NOT_COLLECTED],
    ["Opens and clicks by scanners, set aside", `${r.filtered_opens} and ${r.filtered_clicks}`],
    ["Opened (approximate)", r.unique_opens],
    ["Total opens", r.total_opens],
    ["Clicked", r.unique_clicks],
    ["Click-to-open rate", percent(r.click_to_open_rate)],
    ["Started sending", showInstant(r.launched_at)],
    ["Finished sending", showInstant(r.finished_at)],
  ];
  return (
    <>
      <p className="mt-6 text-fg-muted">All time, for the whole campaign.</p>
      <dl className="mt-3 grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-6">
        {key.map(([label, v]) => (
          <div key={label} className="rounded-lg border border-border bg-surface p-4 shadow-card">
            <dt className="text-sm text-fg-muted">{label}</dt>
            <dd
              className={
                "m-0 mt-1 tabular-nums " +
                (v === NOT_COLLECTED ? "text-base text-fg-muted" : "text-2xl font-semibold tracking-tight")
              }
            >
              {v}
            </dd>
          </div>
        ))}
      </dl>
      <dl className="mt-4 grid grid-cols-[1fr_auto] overflow-hidden rounded-lg border border-border bg-surface shadow-card">
        {rows.map(([label, v]) => (
          <div key={label} className="contents">
            <dt className="border-b border-border px-4 py-2.5 [div:last-child>&]:border-b-0">{label}</dt>
            <dd className="m-0 border-b border-border px-4 py-2.5 text-end tabular-nums [div:last-child>&]:border-b-0">{v}</dd>
          </div>
        ))}
      </dl>
      <p className="mt-3 text-sm text-fg-muted">
        Opens are approximate: some mail apps load every image, others load none. Rates are of the emails sent. "Not collected" means no feedback source is reading your relay yet, so late bounces and spam complaints are unknown, not zero.
      </p>
      <VariantTable variants={r.variants} />
    </>
  );
}

/** One row per variant; nothing for a campaign with a single one. */
export function VariantTable({ variants }: { variants: Report["variants"] }) {
  if (variants.length < 2) return null;
  return (
        <div className="mt-4">
          <TableScroller label="Variants table">
            <table className="w-full text-left">
              <caption className="pb-2 text-left font-medium">By variant</caption>
              <thead>
                <tr>
                  {["Variant", "Sent", "Opened", "Clicked", "Open rate", "Click rate"].map((h, i) => (
                    <th key={h} scope="col" className={`pe-4 font-medium${i > 0 ? " text-right" : ""}`}>
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {variants.map((v) => (
                  <tr key={v.variant} className="border-t border-border">
                    <th scope="row" className="py-1 pe-4 font-normal tabular-nums">
                      {v.variant + 1}
                    </th>
                    {[v.sent, v.unique_opens, v.unique_clicks, percent(v.open_rate), percent(v.click_rate)].map((x, i) => (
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
