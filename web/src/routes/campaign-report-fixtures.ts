// SPDX-License-Identifier: AGPL-3.0-only

// What the report page's component tests share: a launched campaign, a report to read, and the way
// a person gets to the page. Not a test file, so two test files can both import it.

import type { Page } from "@playwright/test";

import type { components } from "../api/schema";
import type { Campaign, Report } from "./campaign-model";
import { blankCampaign, mockCampaignSource, type MockState } from "./campaign-mock";
import { type Call, stubCampaignApi } from "./campaign-stub";

type Me = components["schemas"]["MeResponse"];

export const ACME = "11111111-1111-4111-8111-111111111111";
export const BETA = "33333333-3333-4333-8333-333333333333";
export const T1 = "aaaaaaaa-0000-4000-8000-000000000001";
export const ONE = [{ subject: "Spring is here", template_id: T1, from_name: null }];
export const TWO = [...ONE, { subject: "Spring has sprung", template_id: T1, from_name: null }];

export const launched = (over: Partial<Campaign> = {}) =>
  blankCampaign(ACME, { name: "Spring sale", state: "sent", launched_at: "2027-03-01T09:30:00Z", variants: ONE, ...over });

export const REPORT: Report = {
  sent: 90,
  failed: 4,
  bounced: 6,
  late_hard_bounces: 0,
  soft_bounces: 0,
  complaints: 0,
  filtered_opens: 0,
  filtered_clicks: 0,
  bounce_rate: 6 / 90,
  complaint_rate: null,
  feedback_collected: false,
  unique_opens: 41,
  unique_clicks: 12,
  unsubscribed: 3,
  total_opens: 82,
  open_rate: 41 / 90,
  click_rate: 12 / 90,
  click_to_open_rate: 12 / 41,
  launched_at: "2027-03-01T09:30:00Z",
  finished_at: "2027-03-01T09:45:00Z",
  variants: [
    { variant: 0, sent: 45, unique_opens: 20, unique_clicks: 5, total_opens: 40, open_rate: 20 / 45, click_rate: 5 / 45 },
    { variant: 1, sent: 45, unique_opens: 21, unique_clicks: 7, total_opens: 42, open_rate: 21 / 45, click_rate: 7 / 45 },
  ],
  links: [
    { variant: 0, link: 0, url: "https://example.test/sale", clicks: 15, unique_clicks: 9 },
    { variant: 0, link: 1, url: "https://example.test/shoes?utm=spring", clicks: 4, unique_clicks: 3 },
    { variant: 1, link: 0, url: "https://example.test/sale", clicks: 2, unique_clicks: 2 },
  ],
};

/** Open the page as `role` in workspace Acme, on `tab`. */
export async function openReport(
  page: Page,
  app: string,
  seed: Partial<MockState>,
  c: Campaign,
  tab = "overview",
  role: "admin" | "viewer" = "admin",
): Promise<{ log: Call[]; src: ReturnType<typeof mockCampaignSource> }> {
  const me: Me = {
    csrf_token: "t",
    display_name: "Ada",
    email: "ada@example.com",
    id: "22222222-2222-4222-8222-222222222222",
    is_instance_admin: false,
    passkey_count: 0,
    totp_enabled: false,
    workspaces: [
      { id: ACME, name: "Acme", role, slug: "acme" },
      { id: BETA, name: "Beta", role, slug: "beta" },
    ],
  };
  await page.route("**/api/v1/me", (route) => route.fulfill({ json: me }));
  const src = mockCampaignSource({ campaigns: [c], ...seed });
  const log = await stubCampaignApi(page, src);
  await page.goto(`${app}/w/acme/campaigns/${c.id}/report?tab=${tab}`);
  return { log, src };
}

