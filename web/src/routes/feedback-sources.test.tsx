// SPDX-License-Identifier: AGPL-3.0-only

// The feedback-source screen against stubbed API answers, in a real browser. The point is the
// private key: the API never returns one, a PATCH keeps the stored key by leaving `private_key`
// out, and a key typed into the form must not outlive the dialog.

import AxeBuilder from "@axe-core/playwright";
import { type Page, expect } from "@playwright/test";

import type { components } from "../api/schema";
import { test } from "../../e2e/support/app";

type Source = components["schemas"]["FeedbackSourceView"];
type Me = components["schemas"]["MeResponse"];

const WS = "11111111-1111-4111-8111-111111111111";
const SOURCE: Source = {
  id: "c0000000-0000-4000-8000-000000000001",
  workspace_id: WS,
  name: "oci-ashburn",
  relay_id: null,
  kind: "oci",
  region: "us-ashburn-1",
  tenancy_ocid: "ocid1.tenancy.oc1..t",
  user_ocid: "ocid1.user.oc1..u",
  compartment_ocid: "ocid1.compartment.oc1..c",
  fingerprint: "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99",
  endpoint: null,
  has_private_key: true,
  enabled: true,
  last_polled_at: "2026-12-09T10:00:00Z",
  last_ok_at: "2026-12-09T10:00:00Z",
  last_error: null,
  last_error_at: null,
  consecutive_failures: 0,
  read_up_to: "2026-12-09T10:00:00Z",
  message: "Reading normally.",
};
const ROUTE = /\/api\/v1\/workspaces\/[^/]+\/feedback-sources(\/[^/?]+)?(\/check)?(\?.*)?$/;
const KEY = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----";

async function open(
  page: Page,
  app: string,
  rows: Source[],
  role: "admin" | "viewer" = "admin",
  check: unknown = { ok: true, log_records: 3, list_entries: 1, error: null },
) {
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
  await page.route("**/api/v1/me", (route) => route.fulfill({ json: me }));
  const writes: { method: string; url: string; body: Record<string, unknown> | null }[] = [];
  let listed = 0;
  await page.route(ROUTE, (route) => {
    const req = route.request();
    if (req.url().endsWith("/check")) {
      writes.push({ method: "POST", url: "check", body: null });
      return route.fulfill({ json: check });
    }
    if (req.method() === "GET") {
      listed += 1;
      return route.fulfill({ json: { data: rows } });
    }
    writes.push({
      method: req.method(),
      url: req.url(),
      body: req.method() === "DELETE" ? null : (req.postDataJSON() as Record<string, unknown>),
    });
    if (req.method() === "DELETE") return route.fulfill({ status: 204 });
    return route.fulfill({ status: req.method() === "POST" ? 201 : 200, json: SOURCE });
  });
  await page.goto(`${app}/w/acme/feedback-sources`);
  await expect(
    page
      .getByRole("row")
      .filter({ hasText: rows[0]?.name ?? "never matches" })
      .or(page.getByRole("heading", { name: "No feedback sources" }))
      .or(page.getByText("only a workspace admin")),
  ).toBeVisible();
  return { writes, listed: () => listed };
}

test("the list shows each source's status and the last error, and never a key", async ({ page, app }) => {
  await open(page, app, [
    SOURCE,
    {
      ...SOURCE,
      id: "c0000000-0000-4000-8000-000000000002",
      name: "failing",
      last_error: "OCI refused the credentials (401): The required information to complete authentication was not provided",
      last_error_at: "2026-12-09T10:05:00Z",
      consecutive_failures: 3,
    },
    { ...SOURCE, id: "c0000000-0000-4000-8000-000000000003", name: "idle", last_ok_at: null, last_polled_at: null },
    { ...SOURCE, id: "c0000000-0000-4000-8000-000000000004", name: "paused", enabled: false },
  ]);
  const row = (name: string) => page.getByRole("row").filter({ hasText: name });
  await expect(row("oci-ashburn").getByRole("cell").nth(2)).toContainText("Reading");
  await expect(row("failing").getByRole("cell").nth(2)).toContainText("Failing");
  await expect(row("failing").getByText(/OCI refused the credentials/)).toBeVisible();
  await expect(row("failing").getByText(/3 failures in a row/)).toBeVisible();
  await expect(row("idle").getByRole("cell").nth(2)).toContainText("Not read yet");
  await expect(row("paused").getByRole("cell").nth(2)).toContainText("Paused");
  await expect(page.getByRole("note")).toContainText("only records mail sent after Logging is turned on");
  await expect(page.locator("textarea")).toHaveCount(0);
});

