// SPDX-License-Identifier: AGPL-3.0-only

// The report page in a real browser: the screen makes real HTTP calls and `campaign-stub.ts`
// answers them from the in-memory source, which holds each campaign's report, timeline, recipients
// and domains.

import { type Page, expect } from "@playwright/test";

import { test } from "../../e2e/support/app";
import type { Call } from "./campaign-stub";
import { BETA, ONE, REPORT, TWO, launched, openReport } from "./campaign-report-fixtures";
import { blankCampaign } from "./campaign-mock";

const dd = (page: Page, label: string) => page.locator("dt", { hasText: new RegExp(`^${label.replace(/[()]/g, "\\$&")}$`) }).locator("xpath=following-sibling::dd[1]");
const reports = (log: Call[]) => log.filter((x) => x.method === "GET" && x.path.endsWith("/report"));

test("overview_shows_the_totals_the_rates_and_dashes_for_null", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  await expect(dd(page, "Sent")).toHaveText("90");
  await expect(dd(page, "Opened (approximate)")).toHaveText("41");
  await expect(dd(page, "Total opens")).toHaveText("82");
  await expect(dd(page, "Open rate")).toHaveText("45.6%");
  await expect(dd(page, "Click rate")).toHaveText("13.3%");
  await expect(dd(page, "Click-to-open rate")).toHaveText("29.3%");
  await expect(dd(page, "Unsubscribed")).toHaveText("3");

  // Nothing sent: every rate is a dash, never "0%".
  const z = launched({ name: "Quiet" });
  await page.unrouteAll();
  await openReport(
    page,
    app,
    { reports: { [z.id]: { ...REPORT, sent: 0, unique_opens: 0, unique_clicks: 0, total_opens: 0, open_rate: null, click_rate: null, click_to_open_rate: null, variants: [] } } },
    z,
  );
  for (const l of ["Open rate", "Click rate", "Click-to-open rate"]) await expect(dd(page, l)).toHaveText("\u2014");
});

test("the_variant_table_shows_only_with_two_or_more_variants", async ({ page, app }) => {
  const c = launched({ variants: TWO });
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  const t = page.getByRole("table", { name: "By variant" });
  await expect(t.getByRole("row")).toHaveCount(3);
  await expect(t.getByRole("row").nth(2).getByRole("cell")).toHaveText(["45", "21", "7", "46.7%", "15.6%"]);

  const one = launched({ variants: ONE });
  await page.unrouteAll();
  await openReport(page, app, { reports: { [one.id]: { ...REPORT, variants: REPORT.variants.slice(0, 1) } } }, one);
  await expect(dd(page, "Sent")).toHaveText("90");
  await expect(page.getByRole("table", { name: "By variant" })).toHaveCount(0);
});

test("the_opens_line_says_it_is_approximate", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  await expect(page.getByText("Opens are approximate: some mail apps load every image, others load none.")).toBeVisible();
});

test("refresh_reads_again_and_the_as_of_time_changes", async ({ page, app }) => {
  const c = launched({ state: "sending" });
  const held = { [c.id]: REPORT };
  const { log } = await openReport(page, app, { reports: held }, c);
  await expect(dd(page, "Sent")).toHaveText("90");
  await expect(page.getByText(/As of \d\d:\d\d:\d\d/)).toBeVisible();
  expect(reports(log)).toHaveLength(1);
  // Never on a timer.
  await new Promise((r) => setTimeout(r, 3000));
  expect(reports(log)).toHaveLength(1);

  held[c.id] = { ...REPORT, sent: 95 };
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(dd(page, "Sent")).toHaveText("95");
  expect(reports(log)).toHaveLength(2);
});

test("an_unlaunched_campaign_says_so_and_shows_no_figures", async ({ page, app }) => {
  const c = launched({ state: "scheduled", launched_at: null });
  const { log } = await openReport(page, app, {}, c);
  await expect(page.getByText("This campaign has not started sending, so it has no report yet.")).toBeVisible();
  await expect(page.locator("dt")).toHaveCount(0);
  expect(reports(log)).toHaveLength(0);
});

test("a_refusal_replaces_the_numbers", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  await expect(dd(page, "Sent")).toBeVisible();
  await page.route(/\/campaigns\/[^/]+\/report$/, (route) =>
    route.fulfill({
      status: 503,
      contentType: "application/problem+json",
      body: JSON.stringify({ type: "urn:nm:problem:report-too-slow", title: "Error", status: 503, detail: "the report took too long; try again" }),
    }),
  );
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("the report took too long");
  await expect(page.locator("dt")).toHaveCount(0);
});

test("domains_are_not_fetched_until_the_tab_opens", async ({ page, app }) => {
  const c = launched();
  const domains = { [c.id]: { domains: [
    { domain: "cruxhub.com", sent: 2, unique_opens: 2, unique_clicks: 1, bounced: 0 },
    { domain: "gmail.com", sent: 1, unique_opens: 1, unique_clicks: 1, bounced: 0 },
    { domain: "other", sent: 5, unique_opens: 0, unique_clicks: 0, bounced: 1 },
    { domain: null, sent: 1, unique_opens: 0, unique_clicks: 0, bounced: 0 },
  ] } };
  const { log } = await openReport(page, app, { reports: { [c.id]: REPORT }, domains }, c);
  await expect(dd(page, "Sent")).toBeVisible();
  const asked = () => log.filter((x) => x.path.endsWith("/report/domains")).length;
  expect(asked()).toBe(0);
  await page.getByRole("link", { name: "Domains", exact: true }).click();
  await expect(page).toHaveURL(/tab=domains$/);
  const t = page.getByRole("table", { name: /By recipient domain/ });
  await expect(t.getByRole("row").nth(1).getByRole("cell")).toHaveText(["2", "2", "1", "0"]);
  await expect(t.getByRole("row").nth(1)).toContainText("cruxhub.com");
  await expect(t).toContainText("Other domains");
  // An erased contact's domain is labelled, never blank.
  await expect(t).toContainText("Erased contacts");
  expect(asked()).toBe(1);
});

