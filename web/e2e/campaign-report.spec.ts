// SPDX-License-Identifier: AGPL-3.0-only

import AxeBuilder from "@axe-core/playwright";
import { type BrowserContext, type Page, expect, test } from "@playwright/test";

import { expectNoViolations } from "./support/axe";
import { ADMIN_EMAIL, ADMIN_PASSWORD } from "./support/server";

/**
 * The campaign report against the real API. The harness never sends mail, so there is no
 * populated data here: this pins the real API's shapes, its roles and its tenancy, and the
 * screen's page for a campaign that has not started. The populated screens are the component
 * tests (`src/routes/campaign-report*.test.tsx`) and the live check after a deploy.
 */
test.describe.configure({ mode: "serial" });

const SLUG = "reportco";
const OTHER_SLUG = "otherreportco";
const ZONE = "Europe/London";
const VIEWER = "viewer-report@example.com";
const VIEWER_PASSWORD = "viewer-report-password";
const DOMAIN = "mail.reportco.test";

let admin: BrowserContext;
let viewer: BrowserContext;
let page: Page;
let viewerPage: Page;
let workspaceId = "";
let otherWorkspaceId = "";
let otherCampaignId = "";
let campaignId = "";
let csrf = "";

const base = (ws = workspaceId) => `/api/v1/workspaces/${ws}`;

async function send(method: "post" | "put" | "patch", path: string, data?: unknown, ws = workspaceId) {
  const res = await admin.request[method](`${base(ws)}${path}`, { data, headers: { "X-CSRF-Token": csrf } });
  expect(res.ok(), `${method} ${path} -> ${res.status()} ${await res.text()}`).toBe(true);
  return res;
}

async function signIn(p: Page, email: string, password: string): Promise<void> {
  await p.goto("/login");
  await p.getByLabel("Email", { exact: true }).fill(email);
  await p.getByLabel("Password", { exact: true }).fill(password);
  await p.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(p.getByText(`Signed in as ${email}`)).toBeVisible();
}

const report = (id = campaignId) => `/w/${SLUG}/campaigns/${id}/report`;

test.beforeAll(async ({ browser }) => {
  test.setTimeout(180_000);
  admin = await browser.newContext();
  viewer = await browser.newContext();
  page = await admin.newPage();
  viewerPage = await viewer.newPage();

  await signIn(page, ADMIN_EMAIL, ADMIN_PASSWORD);
  for (const [slug, name] of [
    [SLUG, "Report Co"],
    [OTHER_SLUG, "Other Report Co"],
  ] as const) {
    await page.goto("/workspaces/new");
    await page.getByLabel("Slug", { exact: true }).fill(slug);
    await page.getByLabel("Workspace name", { exact: true }).fill(name);
    await page.getByLabel("Time zone", { exact: true }).selectOption(ZONE);
    await page.getByRole("button", { name: "Create workspace", exact: true }).click();
    await expect(page).toHaveURL(new RegExp(`/w/${slug}/members$`));
  }
  const me = (await (await admin.request.get("/api/v1/me")).json()) as {
    csrf_token: string;
    workspaces: { id: string; slug: string }[];
  };
  csrf = me.csrf_token;
  workspaceId = me.workspaces.find((w) => w.slug === SLUG)?.id ?? "";
  otherWorkspaceId = me.workspaces.find((w) => w.slug === OTHER_SLUG)?.id ?? "";

  const invite = (await (await send("post", "/invites", { email: VIEWER, role: "viewer" })).json()) as { invite_url: string };
  await viewerPage.goto(new URL(invite.invite_url).pathname);
  await viewerPage.getByLabel("Your name", { exact: true }).fill("viewer report");
  await viewerPage.getByLabel("Password", { exact: true }).fill(VIEWER_PASSWORD);
  await viewerPage.getByRole("button", { name: "Accept", exact: true }).click();
  await expect(viewerPage.getByText(`Signed in as ${VIEWER}`)).toBeVisible();

  // A scheduled campaign: it has its list, template, sender and a postal address, and has not started.
  const listId = ((await (await send("post", "/lists", { name: "Newsletter", double_optin: false })).json()) as { id: string }).id;
  const templateId = (
    (await (
      await send("post", "/templates", {
        name: "Welcome",
        kind: "blocks",
        tree: { blocks: [{ type: "Text", runs: [{ type: "Text", text: "Hello there", marks: [] }] }] },
      })
    ).json()) as { id: string }
  ).id;
  const domainId = ((await (await send("post", "/sending-domains", { domain: DOMAIN, signing: "relay" })).json()) as { id: string }).id;
  await send("patch", `/sending-domains/${domainId}`, { send_unverified_acknowledged: true });
  await send("put", "/brand-kit", { logo_url: null, palette: {}, font_stack: null, footer: { address: "1 Main Street, Springfield" } });
  campaignId = ((await (await send("post", "/campaigns", { name: "Report push" })).json()) as { id: string }).id;
  await send("patch", `/campaigns/${campaignId}`, {
    list_ids: [listId],
    variants: [{ subject: "Report is here", template_id: templateId }],
    sending_domain_id: domainId,
    from_local_part: "news",
    from_name: "Report Co",
  });
  const tomorrow = new Date(Date.now() + 2 * 86_400_000).toISOString().slice(0, 10);
  await send("post", `/campaigns/${campaignId}/schedule`, { mode: "instant", zone: ZONE, local: `${tomorrow}T09:30` });

  otherCampaignId = ((await (await send("post", "/campaigns", { name: "Secret of the other tenant" }, otherWorkspaceId)).json()) as { id: string }).id;
});

