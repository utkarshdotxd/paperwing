// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, problemText } from "../../api/client";
import { Button } from "../button";
import { Alert, Field } from "../field";
import { SELECT } from "../../lib/ui";

/**
 * Let the numbers pick the A/B winner: after the test cohort has been out for some hours, the
 * variant with the better rate takes the rest. Shown to an admin while a test waits for its winner.
 */
export function AutoWinner({ ws, id }: { ws: string; id: string }) {
  const qc = useQueryClient();
  const key = ["auto-winner", ws, id];
  const path = { path: { workspace_id: ws, id } };
  const current = useQuery({
    queryKey: key,
    queryFn: async () => {
      const { data } = await api.GET("/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner", { params: path });
      return data ?? null;
    },
    retry: false,
  });
  const save = useMutation({
    mutationFn: async (body: { metric: string; wait_hours: number }) => {
      const { data, error } = await api.PUT("/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner", {
        params: path,
        body,
      });
      if (!data) throw new Error(problemText(error, {}, "That could not be saved."));
    },
    onSuccess: () => qc.invalidateQueries({ queryKey: key }),
  });
  const clear = useMutation({
    mutationFn: async () => {
      await api.DELETE("/api/v1/workspaces/{workspace_id}/campaigns/{id}/auto-winner", { params: path });
    },
    onSuccess: () => qc.invalidateQueries({ queryKey: key }),
  });
  if (current.isPending) return null;
  const on = current.data ?? null;
  return (
    <form
      className="mt-4"
      aria-label="Pick the winner automatically"
      key={JSON.stringify(on)}
      onSubmit={(e) => {
        e.preventDefault();
        const f = new FormData(e.currentTarget);
        save.mutate({ metric: String(f.get("metric")), wait_hours: Number(f.get("wait_hours")) });
      }}
    >
      <p className="m-0 font-medium">Or let the numbers choose</p>
      <p className="m-0 text-fg-muted">
        {on
          ? `On: the better rate of ${on.metric} wins, ${on.wait_hours} hour${on.wait_hours === 1 ? "" : "s"} after the test was sent.`
          : "Off: you pick by hand."}
      </p>
      <label className="mt-2 block font-medium" htmlFor="aw-metric">
        Compare by
      </label>
      <select id="aw-metric" name="metric" className={SELECT} defaultValue={on?.metric ?? "opens"}>
        <option value="opens">Opens</option>
        <option value="clicks">Clicks</option>
      </select>
      <Field
        id="aw-hours"
        label="Wait this many hours after the test was sent"
        name="wait_hours"
        type="number"
        min={1}
        max={168}
        required
        defaultValue={on?.wait_hours ?? 4}
      />
      {save.isError ? <Alert>{save.error.message}</Alert> : null}
      <div className="mt-3 flex gap-3">
        <Button type="submit" busy={save.isPending}>
          {on ? "Update" : "Turn on"}
        </Button>
        {on ? (
          <Button busy={clear.isPending} onClick={() => clear.mutate()}>
            Turn off
          </Button>
        ) : null}
      </div>
    </form>
  );
}
