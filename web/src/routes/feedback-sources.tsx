// SPDX-License-Identifier: AGPL-3.0-only

import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";

import { api, problemText } from "../api/client";
import type { components } from "../api/schema";
import { Badge } from "../components/badge";
import { Button } from "../components/button";
import { Checkbox } from "../components/checkbox";
import { ConfirmDialog } from "../components/confirm-dialog";
import { Dialog } from "../components/dialog";
import { EmptyState } from "../components/empty-state";
import { ErrorState } from "../components/error-state";
import { Alert, Field } from "../components/field";
import { Skeleton } from "../components/skeleton";
import { TableScroller } from "../components/table-scroller";
import { atLeast } from "../lib/roles";
import { useWorkspace } from "./workspace-layout";

type Source = components["schemas"]["FeedbackSourceView"];
type Check = components["schemas"]["FeedbackCheck"];

const PAGE = 100;
const th = "py-2 pe-3 text-start font-medium";
const KNOWN = {
  "feedback-source-name-taken": "A feedback source with that name already exists in this workspace.",
  "insufficient-role": "Your role cannot change feedback sources. It takes admin.",
};

export default function FeedbackSources() {
  const { workspace } = useWorkspace();
  // The layout renders no `Outlet` until the workspace resolves, so this is only a type guard.
  if (!workspace) return null;
  if (!atLeast(workspace.role, "admin")) {
    return (
      <section className="mt-8">
        <h2 className="text-2xl font-semibold">Feedback sources</h2>
        <p className="mt-2 text-fg-muted">
          Feedback sources hold a credential for the relay, so only a workspace admin can see or
          change them.
        </p>
      </section>
    );
  }
  return <Page ws={workspace.id} />;
}

function when(iso: string | null | undefined): string {
  return iso ? new Date(iso).toLocaleString() : "never";
}

/** One word for where a source stands, as a badge: never by colour alone. */
function Status({ s }: { s: Source }) {
  if (!s.enabled) return <Badge glyph="slash">Paused</Badge>;
  if (s.last_error) return <Badge variant="danger" glyph="cross">Failing</Badge>;
  if (!s.last_ok_at) return <Badge glyph="ring">Not read yet</Badge>;
  return <Badge variant="success" glyph="dot">Reading</Badge>;
}

