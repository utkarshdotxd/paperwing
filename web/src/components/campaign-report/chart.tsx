// SPDX-License-Identifier: AGPL-3.0-only

import { TableScroller } from "../table-scroller";

const W = 640;
const H = 160;
const COLOUR = { opens: "fill-accent", clicks: "fill-info" } as const;

type Series = { label: string; color: keyof typeof COLOUR; values: number[] };

/**
 * Grouped bars as inline SVG, with a table of the same figures beneath: the picture is for the
 * eye, the table is what a screen reader, a keyboard and a copy-paste get. A bucket of zero draws
 * no bar but keeps its row. The width is fluid (`viewBox`), so a phone never scrolls the page.
 */
export function BarChart({
  title,
  series,
  labels,
  unit,
}: {
  title: string;
  series: Series[];
  labels: string[];
  unit: "hour" | "day";
}) {
  const top = Math.max(1, ...series.flatMap((s) => s.values));
  const slot = W / Math.max(1, labels.length);
  const bar = slot / (series.length + 1);
  return (
    <figure className="mt-4">
      <figcaption className="font-medium">
        {title} <span className="font-normal text-fg-muted">({unit === "day" ? "UTC days" : "your local time"})</span>
      </figcaption>
      <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={title} className="mt-2 h-auto w-full rounded-sm bg-sunken">
        {labels.map((_, i) =>
          series.map((s, j) => {
            const v = s.values[i] ?? 0;
            if (v === 0) return null;
            const h = (v / top) * (H - 8);
            return (
              <rect key={`${i}-${j}`} className={COLOUR[s.color]} x={i * slot + (j + 0.5) * bar} y={H - h} width={bar} height={h} />
            );
          }),
        )}
      </svg>
      <ul className="mt-2 flex gap-4 text-fg-muted">
        {series.map((s) => (
          <li key={s.label} className="flex items-center gap-2">
            <svg aria-hidden="true" width="12" height="12">
              <rect width="12" height="12" className={COLOUR[s.color]} />
            </svg>
            {s.label}
          </li>
        ))}
      </ul>
      <div className="mt-2 max-h-64 overflow-y-auto">
        <TableScroller label={`${title} as a table`}>
          <table className="w-full text-left">
            <caption className="sr-only">{title}</caption>
            <thead>
              <tr>
                <th scope="col" className="pe-4 font-medium">
                  {unit === "day" ? "Day" : "Hour"}
                </th>
                {series.map((s) => (
                  <th key={s.label} scope="col" className="pe-4 text-right font-medium">
                    {s.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {labels.map((l, i) => (
                <tr key={l} className="border-t border-border">
                  <th scope="row" className="py-1 pe-4 font-normal">
                    {l}
                  </th>
                  {series.map((s) => (
                    <td key={s.label} className="py-1 pe-4 text-right tabular-nums">
                      {s.values[i] ?? 0}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroller>
      </div>
    </figure>
  );
}