test("adding a source sends the key once and the form is empty again afterwards", async ({ page, app }) => {
  const { writes } = await open(page, app, []);
  await page.getByRole("button", { name: "Add feedback source" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name", { exact: true }).fill("oci-new");
  await dialog.getByLabel("Region").fill("us-ashburn-1");
  await dialog.getByLabel("Tenancy OCID").fill("ocid1.tenancy.oc1..t");
  await dialog.getByLabel("User OCID").fill("ocid1.user.oc1..u");
  await dialog.getByLabel("Compartment OCID").fill("ocid1.compartment.oc1..c");
  await dialog.getByLabel("API key fingerprint").fill(SOURCE.fingerprint);
  await dialog.getByLabel("Private key", { exact: true }).fill(KEY);
  await dialog.getByRole("button", { name: "Add feedback source" }).click();
  await expect(dialog).toBeHidden();
  expect(writes).toHaveLength(1);
  expect(writes[0]!.body).toMatchObject({ name: "oci-new", region: "us-ashburn-1", private_key: KEY });

  // Opening the form again shows no trace of the key.
  await page.getByRole("button", { name: "Add feedback source" }).click();
  await expect(page.getByRole("dialog").getByLabel("Private key", { exact: true })).toHaveValue("");
});

test("a new source without a key is refused before anything is sent", async ({ page, app }) => {
  const { writes } = await open(page, app, []);
  await page.getByRole("button", { name: "Add feedback source" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name", { exact: true }).fill("oci-new");
  await dialog.getByLabel("Region").fill("us-ashburn-1");
  await dialog.getByLabel("Tenancy OCID").fill("ocid1.tenancy.oc1..t");
  await dialog.getByLabel("User OCID").fill("ocid1.user.oc1..u");
  await dialog.getByLabel("Compartment OCID").fill("ocid1.compartment.oc1..c");
  await dialog.getByLabel("API key fingerprint").fill(SOURCE.fingerprint);
  await dialog.getByRole("button", { name: "Add feedback source" }).click();
  await expect(dialog.getByRole("alert").filter({ hasText: "Paste the private key" })).toBeVisible();
  expect(writes).toEqual([]);
});

test("saving an untouched source sends no private_key, so the stored one stays", async ({ page, app }) => {
  const { writes } = await open(page, app, [SOURCE]);
  await page.getByRole("button", { name: "Edit feedback source oci-ashburn" }).click();
  await expect(page.getByLabel("Private key: set")).toHaveValue("");
  await page.getByRole("button", { name: "Save feedback source" }).click();
  await expect(page.getByRole("dialog")).toBeHidden();
  expect(writes).toHaveLength(1);
  expect(writes[0]!.body).not.toHaveProperty("private_key");
  expect(writes[0]!.body).toMatchObject({ name: "oci-ashburn", region: "us-ashburn-1" });
});

test("pasting a key on an edit replaces it", async ({ page, app }) => {
  const { writes } = await open(page, app, [SOURCE]);
  await page.getByRole("button", { name: "Edit feedback source oci-ashburn" }).click();
  await page.getByLabel("Private key: set").fill(KEY);
  await page.getByRole("button", { name: "Save feedback source" }).click();
  await expect(page.getByRole("dialog")).toBeHidden();
  expect(writes[0]!.body).toHaveProperty("private_key", KEY);
});

test("Check connection shows what it saw, and a refusal as an alert", async ({ page, app }) => {
  await open(page, app, [SOURCE]);
  await page.getByRole("button", { name: "Check connection for oci-ashburn" }).click();
  await expect(page.getByRole("status")).toContainText("Connected. In the last hour it saw 3 log records");

  await page.unroute(ROUTE);
  await page.route(ROUTE, (route) =>
    route.request().url().endsWith("/check")
      ? route.fulfill({
          json: { ok: false, log_records: null, list_entries: null, error: "OCI refused the credentials (401): nope" },
        })
      : route.fulfill({ json: { data: [SOURCE] } }),
  );
  await page.getByRole("button", { name: "Check connection for oci-ashburn" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "OCI refused the credentials" })).toBeVisible();
});

test("deleting asks first and then deletes", async ({ page, app }) => {
  const { writes } = await open(page, app, [SOURCE]);
  await page.getByRole("button", { name: "Delete feedback source oci-ashburn" }).click();
  await expect(page.getByRole("dialog")).toContainText("Addresses it already suppressed stay suppressed");
  await page.getByRole("button", { name: "Delete feedback source", exact: true }).click();
  await expect(page.getByRole("dialog")).toBeHidden();
  expect(writes.map((w) => w.method)).toEqual(["DELETE"]);
});

test("a viewer sees an explanation and no controls, and the API is never asked", async ({ page, app }) => {
  const { listed } = await open(page, app, [SOURCE], "viewer");
  await expect(page.getByText("only a workspace admin")).toBeVisible();
  await expect(page.getByRole("button", { name: /Edit|Delete|Add|Check/ })).toHaveCount(0);
  expect(listed()).toBe(0);
});

test("the screen has no accessibility violations, list and form", async ({ page, app }) => {
  await open(page, app, [SOURCE]);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.getByRole("button", { name: "Edit feedback source oci-ashburn" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});
