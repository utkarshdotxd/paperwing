// SPDX-License-Identifier: AGPL-3.0-only

// The automation screens against stubbed API answers: the list, the builder, publishing, the runs.

import AxeBuilder from "@axe-core/playwright";
import { type Page, expect } from "@playwright/test";

import type { components } from "../api/schema";
import { test } from "../../e2e/support/app";

type Me = components["schemas"]["MeResponse"];
type Flow = components["schemas"]["Flow"];

const WS = "11111111-1111-4111-8111-111111111111";
const FLOW = "55555555-5555-4555-8555-555555555555";
const LIST = "66666666-6666-4666-8666-666666666666";
const DOMAIN = "77777777-7777-4777-8777-777777777777";
const TEMPLATE = "88888888-8888-4888-8888-888888888888";
const TAG = "99999999-9999-4999-8999-999999999999";

function flow(over: Partial<Flow> = {}): Flow {
  return {
    id: FLOW,
    name: "Welcome",
    status: "draft",
    list_id: LIST,
    sending_domain_id: DOMAIN,
    from_local_part: "news",
    from_name: "Acme",
    reply_to: null,
    trigger: { kind: "list_joined", list_id: LIST },
    reentry: { policy: "once" },
    steps: [],
    published_version: null,
    changed_since_publish: true,
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T10:00:00Z",
    ...over,
  };
}

const page_ = (xs: object[]) => ({ data: xs, next_cursor: null });

type Seen = { puts: Record<string, unknown>[]; posts: string[] };

async function open(
  page: Page,
  app: string,
  role: "admin" | "viewer",
  start: Flow,
  path = `flows/${FLOW}`,
  extra?: (page: Page, seen: Seen) => Promise<void>,
): Promise<Seen> {
  const me: Me = {
    csrf_token: "t",
    display_name: "Ada",
    email: "ada@example.com",
    id: "22222222-2222-4222-8222-222222222222",
    is_instance_admin: false,
    passkey_count: 0,
    totp_enabled: false,
    workspaces: [{ id: WS, name: "Acme", role, slug: "acme" }],
  };
  const seen: Seen = { puts: [], posts: [] };
  let current = start;
  await page.route("**/api/v1/me", (route) => route.fulfill({ json: me }));
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/notices$/, (route) => route.fulfill({ json: { unread: 0, data: [] } }));
  const lists: Record<string, object[]> = {
    lists: [{ id: LIST, name: "Newsletter" }],
    "sending-domains": [{ id: DOMAIN, domain: "mail.example.com" }],
    templates: [{ id: TEMPLATE, name: "Welcome email" }],
    tags: [{ id: TAG, name: "vip" }],
    forms: [],
    campaigns: [],
    "custom-fields": [{ key: "renewal", label: "Renewal date", kind: "date", archived_at: null }],
  };
  for (const [name, rows] of Object.entries(lists)) {
    await page.route(new RegExp(`/api/v1/workspaces/[^/]+/${name}(\\?.*)?$`), (route) =>
      route.fulfill({ json: page_(rows) }),
    );
  }
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/flows(\?.*)?$/, (route) => {
    if (route.request().method() === "POST") {
      seen.posts.push("create");
      current = flow({ name: "Fresh" });
      return route.fulfill({ status: 201, json: current });
    }
    return route.fulfill({
      json: [
        { id: FLOW, name: current.name, status: current.status, list_id: LIST, published_version: current.published_version, active_runs: 3, completed_runs: 9, updated_at: "2026-12-10T10:00:00Z" },
      ],
    });
  });
  await page.route(new RegExp(`/api/v1/workspaces/[^/]+/flows/${FLOW}$`), (route) => {
    if (route.request().method() === "PUT") {
      const body = route.request().postDataJSON() as Record<string, unknown>;
      seen.puts.push(body);
      current = { ...current, ...(body as Partial<Flow>), changed_since_publish: true };
    }
    return route.fulfill({ json: current });
  });
  await page.route(new RegExp(`/api/v1/workspaces/[^/]+/flows/${FLOW}/runs(\\?.*)?$`), (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            contact_id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            email: "ann@example.com",
            version: 1,
            state: "active",
            step_id: "step-2",
            next_run_at: "2026-12-11T09:00:00Z",
            exit_reason: null,
            last_error: null,
            started_at: "2026-12-10T10:00:00Z",
            finished_at: null,
          },
        ],
      },
    }),
  );
  await extra?.(page, seen);
  await page.goto(`${app}/w/acme/${path}`);
  return seen;
}

