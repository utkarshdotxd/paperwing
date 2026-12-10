// SPDX-License-Identifier: AGPL-3.0-only

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useEffect, useRef, useState } from "react";

import { api, problemMessage, problemType } from "../api/client";
import type { components } from "../api/schema";
import { TableScroller } from "../components/table-scroller";
import { Alert, BUTTON, CARD, ConfirmButton, CopyButton, Field, ROW_BUTTON } from "../lib/ui";
import { useWorkspace } from "./workspace-layout";

type Endpoint = components["schemas"]["Endpoint"];

function when(iso: string): string {
  return new Date(iso).toLocaleString();
}

export default function Webhooks() {
  const { workspace } = useWorkspace();
  if (!workspace) return null;
  if (workspace.role !== "admin" && workspace.role !== "owner") {
    return (
      <section className={CARD}>
        <h2 className="text-xl font-semibold">Webhooks</h2>
        <p className="mt-4">Webhooks are set up by a workspace admin.</p>
      </section>
    );
  }
  return <WebhookList id={workspace.id} />;
}

function WebhookList({ id }: { id: string }) {
  const client = useQueryClient();
  const [url, setUrl] = useState("");
  const [description, setDescription] = useState("");
  const [chosen, setChosen] = useState<string[]>([]);
  const [urlError, setUrlError] = useState("");
  const [formError, setFormError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  /** The secret, held only while the panel is open. It is never stored or logged. */
  const [secret, setSecret] = useState<{ what: string; value: string } | null>(null);
  const [open, setOpen] = useState<string | null>(null);

  const endpoints = useQuery({
    queryKey: ["webhooks", id],
    queryFn: async () => {
      const { data, error: problem } = await api.GET("/api/v1/workspaces/{workspace_id}/webhooks", {
        params: { path: { workspace_id: id } },
      });
      if (problem || !data) throw new Error("could not load the webhooks");
      return data.items;
    },
    retry: false,
  });
  const types = useQuery({
    queryKey: ["webhook-event-types", id],
    queryFn: async () => {
      const { data } = await api.GET("/api/v1/workspaces/{workspace_id}/webhook-event-types", {
        params: { path: { workspace_id: id } },
      });
      return data?.types ?? [];
    },
    retry: false,
  });

  const refresh = () => client.invalidateQueries({ queryKey: ["webhooks", id] });

  async function create(event: FormEvent) {
    event.preventDefault();
    setUrlError("");
    setFormError("");
    setBusy(true);
    const { data, error: problem } = await api.POST("/api/v1/workspaces/{workspace_id}/webhooks", {
      params: { path: { workspace_id: id } },
      body: { url, description: description || null, events: chosen },
    });
    setBusy(false);
    if (problem || !data) {
      const message = problemMessage(problem, "That webhook could not be created.");
      if (problemType(problem) === "urn:nm:problem:validation") setUrlError(message);
      else setFormError(message);
      return;
    }
    setUrl("");
    setDescription("");
    setChosen([]);
    setSecret({ what: "the new webhook", value: data.secret });
    await refresh();
  }

  const change = useMutation({
    mutationFn: async (job: { endpoint: Endpoint; enabled: boolean }) => {
      const { error: problem } = await api.PATCH("/api/v1/workspaces/{workspace_id}/webhooks/{id}", {
        params: { path: { workspace_id: id, id: job.endpoint.id } },
        body: { enabled: job.enabled },
      });
      if (problem) throw new Error(problemMessage(problem, "That change could not be saved."));
    },
    onSuccess: async () => {
      setFormError("");
      await refresh();
    },
    onError: (refused: Error) => setFormError(refused.message),
  });

  const remove = useMutation({
    mutationFn: async (endpointId: string) => {
      const { error: problem } = await api.DELETE("/api/v1/workspaces/{workspace_id}/webhooks/{id}", {
        params: { path: { workspace_id: id, id: endpointId } },
      });
      if (problem) throw new Error(problemMessage(problem, "That webhook could not be deleted."));
    },
    onSuccess: async () => {
      setFormError("");
      await refresh();
    },
    onError: (refused: Error) => setFormError(refused.message),
  });

  async function rotate(endpoint: Endpoint) {
    setFormError("");
    const { data, error: problem } = await api.POST(
      "/api/v1/workspaces/{workspace_id}/webhooks/{id}/rotate-secret",
      { params: { path: { workspace_id: id, id: endpoint.id } } },
    );
    if (problem || !data) {
      setFormError(problemMessage(problem, "The secret could not be changed."));
      return;
    }
    setSecret({ what: "the new secret", value: data.secret });
  }

  async function test(endpoint: Endpoint) {
    setFormError("");
    setNotice("");
    const { error: problem } = await api.POST("/api/v1/workspaces/{workspace_id}/webhooks/{id}/test", {
      params: { path: { workspace_id: id, id: endpoint.id } },
    });
    if (problem) setFormError(problemMessage(problem, "The test could not be queued."));
    else {
      setNotice("A test event is on its way. Open the deliveries to see how it went.");
      await client.invalidateQueries({ queryKey: ["webhook-deliveries", id] });
    }
  }

  function toggle(type: string) {
    setChosen((now) => (now.includes(type) ? now.filter((t) => t !== type) : [...now, type]));
  }

  return (
    <section className={CARD}>
      <h2 className="text-xl font-semibold">Webhooks</h2>
      <p className="mt-2">
        Paperwing posts a signed JSON event to each address when something happens. A delivery
        that fails is tried again for 24 hours.
      </p>

      {secret ? <Secret secret={secret} onStored={() => setSecret(null)} /> : null}
      {formError ? <Alert>{formError}</Alert> : null}
      {notice ? <p role="status" className="mt-4">{notice}</p> : null}
      {endpoints.isPending ? <p className="mt-4">Loading…</p> : null}
      {endpoints.isError ? (
        <Alert>The webhooks could not be loaded. Reload the page to try again.</Alert>
      ) : null}

      {endpoints.data && endpoints.data.length > 0 ? (
        <TableScroller label="Webhooks table">
          <table className="mt-4 w-full text-left">
            <thead>
              <tr className="border-b border-gray-300 dark:border-gray-700">
                <th scope="col">Address</th>
                <th scope="col">Events</th>
                <th scope="col">Status</th>
                <th scope="col">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {endpoints.data.map((endpoint) => (
                <tr className="border-b border-gray-300 align-top dark:border-gray-700" key={endpoint.id}>
                  <td className="py-2 wrap-anywhere">
                    {endpoint.url}
                    {endpoint.description ? <div className="text-sm">{endpoint.description}</div> : null}
                  </td>
                  <td className="py-2">
                    {endpoint.events.length === 0 ? "All events" : endpoint.events.join(", ")}
                  </td>
                  <td className="py-2">{endpoint.enabled ? "On" : "Off"}</td>
                  <td className="py-2">
                    <span className="flex flex-wrap gap-2">
                      <button
                        className={ROW_BUTTON}
                        type="button"
                        aria-label={`Send test to ${endpoint.url}`}
                        onClick={() => void test(endpoint)}
                      >
                        Send test
                      </button>
                      <button
                        className={ROW_BUTTON}
                        type="button"
                        aria-expanded={open === endpoint.id}
                        aria-label={`Deliveries of ${endpoint.url}`}
                        onClick={() => setOpen(open === endpoint.id ? null : endpoint.id)}
                      >
                        Deliveries
                      </button>
                      <button
                        className={ROW_BUTTON}
                        type="button"
                        aria-label={`${endpoint.enabled ? "Turn off" : "Turn on"} ${endpoint.url}`}
                        onClick={() => change.mutate({ endpoint, enabled: !endpoint.enabled })}
                      >
                        {endpoint.enabled ? "Turn off" : "Turn on"}
                      </button>
                      <button
                        className={ROW_BUTTON}
                        type="button"
                        aria-label={`New secret for ${endpoint.url}`}
                        onClick={() => void rotate(endpoint)}
                      >
                        New secret
                      </button>
                      <ConfirmButton
                        action="Delete"
                        subject={endpoint.url}
                        onConfirm={() => remove.mutate(endpoint.id)}
                      />
                    </span>
                    {open === endpoint.id ? <Deliveries workspace={id} endpoint={endpoint} /> : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroller>
      ) : null}
      {endpoints.data && endpoints.data.length === 0 ? <p className="mt-4">No webhooks yet.</p> : null}

      <form onSubmit={create} noValidate>
        <h3 className="mt-6 font-semibold">Add a webhook</h3>
        <Field
          id="webhook-url"
          label="Address"
          autoComplete="off"
          required
          error={urlError}
          value={url}
          onChange={(event) => setUrl(event.target.value)}
        />
        <Field
          id="webhook-description"
          label="Note (optional)"
          autoComplete="off"
          value={description}
          onChange={(event) => setDescription(event.target.value)}
        />
        <fieldset className="mt-4">
          <legend className="font-medium">Events (none ticked means all)</legend>
          {(types.data ?? []).map((type) => (
            <label className="mt-1 block" key={type}>
              <input type="checkbox" checked={chosen.includes(type)} onChange={() => toggle(type)} /> {type}
            </label>
          ))}
        </fieldset>
        <button className={BUTTON} type="submit" disabled={busy}>
          Add webhook
        </button>
      </form>
    </section>
  );
}

function Deliveries({ workspace, endpoint }: { workspace: string; endpoint: Endpoint }) {
  const client = useQueryClient();
  const log = useQuery({
    queryKey: ["webhook-deliveries", workspace, endpoint.id],
    queryFn: async () => {
      const { data, error: problem } = await api.GET(
        "/api/v1/workspaces/{workspace_id}/webhooks/{id}/deliveries",
        { params: { path: { workspace_id: workspace, id: endpoint.id } } },
      );
      if (problem || !data) throw new Error("could not load the deliveries");
      return data.items;
    },
    retry: false,
  });
  const replay = useMutation({
    mutationFn: async (deliveryId: string) => {
      await api.POST("/api/v1/workspaces/{workspace_id}/webhook-deliveries/{id}/replay", {
        params: { path: { workspace_id: workspace, id: deliveryId } },
      });
    },
    onSuccess: () => client.invalidateQueries({ queryKey: ["webhook-deliveries", workspace, endpoint.id] }),
  });
  return (
    <div className="mt-3">
      {log.isPending ? <p>Loading…</p> : null}
      {log.isError ? <Alert>The deliveries could not be loaded.</Alert> : null}
      {log.data && log.data.length === 0 ? <p>Nothing has been sent to this address yet.</p> : null}
      {log.data && log.data.length > 0 ? (
        <TableScroller label={`Deliveries of ${endpoint.url}`}>
          <table className="w-full text-left text-sm">
            <thead>
              <tr className="border-b border-gray-300 dark:border-gray-700">
                <th scope="col">Event</th>
                <th scope="col">State</th>
                <th scope="col">Tries</th>
                <th scope="col">Answer</th>
                <th scope="col">When</th>
                <th scope="col">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {log.data.map((d) => (
                <tr className="border-b border-gray-300 dark:border-gray-700" key={d.id}>
                  <td className="py-1">{d.event_type}</td>
                  <td className="py-1">{d.state}</td>
                  <td className="py-1">{d.attempts}</td>
                  <td className="py-1">{d.last_error ?? (d.last_status ? String(d.last_status) : "")}</td>
                  <td className="py-1">{when(d.created_at)}</td>
                  <td className="py-1">
                    <button
                      className={ROW_BUTTON}
                      type="button"
                      aria-label={`Send again: ${d.event_type}`}
                      onClick={() => replay.mutate(d.id)}
                    >
                      Send again
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroller>
      ) : null}
    </div>
  );
}

/** The one sight of a signing secret. Same shape as the API key panel. */
function Secret({
  secret,
  onStored,
}: {
  secret: { what: string; value: string };
  onStored: () => void;
}) {
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    panel.current?.focus();
  }, []);
  return (
    <div
      ref={panel}
      role="dialog"
      aria-labelledby="webhook-secret-title"
      tabIndex={-1}
      className="mt-4 rounded border-2 border-blue-700 p-4 dark:border-blue-300"
    >
      <h3 className="font-semibold" id="webhook-secret-title">
        Copy the signing secret of {secret.what} now
      </h3>
      <p className="mt-2">
        This is the only time it is shown. Use it to check the signature on each event.
      </p>
      <code className="mt-2 block break-all font-mono" data-testid="webhook-secret">
        {secret.value}
      </code>
      <p className="mt-4 flex flex-wrap gap-3">
        <CopyButton value={secret.value} />
        <button className={ROW_BUTTON} type="button" onClick={onStored}>
          I&apos;ve stored it
        </button>
      </p>
    </div>
  );
}
