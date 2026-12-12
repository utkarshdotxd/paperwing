// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";

import { api, problemText } from "../api/client";
import { Badge, type BadgeGlyph, type BadgeVariant } from "../components/badge";
import { Button } from "../components/button";
import { Dialog } from "../components/dialog";
import { EmptyState } from "../components/empty-state";
import { ErrorState } from "../components/error-state";
import { Alert, Field } from "../components/field";
import { Skeleton } from "../components/skeleton";
import { TableScroller } from "../components/table-scroller";
import { atLeast } from "../lib/roles";
import { showInstant } from "./campaigns";
import type { FlowSummary } from "./flow-model";
import { useWorkspace } from "./workspace-layout";

const link = "text-accent-text underline";
const th = "py-2 pe-3 text-start font-medium";

export const flowsKey = (ws: string) => ["flows", ws] as const;

const STATUS: Record<string, [string, BadgeVariant, BadgeGlyph]> = {
  draft: ["Draft", "neutral", "ring"],
  live: ["Live", "accent", "dot"],
  paused: ["Paused", "warning", "slash"],
  archived: ["Archived", "neutral", "slash"],
};

export function FlowStatus({ status }: { status: string }) {
  const [name, variant, glyph] = STATUS[status] ?? [status, "neutral", "ring"];
  return (
    <Badge variant={variant} glyph={glyph}>
      {name}
    </Badge>
  );
}

export const FLOW_PROBLEMS = {
  "insufficient-role": "Your role cannot do that. Editing takes editor; publishing, pausing and archiving take admin.",
  "not-found": "This flow no longer exists. It may have been deleted in another window.",
  "flow-name-taken": "Another flow already has that name.",
};

/** Automations: a trigger lets contacts in, steps run one after another. */
export default function Flows() {
  const { workspace } = useWorkspace();
  if (!workspace) return null;
  return <AllFlows ws={workspace.id} slug={workspace.slug} canCreate={atLeast(workspace.role, "editor")} />;
}

function AllFlows({ ws, slug, canCreate }: { ws: string; slug: string; canCreate: boolean }) {
  const [creating, setCreating] = useState(false);
  const flows = useQuery({
    queryKey: flowsKey(ws),
    queryFn: async () => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/flows", {
        params: { path: { workspace_id: ws } },
      });
      if (!data) throw new Error(problemText(error, FLOW_PROBLEMS, "The flows could not be loaded."));
      return data;
    },
    retry: false,
  });

  return (
    <section className="mt-8">
      <div className="flex flex-wrap items-baseline justify-between gap-3">
        <h2 className="text-2xl font-semibold">Automations</h2>
        {canCreate ? (
          <Button variant="solid" onClick={() => setCreating(true)}>
            New flow
          </Button>
        ) : null}
      </div>
      <div className="mt-4">
        {flows.isPending ? (
          <Skeleton label="Loading flows" rows={4} />
        ) : flows.isError ? (
          <ErrorState title="The flows could not be loaded." onRetry={() => void flows.refetch()}>
            {flows.error.message}
          </ErrorState>
        ) : flows.data.length === 0 ? (
          <EmptyState title="No flows yet">
            A flow lets people in when something happens, such as joining a list, and then waits, sends emails and
            changes tags for them, one step after another.
          </EmptyState>
        ) : (
          <TableScroller label="Flows table">
            <table className="w-full">
              <caption className="sr-only">Flows</caption>
              <thead>
                <tr className="border-b border-border">
                  {["Name", "Status", "Version", "In the flow now", "Finished", "Changed"].map((h) => (
                    <th key={h} scope="col" className={th}>
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {flows.data.map((f) => (
                  <Row key={f.id} f={f} slug={slug} />
                ))}
              </tbody>
            </table>
          </TableScroller>
        )}
      </div>
      <Dialog open={creating} onClose={() => setCreating(false)} title="New flow">
        <NewFlowForm ws={ws} slug={slug} onCancel={() => setCreating(false)} />
      </Dialog>
    </section>
  );
}

function Row({ f, slug }: { f: FlowSummary; slug: string }) {
  return (
    <tr className="border-b border-border">
      <td className="py-2 pe-3 wrap-anywhere">
        <Link to="/w/$slug/flows/$flowId" params={{ slug, flowId: f.id }} className={link}>
          {f.name}
        </Link>
      </td>
      <td className="py-2 pe-3">
        <FlowStatus status={f.status} />
      </td>
      <td className="py-2 pe-3 tabular-nums">{f.published_version ?? "—"}</td>
      <td className="py-2 pe-3 tabular-nums">{f.active_runs}</td>
      <td className="py-2 pe-3 tabular-nums">{f.completed_runs}</td>
      <td className="py-2 pe-3 tabular-nums text-fg-muted">{showInstant(f.updated_at)}</td>
    </tr>
  );
}

function NewFlowForm({ ws, slug, onCancel }: { ws: string; slug: string; onCancel: () => void }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const create = useMutation({
    mutationFn: async () => {
      const { data, error } = await api.POST("/api/v1/workspaces/{workspace_id}/flows", {
        params: { path: { workspace_id: ws } },
        body: { name },
      });
      if (!data) throw new Error(problemText(error, FLOW_PROBLEMS, "The flow could not be created."));
      return data;
    },
    onSuccess: async (flow) => {
      await qc.invalidateQueries({ queryKey: flowsKey(ws) });
      await navigate({ to: "/w/$slug/flows/$flowId", params: { slug, flowId: flow.id } });
    },
  });
  return (
    <form
      className="mt-3"
      onSubmit={(e: FormEvent) => {
        e.preventDefault();
        if (!create.isPending) create.mutate();
      }}
    >
      <Field
        id="flow-name"
        label="Name"
        type="text"
        autoComplete="off"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      {create.error ? <Alert>{create.error.message}</Alert> : null}
      <div className="mt-6 flex flex-wrap justify-end gap-3">
        <Button onClick={onCancel}>Cancel</Button>
        <Button type="submit" variant="solid" busy={create.isPending}>
          Create flow
        </Button>
      </div>
    </form>
  );
}