function Page({ ws }: { ws: string }) {
  const qc = useQueryClient();
  const list = useInfiniteQuery({
    queryKey: ["feedback-sources", ws],
    initialPageParam: undefined as string | undefined,
    queryFn: async ({ pageParam }) => {
      const { data, error } = await api.GET("/api/v1/workspaces/{workspace_id}/feedback-sources", {
        params: { path: { workspace_id: ws }, query: { limit: PAGE, cursor: pageParam } },
      });
      if (!data) throw new Error(problemText(error, KNOWN, "The feedback sources could not be loaded."));
      return data;
    },
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    retry: false,
  });
  const rows = list.data?.pages.flatMap((p) => p.data) ?? [];

  // `null` is closed, "new" is the create form, a source is the edit form for it.
  const [editing, setEditing] = useState<Source | "new" | null>(null);
  const [deleting, setDeleting] = useState<Source | null>(null);
  const [checks, setChecks] = useState<Record<string, Check | "pending">>({});

  const remove = useMutation({
    mutationFn: async (s: Source) => {
      const { response, error } = await api.DELETE(
        "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
        { params: { path: { workspace_id: ws, id: s.id } } },
      );
      if (!response.ok) throw new Error(problemText(error, KNOWN, "The feedback source could not be deleted."));
    },
    onSuccess: async () => {
      setDeleting(null);
      await qc.invalidateQueries({ queryKey: ["feedback-sources", ws] });
    },
  });

  const check = async (s: Source) => {
    setChecks((c) => ({ ...c, [s.id]: "pending" }));
    const { data, error } = await api.POST(
      "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}/check",
      { params: { path: { workspace_id: ws, id: s.id } } },
    );
    const result: Check = data ?? {
      ok: false,
      error: problemText(error, KNOWN, "The connection could not be checked."),
      log_records: null,
      list_entries: null,
    };
    setChecks((c) => ({ ...c, [s.id]: result }));
  };

  const add = (
    <Button variant="solid" onClick={() => setEditing("new")}>
      Add feedback source
    </Button>
  );

  return (
    <section className="mt-8">
      <h2 className="text-2xl font-semibold">Feedback sources</h2>
      <p className="mt-2 text-fg-muted">
        Where this workspace&apos;s relay reports what happened to mail after it accepted it:
        bounces, spam complaints, and its own suppression list. Paperwing reads them and stops
        mailing any address that bounced for good or complained. A source&apos;s private key is
        stored encrypted and is never shown again.
      </p>
      <p className="mt-2" role="note">
        OCI only records mail sent after Logging is turned on for the email domain. Earlier bounces
        cannot be recovered.
      </p>
      {rows.length > 0 ? <div className="mt-4">{add}</div> : null}

      <div className="mt-4">
        {list.isPending ? (
          <Skeleton label="Loading feedback sources" rows={3} />
        ) : list.isError && rows.length === 0 ? (
          <ErrorState title="The feedback sources could not be loaded." onRetry={() => void list.refetch()}>
            {list.error.message}
          </ErrorState>
        ) : rows.length === 0 ? (
          <EmptyState title="No feedback sources" actions={add}>
            Without one, late bounces and complaints are not collected, and the campaign report
            says so rather than showing zero.
          </EmptyState>
        ) : (
          <>
            <TableScroller label="Feedback sources table">
              <table className="w-full">
                <caption className="sr-only">Feedback sources</caption>
                <thead>
                  <tr className="border-b border-border">
                    <th scope="col" className={th}>Name</th>
                    <th scope="col" className={th}>Region</th>
                    <th scope="col" className={th}>Status</th>
                    <th scope="col" className={th}>Last read</th>
                    <th scope="col" className={th}>Private key</th>
                    <th scope="col" className={th}>
                      <span className="sr-only">Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {rows.map((s) => {
                    const result = checks[s.id];
                    return (
                      <tr key={s.id} className="border-b border-border align-top">
                        <td className="py-2 pe-3 wrap-anywhere">{s.name}</td>
                        <td className="py-2 pe-3 wrap-anywhere">{s.region}</td>
                        <td className="py-2 pe-3">
                          <Status s={s} />
                          {s.last_error ? (
                            <div className="mt-1 text-sm text-danger-text wrap-anywhere">
                              {s.last_error}
                              {s.last_error_at ? ` (${when(s.last_error_at)})` : ""}
                              {s.consecutive_failures > 1 ? `, ${s.consecutive_failures} failures in a row` : ""}
                            </div>
                          ) : null}
                        </td>
                        <td className="py-2 pe-3 text-sm">
                          {when(s.last_polled_at)}
                          <div className="text-fg-muted">logs read up to {when(s.read_up_to)}</div>
                        </td>
                        <td className="py-2 pe-3">
                          {s.has_private_key ? (
                            <Badge variant="success" glyph="dot">Set</Badge>
                          ) : (
                            <Badge glyph="ring">Not set</Badge>
                          )}
                        </td>
                        <td className="py-2">
                          <Button
                            aria-label={`Check connection for ${s.name}`}
                            busy={result === "pending"}
                            onClick={() => void check(s)}
                          >
                            Check connection
                          </Button>
                          <Button aria-label={`Edit feedback source ${s.name}`} onClick={() => setEditing(s)}>
                            Edit
                          </Button>
                          <Button
                            variant="danger-ghost"
                            aria-label={`Delete feedback source ${s.name}`}
                            onClick={() => setDeleting(s)}
                          >
                            Delete
                          </Button>
                          {/* The region is always present: a live region that arrives with its text is not announced. */}
                          <div role="status">
                            {result && result !== "pending" && result.ok ? (
                              <p className="mt-1 text-sm">
                                Connected. In the last hour it saw {result.log_records ?? 0} log
                                record{result.log_records === 1 ? "" : "s"} it reads, and the
                                relay&apos;s suppression list is readable.
                              </p>
                            ) : null}
                          </div>
                          {result && result !== "pending" && !result.ok ? (
                            <p role="alert" className="mt-1 text-sm text-danger-text wrap-anywhere">
                              {result.error ?? "The connection failed."}
                            </p>
                          ) : null}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </TableScroller>
            {list.isFetchNextPageError ? (
              <p role="alert" className="mt-3">More feedback sources could not be loaded.</p>
            ) : null}
            {list.hasNextPage ? (
              <Button className="mt-3" busy={list.isFetchingNextPage} onClick={() => void list.fetchNextPage()}>
                Load more feedback sources
              </Button>
            ) : null}
          </>
        )}
      </div>

      <SourceDialog ws={ws} editing={editing} onClose={() => setEditing(null)} />

      <ConfirmDialog
        open={deleting !== null}
        onClose={() => {
          setDeleting(null);
          remove.reset();
        }}
        title={`Delete the feedback source ${deleting?.name ?? ""}`}
        confirmLabel="Delete feedback source"
        busy={remove.isPending}
        error={remove.error?.message}
        onConfirm={() => deleting && remove.mutate(deleting)}
      >
        <p>
          Paperwing will stop reading <strong>{deleting?.name}</strong>, and its stored key and
          its record of what it read are destroyed. Addresses it already suppressed stay
          suppressed. To pause it instead, edit it and untick Enabled.
        </p>
        <p>This cannot be undone.</p>
      </ConfirmDialog>
    </section>
  );
}

/**
 * The create and edit form. Its fields are uncontrolled and read from the form when it is sent,
 * so a key pasted here lives only in its own textarea: not in component state, not in the
 * mutation's `variables`, and not in a URL. The dialog unmounts its children on close, which
 * drops the textarea with it. On an edit a blank key keeps the stored one: no `private_key` key
 * is sent at all.
 */
function SourceDialog({
  ws,
  editing,
  onClose,
}: {
  ws: string;
  editing: Source | "new" | null;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  const form = useRef<HTMLFormElement>(null);
  const source = editing !== null && editing !== "new" ? editing : null;

  const save = useMutation({
    mutationFn: async () => {
      // Reached late (a request held while offline) after the form was closed: not a save.
      if (!form.current) throw new Error("The form was closed before it was sent.");
      const f = new FormData(form.current);
      const str = (k: string) => String(f.get(k) ?? "").trim();
      const key = String(f.get("private_key") ?? "");
      const common = {
        name: str("name"),
        region: str("region"),
        tenancy_ocid: str("tenancy_ocid"),
        user_ocid: str("user_ocid"),
        compartment_ocid: str("compartment_ocid"),
        fingerprint: str("fingerprint"),
        enabled: f.get("enabled") === "on",
      };
      if (source) {
        const { data, error } = await api.PATCH(
          "/api/v1/workspaces/{workspace_id}/feedback-sources/{id}",
          {
            params: { path: { workspace_id: ws, id: source.id } },
            body: key.trim() === "" ? common : { ...common, private_key: key },
          },
        );
        if (!data) throw new Error(problemText(error, KNOWN, "The feedback source could not be saved."));
      } else {
        if (key.trim() === "") throw new Error("Paste the private key of the OCI API key.");
        const { data, error } = await api.POST("/api/v1/workspaces/{workspace_id}/feedback-sources", {
          params: { path: { workspace_id: ws } },
          body: { ...common, private_key: key },
        });
        if (!data) throw new Error(problemText(error, KNOWN, "The feedback source could not be added."));
      }
    },
    onSuccess: async () => {
      onClose();
      await qc.invalidateQueries({ queryKey: ["feedback-sources", ws] });
    },
  });

  const close = () => {
    save.reset();
    onClose();
  };

  return (
    <Dialog
      open={editing !== null}
      onClose={close}
      title={source ? `Edit the feedback source ${source.name}` : "Add a feedback source"}
    >
      <form
        ref={form}
        onSubmit={(e) => {
          e.preventDefault();
          // `busy` does not disable the button, so a second press must be ignored here.
          if (!save.isPending) save.mutate();
        }}
      >
        <Field id="fs-name" label="Name" name="name" required maxLength={100} defaultValue={source?.name ?? ""} />
        <Field
          id="fs-region"
          label="Region"
          name="region"
          required
          autoComplete="off"
          defaultValue={source?.region ?? ""}
          hint="The OCI region of the email domain, such as us-ashburn-1."
        />
        <Field
          id="fs-tenancy"
          label="Tenancy OCID"
          name="tenancy_ocid"
          required
          autoComplete="off"
          defaultValue={source?.tenancy_ocid ?? ""}
        />
        <Field
          id="fs-user"
          label="User OCID"
          name="user_ocid"
          required
          autoComplete="off"
          defaultValue={source?.user_ocid ?? ""}
          hint="A user that can only read: logs in the compartment and the email suppression list."
        />
        <Field
          id="fs-compartment"
          label="Compartment OCID"
          name="compartment_ocid"
          required
          autoComplete="off"
          defaultValue={source?.compartment_ocid ?? ""}
          hint="The compartment of the email domain, where its logs are."
        />
        <Field
          id="fs-fingerprint"
          label="API key fingerprint"
          name="fingerprint"
          required
          autoComplete="off"
          defaultValue={source?.fingerprint ?? ""}
          hint="Sixteen pairs of hex digits with colons, as OCI shows it."
        />
        <div className="mt-4">
          <label className="block font-medium" htmlFor="fs-key">
            {source ? `Private key: ${source.has_private_key ? "set" : "not set"}` : "Private key"}
          </label>
          <textarea
            id="fs-key"
            name="private_key"
            rows={5}
            spellCheck={false}
            autoComplete="off"
            aria-describedby="fs-key-hint"
            className="mt-1 w-full rounded-sm border border-border-strong bg-surface px-3 py-2 font-mono text-sm text-fg"
            placeholder={source ? "Leave empty to keep the stored key" : "-----BEGIN PRIVATE KEY-----"}
          />
          <span id="fs-key-hint" className="mt-1 block text-sm text-fg-muted">
            An unencrypted RSA key in PEM form. Stored encrypted. It cannot be read back, here or
            through the API.
          </span>
        </div>
        <label className="mt-4 flex w-fit items-center gap-2">
          <Checkbox name="enabled" defaultChecked={source?.enabled ?? true} />
          Enabled
        </label>
        {save.error ? <Alert>{save.error.message}</Alert> : null}
        <div className="mt-6 flex flex-wrap justify-end gap-3">
          <Button onClick={close}>Cancel</Button>
          <Button type="submit" variant="solid" busy={save.isPending}>
            {source ? "Save feedback source" : "Add feedback source"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