test("the list shows each flow with its counts and a new one can be created", async ({ page, app }) => {
  const seen = await open(page, app, "admin", flow({ status: "live", published_version: 2 }), "flows");
  const row = page.getByRole("row", { name: /Welcome/ });
  await expect(row).toContainText("Live");
  await expect(row).toContainText("3");
  await expect(row).toContainText("9");
  await page.getByRole("button", { name: "New flow" }).click();
  await page.getByLabel("Name", { exact: true }).fill("Fresh");
  await page.getByRole("button", { name: "Create flow" }).click();
  await expect(page.getByRole("heading", { name: "Fresh" })).toBeVisible();
  expect(seen.posts).toEqual(["create"]);
});

test("steps are added, filled in and saved as one tree with a branch inside", async ({ page, app }) => {
  const seen = await open(page, app, "admin", flow());
  await expect(page.getByRole("heading", { name: "Welcome" })).toBeVisible();

  await page.getByLabel("Add a step", { exact: true }).selectOption("send_email");
  await page.getByRole("button", { name: "Add step" }).click();
  await page.getByLabel("Subject", { exact: true }).fill("Hello {{ first_name }}");
  await page.getByLabel("Template", { exact: true }).selectOption(TEMPLATE);

  await page.getByLabel("Add a step", { exact: true }).selectOption("wait");
  await page.getByRole("button", { name: "Add step" }).click();

  await page.getByLabel("Add a step", { exact: true }).selectOption("branch");
  await page.getByRole("button", { name: "Add step" }).click();
  await page.getByLabel("If the contact").selectOption("opened_email");
  await page.getByLabel("Which email").selectOption({ label: "1. Hello {{ first_name }}" });
  await page.getByLabel("Add a step to 3 yes").selectOption("add_tag");
  await page.getByRole("button", { name: "Add step" }).first().click();
  await page.getByLabel("Tag", { exact: true }).selectOption(TAG);

  await page.getByRole("button", { name: "Save draft" }).click();
  await expect(page.getByRole("button", { name: "Save draft" })).toBeDisabled();
  expect(seen.puts).toHaveLength(1);
  const steps = seen.puts[0]?.["steps"] as { type: string; id: string; yes?: { type: string; tag_id?: string }[] }[];
  expect(steps.map((s) => [s.type, s.id])).toEqual([
    ["send_email", "step-1"],
    ["wait", "step-2"],
    ["branch", "step-3"],
  ]);
  expect(steps[2]?.yes?.[0]).toMatchObject({ type: "add_tag", tag_id: TAG });
});

test("a step can be moved and removed", async ({ page, app }) => {
  const seen = await open(
    page,
    app,
    "admin",
    flow({
      steps: [
        { type: "wait", id: "step-1", wait: { kind: "duration", amount: 1, unit: "days" } },
        { type: "add_tag", id: "step-2", tag_id: TAG },
        { type: "exit", id: "step-3" },
      ],
    }),
  );
  await page.getByRole("button", { name: "Move up: Exit the flow (step 3)" }).click();
  await page.getByRole("button", { name: "Remove: Wait (step 1)" }).click();
  await page.getByRole("button", { name: "Save draft" }).click();
  await expect(page.getByRole("button", { name: "Save draft" })).toBeDisabled();
  const steps = seen.puts[0]?.["steps"] as { id: string }[];
  expect(steps.map((s) => s.id)).toEqual(["step-3", "step-2"]);
});

