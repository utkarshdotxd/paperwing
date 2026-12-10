// SPDX-License-Identifier: AGPL-3.0-only

// The sending limits screen and the notice banner, against stubbed API answers.

import AxeBuilder from "@axe-core/playwright";
import { type Page, expect } from "@playwright/test";

import type { components } from "../api/schema";
import { test } from "../../e2e/support/app";

type Me = components["schemas"]["MeResponse"];
type Notices = components["schemas"]["Notices"];

const WS = "11111111-1111-4111-8111-111111111111";
const CAMPAIGN = "33333333-3333-4333-8333-333333333333";
const LIMITS = { auto_pause: true, min_sample: 1000, max_complaint_rate: 0.3, max_hard_bounce_rate: 5 };
const NOTICES: Notices = {
  unread: 1,
  data: [
    {
      id: "44444444-4444-4444-8444-444444444444",
      kind: "campaign_auto_paused",
      campaign_id: CAMPAIGN,
      title: "“Spring” was paused",
      body: "Paused automatically: 0.40% of the 1000 emails sent were reported as spam, over your limit of 0.30%.",
      created_at: "2026-12-10T10:00:00Z",
      read_at: null,
    },
  ],
};

async function open(page: Page, app: string, role: "admin" | "viewer", notices: Notices, path = "safety") {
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
  const puts: Record<string, unknown>[] = [];
  let reads = 0;
  let current = notices;
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/safety$/, (route) => {
    const req = route.request();
    if (req.method() === "PUT") {
      const body = req.postDataJSON() as Record<string, unknown>;
      puts.push(body);
      if (body["max_complaint_rate"] === 500) {
        return route.fulfill({
          status: 422,
          contentType: "application/problem+json",
          json: { type: "validation", title: "x", status: 422, errors: [{ field: "max_complaint_rate", message: "must be above 0 and at most 100" }] },
        });
      }
      return route.fulfill({ json: body });
    }
    return route.fulfill({ json: LIMITS });
  });
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/notices$/, (route) => route.fulfill({ json: current }));
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/notices\/read$/, (route) => {
    reads += 1;
    current = { unread: 0, data: current.data.map((n) => ({ ...n, read_at: "2026-12-10T11:00:00Z" })) };
    return route.fulfill({ status: 204 });
  });
  await page.goto(`${app}/w/acme/${path}`);
  return { puts, reads: () => reads };
}

test("an admin saves the limits as typed", async ({ page, app }) => {
  const { puts } = await open(page, app, "admin", { unread: 0, data: [] });
  await page.getByLabel("Spam complaints, % of emails sent").fill("0.1");
  await page.getByLabel("Judge a campaign after this many emails").fill("500");
  await page.getByRole("button", { name: "Save limits" }).click();
  await expect(page.getByText("Saved.")).toBeVisible();
  expect(puts).toEqual([{ auto_pause: true, min_sample: 500, max_complaint_rate: 0.1, max_hard_bounce_rate: 5 }]);
});

test("a limit the server refuses is shown on its field", async ({ page, app }) => {
  await open(page, app, "admin", { unread: 0, data: [] });
  await page.getByLabel("Spam complaints, % of emails sent").fill("500");
  await page.getByRole("button", { name: "Save limits" }).click();
  await expect(page.getByText("must be above 0 and at most 100")).toBeVisible();
});

test("a viewer sees the limits and cannot change them", async ({ page, app }) => {
  await open(page, app, "viewer", { unread: 0, data: [] });
  await expect(page.getByLabel("Spam complaints, % of emails sent")).toBeDisabled();
  await expect(page.getByRole("button", { name: "Save limits" })).toHaveCount(0);
  await expect(page.getByText("Only an admin can change the limits.")).toBeVisible();
});

test("an unread notice shows above the page until it is marked read", async ({ page, app }) => {
  const { reads } = await open(page, app, "viewer", NOTICES);
  const banner = page.getByRole("region", { name: "Notices" });
  await expect(banner).toContainText("was paused");
  await expect(banner).toContainText("over your limit of 0.30%");
  await expect(banner.getByRole("link", { name: "Open the report" })).toHaveAttribute("href", new RegExp(`/campaigns/${CAMPAIGN}/report`));
  await banner.getByRole("button", { name: "Mark as read" }).click();
  await expect(banner).toHaveCount(0);
  expect(reads()).toBe(1);
});

test("the screen and the banner have no accessibility violations", async ({ page, app }) => {
  await open(page, app, "admin", NOTICES);
  await expect(page.getByRole("region", { name: "Notices" })).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});
