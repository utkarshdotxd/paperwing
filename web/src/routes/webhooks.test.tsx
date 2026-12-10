// SPDX-License-Identifier: AGPL-3.0-only

// The webhooks screen, against stubbed API answers.

import AxeBuilder from "@axe-core/playwright";
import { type Page, expect } from "@playwright/test";

import type { components } from "../api/schema";
import { test } from "../../e2e/support/app";

type Me = components["schemas"]["MeResponse"];
type Endpoint = components["schemas"]["Endpoint"];

const WS = "11111111-1111-4111-8111-111111111111";
const HOOK: Endpoint = {
  id: "55555555-5555-4555-8555-555555555555",
  url: "https://example.com/hook",
  description: "CRM",
  events: ["contact.created"],
  enabled: true,
  created_at: "2026-12-11T10:00:00Z",
  updated_at: "2026-12-11T10:00:00Z",
};

async function open(page: Page, app: string, role: "admin" | "viewer", items: Endpoint[]) {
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
  await page.route(/\/webhook-event-types$/, (route) =>
    route.fulfill({ json: { types: ["contact.created", "message.bounced"] } }),
  );
  const posts: Record<string, unknown>[] = [];
  const tests: string[] = [];
  await page.route(/\/api\/v1\/workspaces\/[^/]+\/webhooks$/, (route) => {
    const req = route.request();
    if (req.method() === "POST") {
      posts.push(req.postDataJSON() as Record<string, unknown>);
      return route.fulfill({ status: 201, json: { endpoint: HOOK, secret: "whsec_c2VjcmV0" } });
    }
    return route.fulfill({ json: { items } });
  });
  await page.route(/\/webhooks\/[^/]+\/test$/, (route) => {
    tests.push(route.request().url());
    return route.fulfill({ status: 202 });
  });
  await page.route(/\/webhooks\/[^/]+\/deliveries$/, (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: "66666666-6666-4666-8666-666666666666",
            event_id: "77777777-7777-4777-8777-777777777777",
            event_type: "contact.created",
            state: "pending",
            attempts: 2,
            last_status: 500,
            last_error: "the endpoint answered 500",
            created_at: "2026-12-11T10:00:00Z",
            next_attempt_at: "2026-12-11T10:05:00Z",
            delivered_at: null,
          },
        ],
      },
    }),
  );
  await page.goto(`${app}/w/acme/webhooks`);
  return { posts, tests };
}

test("an admin adds a webhook and sees its secret once", async ({ page, app }) => {
  const { posts } = await open(page, app, "admin", []);
  await expect(page.getByText("No webhooks yet.")).toBeVisible();
  await page.getByLabel("Address").fill("https://example.com/hook");
  await page.getByLabel("contact.created").check();
  await page.getByRole("button", { name: "Add webhook" }).click();
  await expect(page.getByTestId("webhook-secret")).toHaveText("whsec_c2VjcmV0");
  expect(posts).toEqual([{ url: "https://example.com/hook", description: null, events: ["contact.created"] }]);
  await page.getByRole("button", { name: "I've stored it" }).click();
  await expect(page.getByTestId("webhook-secret")).toHaveCount(0);
});

test("the list shows what each address hears, and a test can be sent", async ({ page, app }) => {
  const { tests } = await open(page, app, "admin", [HOOK]);
  await expect(page.getByText("contact.created").first()).toBeVisible();
  await page.getByRole("button", { name: "Send test to https://example.com/hook" }).click();
  await expect(page.getByRole("status")).toContainText("A test event is on its way");
  expect(tests).toHaveLength(1);
});

test("the delivery log shows what went wrong", async ({ page, app }) => {
  await open(page, app, "admin", [HOOK]);
  await page.getByRole("button", { name: "Deliveries of https://example.com/hook" }).click();
  await expect(page.getByText("the endpoint answered 500")).toBeVisible();
  await expect(page.getByRole("button", { name: "Send again: contact.created" })).toBeVisible();
});

test("a viewer is told an admin sets webhooks up", async ({ page, app }) => {
  await open(page, app, "viewer", []);
  await expect(page.getByText("Webhooks are set up by a workspace admin.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Add webhook" })).toHaveCount(0);
});

test("the screen has no accessibility violations", async ({ page, app }) => {
  await open(page, app, "admin", [HOOK]);
  await expect(page.getByRole("heading", { name: "Webhooks" })).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});
