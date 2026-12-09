// SPDX-License-Identifier: AGPL-3.0-only

import { useState } from "react";

import { ALL_TIME, type Range, rangePresets } from "../../routes/campaign-model";
import { Button } from "../button";
import { Alert } from "../field";
import { Input } from "../input";

/** A `datetime-local` value (the viewer's clock) as an RFC 3339 instant; `null` when empty or not a date. */
const instant = (v: string): string | null => {
  const t = new Date(v).getTime();
  return v === "" || Number.isNaN(t) ? null : new Date(t).toISOString();
};

/**
 * The window the chart and the lists look at: All time, three presets ending at `now`, or two
 * instants of the viewer's own. It never touches the totals; the page says so beside them.
 */
export function RangeControl({ value, onChange, now }: { value: Range; onChange: (r: Range) => void; now: Date }) {
  const [custom, setCustom] = useState(value.from !== null || value.to !== null);
  const [label, setLabel] = useState(custom ? "Custom" : "All time");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [refusal, setRefusal] = useState<string | null>(null);

  const apply = () => {
    const f = instant(from);
    const t = instant(to);
    if (f !== null && t !== null && t < f) return setRefusal("The end of the range is before its start.");
    setRefusal(null);
    onChange({ from: f, to: t });
  };

  return (
    <div className="mt-4">
      <div role="group" aria-label="Date range" className="flex flex-wrap gap-2">
        {[...rangePresets.map((p) => p.label), "Custom"].map((l) => (
          <Button
            key={l}
            variant={label === l ? "solid" : "outline"}
            aria-pressed={label === l}
            onClick={() => {
              setLabel(l);
              setCustom(l === "Custom");
              setRefusal(null);
              if (l !== "Custom") onChange((rangePresets.find((p) => p.label === l)?.range ?? (() => ALL_TIME))(now));
            }}
          >
            {l}
          </Button>
        ))}
      </div>
      {custom ? (
        <div className="mt-3 flex flex-wrap items-end gap-3">
          <label className="block font-medium">
            From
            <Input type="datetime-local" className="mt-1 block" value={from} onChange={(e) => setFrom(e.target.value)} />
          </label>
          <label className="block font-medium">
            To
            <Input type="datetime-local" className="mt-1 block" value={to} onChange={(e) => setTo(e.target.value)} />
          </label>
          <Button variant="solid" onClick={apply}>
            Apply range
          </Button>
        </div>
      ) : null}
      {refusal !== null ? <Alert>{refusal}</Alert> : null}
    </div>
  );
}