test("a publish the server refuses names the step, and the flow keeps its draft", async ({ page, app }) => {
  await open(
    page,
    app,
    "admin",
    flow({ steps: [{ type: "send_email", id: "step-1", subject: "Hi", template_id: TEMPLATE, from_name: null }] }),
    `flows/${FLOW}`,
    async (p) => {
      await p.route(new RegExp(`/api/v1/workspaces/[^/]+/flows/${FLOW}/publish$`), (route) =>
        route.fulfill({
          status: 422,
          contentType: "application/problem+json",
          json: {
            type: "urn:nm:problem:validation",
            title: "x",
            status: 422,
            errors: [
              { field: "steps[step-1]", message: "its template could not be read" },
              { field: "trigger", message: "that list no longer exists" },
            ],
          },
        }),
      );
    },
  );
  await page.getByRole("button", { name: "Publish and start" }).click();
  const step = page.getByRole("listitem", { name: "Send an email (step 1)" });
  await expect(step).toContainText("its template could not be read");
  await expect(page.getByRole("group", { name: "What to fix" })).toContainText("trigger: that list no longer exists");
  await expect(page.getByLabel("Subject", { exact: true })).toHaveValue("Hi");
});

test("a viewer can read the flow and change nothing", async ({ page, app }) => {
  await open(
    page,
    app,
    "viewer",
    flow({ status: "live", published_version: 1, changed_since_publish: false, steps: [{ type: "exit", id: "step-1" }] }),
  );
  await expect(page.getByText("Version 1 is running")).toBeVisible();
  await expect(page.getByRole("button", { name: "Save draft" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /Publish/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Pause" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Add step" })).toHaveCount(0);
  await expect(page.getByLabel("Name", { exact: true })).toBeDisabled();
});

test("the runs list shows who is where", async ({ page, app }) => {
  await open(page, app, "admin", flow({ status: "live", published_version: 1 }));
  const row = page.getByRole("row", { name: /ann@example.com/ });
  await expect(row).toContainText("In the flow");
  await expect(row).toContainText("step-2");
});

test("the builder has no accessibility violations", async ({ page, app }) => {
  await open(
    page,
    app,
    "admin",
    flow({
      steps: [
        { type: "send_email", id: "step-1", subject: "Hi", template_id: TEMPLATE, from_name: null },
        { type: "wait", id: "step-2", wait: { kind: "until_time", time: "09:00", weekday: 1 } },
        {
          type: "branch",
          id: "step-3",
          condition: { kind: "opened_email", step_id: "step-1" },
          yes: [{ type: "add_tag", id: "step-4", tag_id: TAG }],
          no: [{ type: "update_field", id: "step-5", field_key: "renewal", value: "2027-01-01" }],
        },
      ],
    }),
  );
  await expect(page.getByRole("heading", { name: "Welcome" })).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("an email that stopped on its own is flagged and a live flow can be resumed", async ({ page, app }) => {
  const seen = await open(
    page,
    app,
    "admin",
    flow({ status: "live", published_version: 1, changed_since_publish: false, attention: "the domain failed its checks" }),
    undefined,
    async (p, s) => {
      await p.route(new RegExp(`/api/v1/workspaces/[^/]+/flows/${FLOW}/resume$`), (route) => {
        s.posts.push("resume");
        return route.fulfill({ json: flow({ status: "live", published_version: 1, changed_since_publish: false }) });
      });
    },
  );
  await expect(page.getByText(/stopped sending: the domain failed its checks/)).toBeVisible();
  await page.getByRole("button", { name: "Resume" }).click();
  await expect(page.getByText(/stopped sending/)).toHaveCount(0);
  expect(seen.posts).toEqual(["resume"]);
});

test("a pick the server holds as the nil id shows as not chosen and is not a change", async ({ page, app }) => {
  const NIL = "00000000-0000-0000-0000-000000000000";
  await open(
    page,
    app,
    "admin",
    flow({ steps: [{ type: "add_tag", id: "step-1", tag_id: NIL }], trigger: { kind: "tag_added", tag_id: NIL } }),
  );
  await expect(page.getByRole("heading", { name: "Welcome" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Save draft" })).toBeDisabled();
});
