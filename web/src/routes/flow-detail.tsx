// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams } from "@tanstack/react-router";
import { type ReactNode, useMemo, useState } from "react";

import { api, problemText } from "../api/client";
import { Button } from "../components/button";
import { ConfirmDialog } from "../components/confirm-dialog";
import { ErrorState } from "../components/error-state";
import { Alert, Field } from "../components/field";
import { Select } from "../components/select";
import { Skeleton } from "../components/skeleton";
import { TableScroller } from "../components/table-scroller";
import { atLeast, type Role } from "../lib/roles";
import { showInstant } from "./campaigns";
import { FLOW_PROBLEMS, FlowStatus, flowsKey } from "./flows";
import {
  type Flow,
  type FlowInput,
  type Reentry,
  type RunItem,
  type Step,
  type Trigger,
  TRIGGER_LABEL,
  splitErrors,
  toInput,
} from "./flow-model";
import { type Pickable, type StepOptions, StepList } from "./flow-steps";
import { useWorkspace } from "./workspace-layout";

type Problem = { field: string; message: string };

const flowKey = (ws: string, id: string) => ["flow", ws, id] as const;
const th = "py-2 pe-3 text-start font-medium";

export default function FlowDetail() {
  const { workspace } = useWorkspace();
  const { flowId } = useParams({ from: "/w/$slug/flows/$flowId" });
  if (!workspace) return null;
  return <Loader ws={workspace.id} slug={workspace.slug} role={workspace.role} id={flowId} />;
}

function Loader({ ws, slug, role, id }: { ws: string; slug: string; role: Role; id: string }) {
  const flow = useQuery({
    queryKey: flowKey(ws, id),
    queryFn: async () => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/flows/{id}", {
        params: { path: { workspace_id: ws, id } },
      });
      if (!data) throw new Error(problemText(error, FLOW_PROBLEMS, "The flow could not be loaded."));
      return data;
    },
    retry: false,
  });
  const options = useQuery({
    queryKey: ["flow-options", ws],
    queryFn: () => loadOptions(ws),
    retry: false,
  });
  return (
    <section className="mt-8">
      <p>
        <Link to="/w/$slug/flows" params={{ slug }} className="text-accent-text underline">
          All flows
        </Link>
      </p>
      {flow.isPending || options.isPending ? (
        <Skeleton label="Loading the flow" rows={6} />
      ) : flow.isError ? (
        <ErrorState title="The flow could not be loaded." onRetry={() => void flow.refetch()}>
          {flow.error.message}
        </ErrorState>
      ) : options.isError ? (
        <ErrorState title="What the flow can choose from could not be loaded." onRetry={() => void options.refetch()}>
          {options.error.message}
        </ErrorState>
      ) : (
        <Editor key={flow.data.id} ws={ws} role={role} flow={flow.data} options={options.data} />
      )}
    </section>
  );
}

type Options = StepOptions & {
  lists: Pickable[];
  domains: Pickable[];
  forms: Pickable[];
  campaigns: Pickable[];
};

async function loadOptions(ws: string): Promise<Options> {
  const p = { params: { path: { workspace_id: ws }, query: { limit: 200 } } };
  const [lists, domains, templates, tags, forms, campaigns, fields] = await Promise.all([
    api.GET("/api/v1/workspaces/{workspace_id}/lists", p),
    api.GET("/api/v1/workspaces/{workspace_id}/sending-domains", p),
    api.GET("/api/v1/workspaces/{workspace_id}/templates", p),
    api.GET("/api/v1/workspaces/{workspace_id}/tags", p),
    api.GET("/api/v1/workspaces/{workspace_id}/forms", p),
    api.GET("/api/v1/workspaces/{workspace_id}/campaigns", p),
    api.GET("/api/v1/workspaces/{workspace_id}/custom-fields", p),
  ]);
  if (!lists.data || !domains.data || !templates.data || !tags.data || !forms.data || !campaigns.data || !fields.data) {
    throw new Error("The lists, templates, tags and fields a flow chooses from could not be loaded.");
  }
  return {
    lists: lists.data.data.map(({ id, name }) => ({ id, name })),
    domains: domains.data.data.map((d) => ({ id: d.id, name: d.domain })),
    templates: templates.data.data.map(({ id, name }) => ({ id, name })),
    tags: tags.data.data.map(({ id, name }) => ({ id, name })),
    forms: forms.data.data.map(({ id, name }) => ({ id, name })),
    campaigns: campaigns.data.data.map(({ id, name }) => ({ id, name })),
    fields: fields.data.data
      .filter((f) => f.archived_at == null)
      .map((f) => ({ key: f.key, label: f.label, kind: f.kind })),
  };
}

