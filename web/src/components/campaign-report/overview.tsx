// SPDX-License-Identifier: AGPL-3.0-only

import { type Report, percent } from "../../routes/campaign-model";
import { showInstant } from "../../routes/campaigns";
import { TableScroller } from "../table-scroller";

const NOT_COLLECTED = "Not collected";

/** The totals, all time: the date range below never changes them. */
export function Overview({ report: r }: { report: Report }) {
  const rows: [string, string | number][] = [
    ["Sent", r.sent],
    ["Failed", r.failed],
    ["Bounced", r.bounced],
    ["Bounce rate", percent(r.bounce_rate)],
    ["Bounced after sending", r.feedback_collected ? r.late_hard_bounces : NOT_COLLECTED],
    ["Soft bounces (temporary)", r.feedback_collected ? r.soft_bounces : NOT_COLLECTED],
    ["Reported as spam", r.feedback_collected ? r.complaints : NOT_COLLECTED],
    ["Spam complaint rate", r.feedback_collected ? percent(r.complaint_rate) : NOT_COLLECTED],
    ["Opens and clicks by scanners, set aside", `${r.filtered_opens} and ${r.filtered_clicks}`],
    ["Opened (approximate)", r.unique_opens],
    ["Total opens", r.total_opens],
    ["Open rate", percent(r.open_rate)],
    ["Clicked", r.unique_clicks],
    ["Click rate", percent(r.click_rate)],
    ["Click-to-open rate", percent(r.click_to_open_rate)],
    ["Unsubscribed", r.unsubscribed],
    ["Started sending", showInstant(r.launched_at)],
    ["Finished sending", showInstant(r.finished_at)],
  ];
  return (
    <>
      <p className="mt-4 text-fg-muted">All time, for the whole campaign.</p>
      <dl className="mt-2 grid grid-cols-[1fr_auto] gap-x-6 gap-y-1">
        {rows.map(([label, v]) => (
          <div key={label} className="contents">
            <dt>{label}</dt>
            <dd className="m-0 tabular-nums">{v}</dd>
          </div>
        ))}
      </dl>
      <p className="mt-2 text-fg-muted">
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