test.afterAll(async () => {
  await admin.close();
  await viewer.close();
});

test("an_unlaunched_campaigns_report_page_says_so", async () => {
  await page.goto(report());
  await expect(page.getByRole("heading", { name: "Report: Report push", level: 2 })).toBeVisible();
  await expect(page.getByText("This campaign has not started sending, so it has no report yet.")).toBeVisible();
  await expect(page.locator("dt")).toHaveCount(0);
});

test("every_report_endpoint_answers_empty_for_a_campaign_that_has_not_started_and_never_an_error", async () => {
  const get = (path: string) => admin.request.get(`${base()}/campaigns/${campaignId}/report${path}`);
  const overview = await get("");
  expect(overview.status()).toBe(200);
  expect(await overview.json()).toMatchObject({ sent: 0, unique_opens: 0, open_rate: null, click_rate: null, variants: [], links: [] });
  const timeline = await get("/timeline");
  expect(timeline.status()).toBe(200);
  expect(((await timeline.json()) as { buckets: unknown[] }).buckets).toEqual([]);
  for (const kind of ["opened", "clicked", "bounced", "unsubscribed"]) {
    const list = await get(`/recipients?kind=${kind}`);
    expect(list.status(), kind).toBe(200);
    expect(await list.json()).toEqual({ data: [], next_cursor: null });
  }
  const domains = await get("/domains");
  expect(domains.status()).toBe(200);
  expect(await domains.json()).toEqual({ domains: [] });
  // The CSV is a header and nothing else.
  const file = await get("/recipients.csv?kind=opened");
  expect(file.status()).toBe(200);
  expect(file.headers()["content-type"]).toContain("text/csv");
  expect((await file.text()).trim()).toBe("email,kind,at,count,variant,detail");
});

test("the_csv_is_for_an_admin_only_and_the_screen_offers_it_to_no_viewer", async () => {
  const asViewer = await viewer.request.get(`${base()}/campaigns/${campaignId}/report/recipients.csv?kind=opened`);
  expect(asViewer.status()).toBe(403);
  // A viewer can read the figures.
  const figures = await viewer.request.get(`${base()}/campaigns/${campaignId}/report`);
  expect(figures.status()).toBe(200);
  await viewerPage.goto(report());
  await expect(viewerPage.getByText("This campaign has not started sending, so it has no report yet.")).toBeVisible();
  await expect(viewerPage.getByRole("link", { name: "Download CSV" })).toHaveCount(0);
});

test("a_bad_range_or_cursor_is_a_422_and_never_a_500", async () => {
  const get = (q: string) => admin.request.get(`${base()}/campaigns/${campaignId}/report/${q}`);
  expect((await get("timeline?from=2027-03-02T00:00:00Z&to=2027-03-01T00:00:00Z")).status()).toBe(422);
  expect((await get("recipients?kind=opened&cursor=garbage")).status()).toBe(422);
  expect((await get("recipients?kind=nonsense")).status()).toBe(400);
});

test("another_workspaces_campaign_report_is_a_404_page_and_a_404_from_every_endpoint", async () => {
  await page.goto(report(otherCampaignId));
  await expect(page.getByText("This campaign no longer exists", { exact: false })).toBeVisible();
  await expect(page.getByText("Secret of the other tenant")).toHaveCount(0);
  for (const path of ["", "/timeline", "/recipients?kind=opened", "/recipients.csv?kind=opened", "/domains"]) {
    const res = await admin.request.get(`${base()}/campaigns/${otherCampaignId}/report${path}`);
    expect(res.status(), path).toBe(404);
  }
});

test("the_report_page_passes_axe_in_both_themes", async ({ browser }) => {
  for (const theme of ["light", "dark"] as const) {
    const context = await browser.newContext({ storageState: await admin.storageState(), colorScheme: theme });
    const p = await context.newPage();
    await p.addInitScript((t) => localStorage.setItem("theme", t), theme);
    await p.goto(report());
    await expect(p.getByText("This campaign has not started sending")).toBeVisible();
    await expect(p.locator("html")).toHaveAttribute("data-theme", theme);
    await expectNoViolations(new AxeBuilder({ page: p }), `report page, ${theme}`);
    await context.close();
  }
});