function Editor({ ws, role, flow, options }: { ws: string; role: Role; flow: Flow; options: Options }) {
  const qc = useQueryClient();
  const [draft, setDraft] = useState<FlowInput>(() => toInput(flow));
  const [problems, setProblems] = useState<Problem[]>([]);
  const [archiving, setArchiving] = useState(false);
  const canEdit = atLeast(role, "editor") && flow.status !== "archived";
  const canRun = atLeast(role, "admin");
  const dirty = useMemo(() => JSON.stringify(draft) !== JSON.stringify(toInput(flow)), [draft, flow]);
  const { byStep, general } = splitErrors(problems);

  const refresh = async (saved: Flow) => {
    qc.setQueryData(flowKey(ws, saved.id), saved);
    await qc.invalidateQueries({ queryKey: flowsKey(ws) });
  };

  const save = useMutation({
    mutationFn: async () => {
      const { data, error } = await api.PUT("/api/v1/workspaces/{workspace_id}/flows/{id}", {
        params: { path: { workspace_id: ws, id: flow.id } },
        body: draft,
      });
      if (!data) {
        const errs = (error as { errors?: Problem[] } | undefined)?.errors;
        if (errs?.length) setProblems(errs);
        throw new Error(problemText(error, FLOW_PROBLEMS, "The draft could not be saved."));
      }
      return data;
    },
    onSuccess: refresh,
  });

  const publish = useMutation({
    mutationFn: async () => {
      setProblems([]);
      if (dirty) await save.mutateAsync();
      const { data, error } = await api.POST("/api/v1/workspaces/{workspace_id}/flows/{id}/publish", {
        params: { path: { workspace_id: ws, id: flow.id } },
        body: undefined,
      });
      if (!data) {
        const errs = (error as { errors?: Problem[] } | undefined)?.errors;
        if (errs?.length) setProblems(errs);
        throw new Error(
          errs?.length ? "It is not ready to publish. See what to fix below." : problemText(error, FLOW_PROBLEMS, "It could not be published."),
        );
      }
      return data.flow;
    },
    onSuccess: refresh,
  });

  const change = useMutation({
    mutationFn: async (action: "pause" | "resume" | "archive") => {
      const { data, error } = await api.POST(`/api/v1/workspaces/{workspace_id}/flows/{id}/${action}`, {
        params: { path: { workspace_id: ws, id: flow.id } },
      });
      if (!data) throw new Error(problemText(error, FLOW_PROBLEMS, `The flow could not be changed.`));
      return data;
    },
    onSuccess: async (saved) => {
      setArchiving(false);
      await refresh(saved);
    },
  });

  const set = <K extends keyof FlowInput>(key: K, value: FlowInput[K]) => setDraft((d) => ({ ...d, [key]: value }));
  const edit = (fn: (root: Step[]) => Step[]) => setDraft((d) => ({ ...d, steps: fn(d.steps) }));
  const busy = save.isPending || publish.isPending;
  const error = (publish.error ?? save.error ?? change.error)?.message;

  return (
    <>
      <div className="mt-3 flex flex-wrap items-baseline justify-between gap-3">
        <h2 className="text-2xl font-semibold wrap-anywhere">{flow.name}</h2>
        <div className="flex items-center gap-3">
          <FlowStatus status={flow.status} />
          <span className="text-fg-muted">
            {flow.published_version == null ? "Not published" : `Version ${flow.published_version} is running`}
          </span>
        </div>
      </div>
      {flow.attention ? (
        <Alert>
          An email in this flow stopped sending: {flow.attention}. Resume sends it again once that is put right.
        </Alert>
      ) : null}
      {flow.published_version != null && flow.changed_since_publish ? (
        <p className="mt-2 text-fg-muted">The draft has changes that are not published yet.</p>
      ) : null}

      <div className="mt-4 flex flex-wrap gap-3">
        {canEdit ? (
          <Button onClick={() => save.mutate()} busy={save.isPending} disabled={!dirty}>
            Save draft
          </Button>
        ) : null}
        {canRun && flow.status !== "archived" ? (
          <Button variant="solid" onClick={() => publish.mutate()} busy={publish.isPending} disabled={busy}>
            {flow.status === "draft" ? "Publish and start" : "Publish this version"}
          </Button>
        ) : null}
        {canRun && flow.status === "live" ? (
          <Button onClick={() => change.mutate("pause")} busy={change.isPending}>
            Pause
          </Button>
        ) : null}
        {canRun && (flow.status === "paused" || (flow.status === "live" && flow.attention)) ? (
          <Button onClick={() => change.mutate("resume")} busy={change.isPending}>
            Resume
          </Button>
        ) : null}
        {canRun && flow.status !== "archived" ? (
          <Button variant="danger-ghost" onClick={() => setArchiving(true)}>
            Archive
          </Button>
        ) : null}
      </div>
      {error ? <Alert>{error}</Alert> : null}
      {general.length > 0 ? (
        <div className="mt-3 rounded border border-border p-3" role="group" aria-label="What to fix">
          <p className="font-medium">What to fix</p>
          <ul className="mt-1 list-disc ps-5">
            {general.map((p) => (
              <li key={`${p.field}${p.message}`}>
                {p.field}: {p.message}
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {!canEdit && flow.status !== "archived" ? <p className="mt-3 text-fg-muted">You can look at this flow. Editing takes editor.</p> : null}
      {flow.status === "archived" ? <p className="mt-3 text-fg-muted">This flow is archived. It can be read, not changed.</p> : null}

      <Settings draft={draft} set={set} options={options} disabled={!canEdit} />
      <TriggerSection trigger={draft.trigger ?? null} set={(t) => set("trigger", t)} options={options} disabled={!canEdit} />
      <ReentrySection reentry={draft.reentry} set={(r) => set("reentry", r)} disabled={!canEdit} />

      <h3 className="mt-8 text-lg font-semibold">Steps</h3>
      <p className="text-fg-muted">Each contact goes through these from the top.</p>
      <StepList
        steps={draft.steps}
        list={[]}
        prefix=""
        edit={edit}
        opts={options}
        errors={byStep}
        disabled={!canEdit}
        emails={[]}
      />

      <Runs ws={ws} id={flow.id} />

      <ConfirmDialog
        open={archiving}
        onClose={() => setArchiving(false)}
        title="Archive this flow"
        confirmLabel="Archive flow"
        onConfirm={() => change.mutate("archive")}
        busy={change.isPending}
        error={change.error?.message}
      >
        <p>Everyone in the flow leaves it now, and emails not yet sent are cancelled. An archived flow cannot be started again.</p>
      </ConfirmDialog>
    </>
  );
}

function Pick({
  id,
  label,
  value,
  onChange,
  disabled,
  children,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (v: string) => void;
  disabled: boolean;
  children: ReactNode;
}) {
  return (
    <div className="mt-4">
      <label className="block font-medium" htmlFor={id}>
        {label}
      </label>
      <Select id={id} className="mt-1" value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
        {children}
      </Select>
    </div>
  );
}

const choices = (xs: Pickable[]) =>
  xs.map((x) => (
    <option key={x.id} value={x.id}>
      {x.name}
    </option>
  ));

function Settings({
  draft,
  set,
  options,
  disabled,
}: {
  draft: FlowInput;
  set: <K extends keyof FlowInput>(key: K, value: FlowInput[K]) => void;
  options: Options;
  disabled: boolean;
}) {
  const text = (v: string) => (v === "" ? null : v);
  return (
    <>
      <h3 className="mt-8 text-lg font-semibold">Settings</h3>
      <Field id="flow-name" label="Name" value={draft.name} disabled={disabled} onChange={(e) => set("name", e.target.value)} />
      <Pick
        id="flow-list"
        label="Mails this list"
        value={draft.list_id ?? ""}
        disabled={disabled}
        onChange={(v) => set("list_id", text(v))}
      >
        <option value="">Choose a list…</option>
        {choices(options.lists)}
      </Pick>
      <p className="mt-1 text-sm text-fg-muted">
        Contacts enter only while subscribed to it, and each email is checked again when it is sent.
      </p>
      <Pick
        id="flow-domain"
        label="Sending domain"
        value={draft.sending_domain_id ?? ""}
        disabled={disabled}
        onChange={(v) => set("sending_domain_id", text(v))}
      >
        <option value="">Choose a domain…</option>
        {choices(options.domains)}
      </Pick>
      <Field
        id="flow-local"
        label="From address, before the @"
        value={draft.from_local_part ?? ""}
        disabled={disabled}
        onChange={(e) => set("from_local_part", text(e.target.value))}
      />
      <Field
        id="flow-from-name"
        label="From name (optional)"
        value={draft.from_name ?? ""}
        disabled={disabled}
        onChange={(e) => set("from_name", text(e.target.value))}
      />
      <Field
        id="flow-reply"
        label="Reply-to address (optional)"
        type="email"
        value={draft.reply_to ?? ""}
        disabled={disabled}
        onChange={(e) => set("reply_to", text(e.target.value))}
      />
    </>
  );
}

function TriggerSection({
  trigger,
  set,
  options,
  disabled,
}: {
  trigger: Trigger | null;
  set: (t: Trigger | null) => void;
  options: Options;
  disabled: boolean;
}) {
  const kind = trigger?.kind ?? "";
  const dates = options.fields.filter((f) => f.kind === "date" || f.kind === "datetime");
  return (
    <>
      <h3 className="mt-8 text-lg font-semibold">Trigger</h3>
      <Pick
        id="flow-trigger"
        label="A contact enters when they"
        value={kind}
        disabled={disabled}
        onChange={(k) => {
          switch (k) {
            case "list_joined":
              return set({ kind: "list_joined", list_id: "" });
            case "tag_added":
              return set({ kind: "tag_added", tag_id: "" });
            case "form_submitted":
              return set({ kind: "form_submitted", form_id: "" });
            case "link_clicked":
              return set({ kind: "link_clicked", campaign_id: "", link: null });
            case "api_event":
              return set({ kind: "api_event", name: "" });
            case "date":
              return set({ kind: "date", field_key: "", offset_days: 0 });
            default:
              return set(null);
          }
        }}
      >
        <option value="">Choose what lets a contact in…</option>
        {(Object.keys(TRIGGER_LABEL) as Trigger["kind"][]).map((k) => (
          <option key={k} value={k}>
            {TRIGGER_LABEL[k]}
          </option>
        ))}
      </Pick>
      {trigger?.kind === "list_joined" ? (
        <Pick id="flow-t-list" label="List" value={trigger.list_id} disabled={disabled} onChange={(v) => set({ ...trigger, list_id: v })}>
          <option value="">Choose a list…</option>
          {choices(options.lists)}
        </Pick>
      ) : null}
      {trigger?.kind === "tag_added" ? (
        <Pick id="flow-t-tag" label="Tag" value={trigger.tag_id} disabled={disabled} onChange={(v) => set({ ...trigger, tag_id: v })}>
          <option value="">Choose a tag…</option>
          {choices(options.tags)}
        </Pick>
      ) : null}
      {trigger?.kind === "form_submitted" ? (
        <Pick id="flow-t-form" label="Form" value={trigger.form_id} disabled={disabled} onChange={(v) => set({ ...trigger, form_id: v })}>
          <option value="">Choose a form…</option>
          {choices(options.forms)}
        </Pick>
      ) : null}
      {trigger?.kind === "link_clicked" ? (
        <>
          <Pick
            id="flow-t-campaign"
            label="Campaign"
            value={trigger.campaign_id}
            disabled={disabled}
            onChange={(v) => set({ ...trigger, campaign_id: v })}
          >
            <option value="">Choose a campaign…</option>
            {choices(options.campaigns)}
          </Pick>
          <Field
            id="flow-t-link"
            label="Link number (optional, from 1; empty is any link)"
            type="number"
            min={1}
            step={1}
            value={trigger.link == null ? "" : String(trigger.link + 1)}
            disabled={disabled}
            onChange={(e) => set({ ...trigger, link: e.target.value === "" ? null : Number(e.target.value) - 1 })}
          />
        </>
      ) : null}
      {trigger?.kind === "api_event" ? (
        <Field
          id="flow-t-event"
          label="Event name"
          value={trigger.name}
          disabled={disabled}
          onChange={(e) => set({ ...trigger, name: e.target.value })}
          hint="Your system posts it to the flow-events endpoint. Lower case letters, digits, _ . and -."
        />
      ) : null}
      {trigger?.kind === "date" ? (
        <>
          <Pick
            id="flow-t-field"
            label="Date field"
            value={trigger.field_key}
            disabled={disabled}
            onChange={(v) => set({ ...trigger, field_key: v })}
          >
            <option value="">Choose a date field…</option>
            {dates.map((f) => (
              <option key={f.key} value={f.key}>
                {f.label}
              </option>
            ))}
          </Pick>
          <Field
            id="flow-t-offset"
            label="Days after the date (negative for before)"
            type="number"
            step={1}
            value={String(trigger.offset_days)}
            disabled={disabled}
            onChange={(e) => set({ ...trigger, offset_days: Number(e.target.value) })}
            hint="They enter at the start of that day in their own time zone, within the hour."
          />
        </>
      ) : null}
    </>
  );
}

function ReentrySection({ reentry, set, disabled }: { reentry: Reentry; set: (r: Reentry) => void; disabled: boolean }) {
  return (
    <>
      <h3 className="mt-8 text-lg font-semibold">Coming back</h3>
      <Pick
        id="flow-reentry"
        label="A contact who has been in the flow"
        value={reentry.policy}
        disabled={disabled}
        onChange={(p) =>
          set(p === "after_days" ? { policy: "after_days", days: 30 } : p === "always" ? { policy: "always" } : { policy: "once" })
        }
      >
        <option value="once">never enters again</option>
        <option value="after_days">may enter again after some days</option>
        <option value="always">enters every time the trigger happens, once they are out</option>
      </Pick>
      {reentry.policy === "after_days" ? (
        <Field
          id="flow-reentry-days"
          label="Days since they last entered"
          type="number"
          min={1}
          step={1}
          value={String(reentry.days)}
          disabled={disabled}
          onChange={(e) => set({ policy: "after_days", days: Number(e.target.value) })}
        />
      ) : null}
    </>
  );
}

function Runs({ ws, id }: { ws: string; id: string }) {
  const [state, setState] = useState("");
  const runs = useQuery({
    queryKey: ["flow-runs", ws, id, state],
    queryFn: async () => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/flows/{id}/runs", {
        params: { path: { workspace_id: ws, id }, query: state ? { state } : {} },
      });
      if (!data) throw new Error(problemText(error, FLOW_PROBLEMS, "The runs could not be loaded."));
      return data.items;
    },
    retry: false,
  });
  return (
    <>
      <h3 className="mt-8 text-lg font-semibold">Who is in the flow</h3>
      <Pick id="runs-state" label="Show" value={state} disabled={false} onChange={setState}>
        <option value="">everyone, newest first</option>
        <option value="active">those still in it</option>
        <option value="completed">those who finished</option>
        <option value="exited">those who left early</option>
        <option value="failed">those whose run failed</option>
      </Pick>
      <div className="mt-4">
        {runs.isPending ? (
          <Skeleton label="Loading the runs" rows={3} />
        ) : runs.isError ? (
          <ErrorState title="The runs could not be loaded." onRetry={() => void runs.refetch()}>
            {runs.error.message}
          </ErrorState>
        ) : runs.data.length === 0 ? (
          <p className="text-fg-muted">Nobody yet.</p>
        ) : (
          <TableScroller label="Runs table">
            <table className="w-full">
              <caption className="sr-only">Runs</caption>
              <thead>
                <tr className="border-b border-border">
                  {["Contact", "Version", "State", "Next step or reason", "Started"].map((h) => (
                    <th key={h} scope="col" className={th}>
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {runs.data.map((r) => (
                  <RunRow key={r.id} r={r} />
                ))}
              </tbody>
            </table>
          </TableScroller>
        )}
      </div>
    </>
  );
}

const RUN_STATE: Record<string, string> = {
  active: "In the flow",
  completed: "Finished",
  exited: "Left early",
  failed: "Failed",
};

function RunRow({ r }: { r: RunItem }) {
  return (
    <tr className="border-b border-border">
      <td className="py-2 pe-3 wrap-anywhere">{r.email ?? "(deleted contact)"}</td>
      <td className="py-2 pe-3 tabular-nums">{r.version}</td>
      <td className="py-2 pe-3">{RUN_STATE[r.state] ?? r.state}</td>
      <td className="py-2 pe-3 wrap-anywhere">
        {r.state === "active"
          ? `${r.step_id ?? ""} at ${showInstant(r.next_run_at)}`
          : (r.exit_reason ?? r.last_error ?? "—")}
      </td>
      <td className="py-2 pe-3 tabular-nums text-fg-muted">{showInstant(r.started_at)}</td>
    </tr>
  );
}
