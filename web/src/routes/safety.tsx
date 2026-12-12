// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { api, problemText } from "../api/client";
import { Button } from "../components/button";
import { Checkbox } from "../components/checkbox";
import { ErrorState } from "../components/error-state";
import { Alert, Field } from "../components/field";
import { Skeleton } from "../components/skeleton";
import { atLeast } from "../lib/roles";
import { useWorkspace } from "./workspace-layout";

const KNOWN = { "insufficient-role": "Your role cannot change the limits. It takes admin." };

/** The limits that pause a campaign by itself. A member sees them; an admin changes them. */
export default function Safety() {
  const { workspace } = useWorkspace();
  if (!workspace) return null;
  return <Page ws={workspace.id} canEdit={atLeast(workspace.role, "admin")} />;
}

function Page({ ws, canEdit }: { ws: string; canEdit: boolean }) {
  const qc = useQueryClient();
  const limits = useQuery({
    queryKey: ["safety", ws],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/safety", {
        params: { path: { workspace_id: ws } },
      });
      if (!data) throw new Error(problemText(error, KNOWN, "The limits could not be loaded."));
      return data;
    },
    retry: false,
  });
  const [fields, setFields] = useState<Record<string, string>>({});
  const save = useMutation({
    mutationFn: async (body: { auto_pause: boolean; min_sample: number; max_complaint_rate: number; max_hard_bounce_rate: number }) => {
      const { data, error } = await api.PUT("/api/v1/workspaces/{workspace_id}/safety", {
        params: { path: { workspace_id: ws } },
        body,
      });
      if (!data) {
        const errs = (error as { errors?: { field: string; message: string }[] } | undefined)?.errors;
        if (errs?.length) {
          setFields(Object.fromEntries(errs.map((e) => [e.field, e.message])));
          throw new Error("Some limits are out of range.");
        }
        throw new Error(problemText(error, KNOWN, "The limits could not be saved."));
      }
      return data;
    },
    onSuccess: async () => {
      setFields({});
      await qc.invalidateQueries({ queryKey: ["safety", ws] });
    },
  });

  return (
    <section className="mt-8">
      <h2 className="text-2xl font-semibold">Sending limits</h2>
      <p className="mt-2 text-fg-muted">
        A campaign that goes over a limit is paused by itself, once, and you are told. Resume it when you have found the cause;
        it will not be paused automatically again.
      </p>
      {limits.isPending ? (
        <Skeleton label="Loading the limits" rows={3} />
      ) : limits.isError ? (
        <ErrorState title="The limits could not be loaded." onRetry={() => void limits.refetch()}>
          {limits.error.message}
        </ErrorState>
      ) : (
        <form
          className="card mt-6 max-w-md rounded-lg border border-border bg-surface p-6 shadow-card"
          noValidate
          key={JSON.stringify(limits.data)}
          onSubmit={(e) => {
            e.preventDefault();
            const f = new FormData(e.currentTarget);
            save.mutate({
              auto_pause: f.get("auto_pause") === "on",
              min_sample: Number(f.get("min_sample")),
              max_complaint_rate: Number(f.get("max_complaint_rate")),
              max_hard_bounce_rate: Number(f.get("max_hard_bounce_rate")),
            });
          }}
        >
          <label className="flex items-center gap-2 font-medium">
            <Checkbox name="auto_pause" defaultChecked={limits.data.auto_pause} disabled={!canEdit} />
            Pause a campaign automatically
          </label>
          <Field
            id="sf-sample"
            label="Judge a campaign after this many emails"
            name="min_sample"
            type="number"
            min={100}
            max={1000000}
            step={1}
            required
            disabled={!canEdit}
            defaultValue={limits.data.min_sample}
            error={fields["min_sample"]}
            hint="Below this, a few bounces or complaints say nothing yet."
          />
          <Field
            id="sf-complaint"
            label="Spam complaints, % of emails sent"
            name="max_complaint_rate"
            type="number"
            min={0.001}
            max={100}
            step="any"
            required
            disabled={!canEdit}
            defaultValue={limits.data.max_complaint_rate}
            error={fields["max_complaint_rate"]}
            hint="Mailbox providers ask for under 0.3%."
          />
          <Field
            id="sf-bounce"
            label="Hard bounces, % of addresses mailed"
            name="max_hard_bounce_rate"
            type="number"
            min={0.001}
            max={100}
            step="any"
            required
            disabled={!canEdit}
            defaultValue={limits.data.max_hard_bounce_rate}
            error={fields["max_hard_bounce_rate"]}
            hint="Addresses that no longer exist. Relays start to act on a sender above about 5%."
          />
          {save.isError ? <Alert>{save.error.message}</Alert> : null}
          {save.isSuccess ? (
            <p role="status" className="mt-3">
              Saved.
            </p>
          ) : null}
          {canEdit ? (
            <div className="mt-4">
              <Button type="submit" busy={save.isPending}>
                Save limits
              </Button>
            </div>
          ) : (
            <p className="mt-4 text-fg-muted">Only an admin can change the limits.</p>
          )}
        </form>
      )}
    </section>
  );
}