test("another_workspaces_campaign_has_no_report_to_read", async ({ page, app }) => {
  const c = blankCampaign(BETA, { name: "Beta secret", launched_at: "2027-03-01T09:30:00Z" });
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  await expect(page.getByText("This campaign no longer exists", { exact: false })).toBeVisible();
  await expect(page.getByText("Beta secret")).toHaveCount(0);
  await expect(page.locator("dt")).toHaveCount(0);
});

test("late_bounces_and_complaints_say_not_collected_until_a_source_reads", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c);
  for (const l of ["Bounced after sending", "Soft bounces (temporary)", "Reported as spam", "Spam complaint rate"]) {
    await expect(dd(page, l)).toHaveText("Not collected");
  }
  await expect(dd(page, "Bounce rate")).toHaveText("6.7%");

  const live = { ...REPORT, feedback_collected: true, late_hard_bounces: 2, soft_bounces: 5, complaints: 1, complaint_rate: 1 / 90 };
  await page.unrouteAll();
  await openReport(page, app, { reports: { [c.id]: live } }, c);
  await expect(dd(page, "Bounced after sending")).toHaveText("2");
  await expect(dd(page, "Soft bounces (temporary)")).toHaveText("5");
  await expect(dd(page, "Reported as spam")).toHaveText("1");
  await expect(dd(page, "Spam complaint rate")).toHaveText("1.1%");

  // A collected feedback source with no complaints is a real zero.
  await page.unrouteAll();
  await openReport(page, app, { reports: { [c.id]: { ...live, complaints: 0, complaint_rate: 0 } } }, c);
  await expect(dd(page, "Spam complaint rate")).toHaveText("0%");
});

test("the_complaints_tab_lists_who_reported_spam", async ({ page, app }) => {
  const c = launched();
  const recipients = { [c.id]: { complained: [{ message_id: "m1", contact_id: "c1", variant: 0, email: "angry@example.test", at: "2027-03-02T10:00:00Z", count: null, detail: "abuse report" }] } };
  await openReport(page, app, { reports: { [c.id]: { ...REPORT, feedback_collected: true } }, recipients }, c, "complaints");
  const t = page.getByRole("table", { name: "Reported as spam" });
  await expect(t).toContainText("angry@example.test");
  await expect(t).toContainText("abuse report");
});

test("the_complaints_tab_says_not_collected_and_not_nobody_when_no_source_reads", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c, "complaints");
  await expect(page.getByText("Spam complaints are not collected for this campaign")).toBeVisible();
  await expect(page.getByText("Nobody has reported this campaign as spam.")).toHaveCount(0);
});

test("what scanners did is shown apart and is in no other figure", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: { ...REPORT, filtered_opens: 12, filtered_clicks: 30 } } }, c);
  await expect(dd(page, "Opens and clicks by scanners, set aside")).toHaveText("12 and 30");
  await expect(dd(page, "Opened (approximate)")).toHaveText("41");
});

test("the devices tab counts readers and says what it does not know", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c, "overview");
  // After the stub, so it answers first.
  await page.route(/\/report\/devices$/, (route) =>
    route.fulfill({
      json: {
        opened: 10,
        unrecorded: 2,
        devices: [{ name: "mobile", unique_opens: 6 }, { name: "desktop", unique_opens: 2 }],
        clients: [{ name: "Apple Mail", unique_opens: 5 }, { name: "Gmail", unique_opens: 3 }],
      },
    }),
  );
  await page.getByRole("link", { name: "Devices", exact: true }).click();
  const devices = page.getByRole("table", { name: "By device" });
  await expect(devices).toContainText("Phone");
  await expect(devices.getByRole("row").nth(1).getByRole("cell")).toHaveText(["6"]);
  await expect(page.getByRole("table", { name: "By mail app or browser" })).toContainText("Apple Mail");
  await expect(page.getByText("Not recorded: 2")).toBeVisible();
  await expect(page.getByText("Where people are is not collected.")).toBeVisible();
});

test("running totals add each bucket to the ones before", async ({ page, app }) => {
  const c = launched();
  const buckets = [1, 2, 3].map((d) => ({ at: `2027-03-0${d}T00:00:00Z`, opens: d, clicks: 0 }));
  await openReport(page, app, { reports: { [c.id]: REPORT }, timelines: { [c.id]: { bucket: "day" as const, buckets } } }, c, "opens");
  const table = page.getByRole("table", { name: "First opens and first clicks" });
  await expect(table.getByRole("row").nth(3)).toContainText("3");
  await page.getByLabel("Show running totals").check();
  const running = page.getByRole("table", { name: "Running total of first opens and first clicks" });
  await expect(running.getByRole("row").nth(3)).toContainText("6");
});
