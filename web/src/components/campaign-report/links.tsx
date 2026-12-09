// SPDX-License-Identifier: AGPL-3.0-only

import { useState } from "react";

import { type Range, type Report, percent } from "../../routes/campaign-model";
import type { CampaignSource } from "../../routes/campaign-source";
import { Button } from "../button";
import { TableScroller } from "../table-scroller";
import { RecipientList } from "./recipients";

/** Clicks by link (all time), the most popular one marked, and a row's clickers on request. */
export function Links({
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
  const [picked, setPicked] = useState<{ variant: number; link: number; url: string } | null>(null);
  const many = r.variants.length > 1;
  // Most unique clicks; a tie goes to the lower (variant, link).
  const top = r.links.reduce<(typeof r.links)[number] | null>(
    (best, l) =>
      l.unique_clicks > 0 &&
      (best === null ||
        l.unique_clicks > best.unique_clicks ||
        (l.unique_clicks === best.unique_clicks && (l.variant < best.variant || (l.variant === best.variant && l.link < best.link))))
        ? l
        : best,
    null,
  );
  const clicks = r.links.reduce((n, l) => n + l.clicks, 0);
  const figures: [string, string][] = [
    ["Click rate", percent(r.click_rate)],
    ["Click-to-open rate", percent(r.click_to_open_rate)],
    ...(r.unique_opens > 0 ? ([["Clicks per open", (clicks / r.unique_opens).toFixed(2)]] as [string, string][]) : []),
  ];
  return (
    <>
      <p className="mt-4 text-fg-muted">Totals are all time; the date range below narrows the list of clickers.</p>
      <dl className="mt-2 grid grid-cols-[1fr_auto] gap-x-6 gap-y-1">
        {figures.map(([label, v]) => (
          <div key={label} className="contents">
            <dt>{label}</dt>
            <dd className="m-0 tabular-nums">{v}</dd>
          </div>
        ))}
      </dl>
      {r.links.length === 0 ? (
        <p className="mt-4">No tracked links in this campaign.</p>
      ) : (
        <div className="mt-4">
          <TableScroller label="Clicks by link table">
            <table className="w-full text-left">
              <caption className="pb-2 text-left font-medium">Clicks by link</caption>
              <thead>
                <tr>
                  {many ? (
                    <th scope="col" className="pe-4 font-medium">
                      Variant
                    </th>
                  ) : null}
                  <th scope="col" className="pe-4 font-medium">
                    Link
                  </th>
                  <th scope="col" className="pe-4 text-right font-medium">
                    Clicks
                  </th>
                  <th scope="col" className="pe-4 text-right font-medium">
                    Unique clicks
                  </th>
                  <th scope="col" className="font-medium">
                    <span className="sr-only">Clickers</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {r.links.map((l) => (
                  <tr key={`${l.variant}-${l.link}`} className="border-t border-border">
                    {many ? <td className="py-1 pe-4 tabular-nums">{l.variant + 1}</td> : null}
                    <td className="py-1 pe-4 wrap-anywhere">
                      {l.url}
                      {l === top ? <strong className="ms-2 text-accent-text">Most popular</strong> : null}
                    </td>
                    <td className="py-1 pe-4 text-right tabular-nums">{l.clicks}</td>
                    <td className="py-1 pe-4 text-right tabular-nums">{l.unique_clicks}</td>
                    <td className="py-1">
                      <Button
                        aria-label={`Show who clicked ${l.url}`}
                        aria-pressed={picked?.variant === l.variant && picked.link === l.link}
                        onClick={() => setPicked({ variant: l.variant, link: l.link, url: l.url })}
                      >
                        Who clicked
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroller>
        </div>
      )}
      {picked !== null ? (
        <>
          <h3 className="mt-6 font-medium wrap-anywhere">Who clicked {picked.url}</h3>
          <RecipientList
            ws={ws}
            id={id}
            kind="clicked"
            variant={picked.variant}
            link={picked.link}
            range={range}
            source={source}
            canExport={canExport}
          />
        </>
      ) : null}
    </>
  );
}
