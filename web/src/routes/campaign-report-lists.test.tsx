// SPDX-License-Identifier: AGPL-3.0-only

// The report's chart, range control, recipient lists and link table in a real browser, over the
// stubbed API (`campaign-stub.ts`).

import AxeBuilder from "@axe-core/playwright";
import { type Page, expect } from "@playwright/test";

import { test } from "../../e2e/support/app";
import { expectNoViolations } from "../../e2e/support/axe";
import type { ReportRecipient } from "./campaign-model";
import { REPORT, TWO, launched, openReport } from "./campaign-report-fixtures";

const who = (n: number, over: Partial<ReportRecipient> = {}): ReportRecipient => ({
  message_id: `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
  contact_id: `10000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
  email: `person${n}@example.test`,
  variant: 0,
  at: new Date(Date.UTC(2027, 2, 1, 10, 60 - n)).toISOString(),
  count: n,
  detail: null,
  ...over,
});

const day = (d: number, opens: number, clicks: number) => ({ at: `2027-03-0${d}T00:00:00Z`, opens, clicks });
const csv = (page: Page) => page.getByRole("link", { name: "Download CSV" });

test("the_chart_has_a_table_of_the_same_figures_and_a_day_chart_says_utc_days", async ({ page, app }) => {
  const c = launched();
  await openReport(
    page,
    app,
    { reports: { [c.id]: REPORT }, timelines: { [c.id]: { bucket: "day", buckets: [day(1, 5, 2), day(2, 0, 0), day(3, 3, 1)] } } },
    c,
    "opens",
  );
  const chart = page.getByRole("img", { name: "First opens and first clicks" });
  await expect(chart).toBeVisible();
  await expect(page.getByText("(UTC days)")).toBeVisible();
  // Zero buckets draw no bar but keep their row.
  await expect(chart.locator("rect")).toHaveCount(4);
  const table = page.getByRole("table", { name: "First opens and first clicks" });
  await expect(table.getByRole("row")).toHaveCount(4);
  await expect(table.getByRole("row").nth(2).getByRole("cell")).toHaveText(["0", "0"]);
  await expect(table.getByRole("row").nth(3).getByRole("cell")).toHaveText(["3", "1"]);
});

test("opens_shows_the_figures_and_hides_average_opens_with_no_opens", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c, "opens");
  await expect(page.locator("dt", { hasText: "Average opens per opener" }).locator("xpath=following-sibling::dd[1]")).toHaveText("2.0");
  await expect(page.getByText("Nothing to chart yet")).toBeVisible();

  const z = launched({ name: "Quiet" });
  await page.unrouteAll();
  await openReport(page, app, { reports: { [z.id]: { ...REPORT, unique_opens: 0, total_opens: 0, open_rate: 0 } } }, z, "opens");
  await expect(page.locator("dt", { hasText: "Unique opens" })).toBeVisible();
  await expect(page.locator("dt", { hasText: "Average opens" })).toHaveCount(0);
});

test("rows_show_email_time_and_count_and_an_erased_row_reads_erased_contact", async ({ page, app }) => {
  const c = launched();
  const recipients = { [c.id]: { opened: [who(1), who(2, { email: null })] } };
  await openReport(page, app, { reports: { [c.id]: REPORT }, recipients }, c, "opens");
  const rows = page.getByRole("table", { name: "First opened" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["person1@example.test", "1 Mar 2027, 10:59 UTC", "1"]);
  await expect(rows.nth(2).getByRole("cell").first()).toHaveText("Erased contact");
});

test("load_more_follows_the_cursor_and_appends_and_a_new_range_resets_the_list", async ({ page, app }) => {
  const c = launched();
  const opened = Array.from({ length: 5 }, (_, i) => who(i + 1));
  await openReport(page, app, { reports: { [c.id]: REPORT }, recipients: { [c.id]: { opened } }, pageSize: 2 }, c, "opens");
  const rows = page.getByRole("table", { name: "First opened" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await page.getByRole("button", { name: "Load more" }).click();
  await expect(rows).toHaveCount(5);
  await page.getByRole("button", { name: "Load more" }).click();
  await expect(rows).toHaveCount(6);
  await expect(page.getByRole("button", { name: "Load more" })).toHaveCount(0);

  // A range that excludes everything starts a new, empty list.
  await page.getByRole("button", { name: "Custom" }).click();
  await page.getByLabel("From").fill("2030-01-01T00:00");
  await page.getByRole("button", { name: "Apply range" }).click();
  await expect(page.getByText("Nothing in this date range.")).toBeVisible();
  await page.getByRole("button", { name: "All time" }).click();
  await expect(rows).toHaveCount(3);
});

test("all_time_is_an_open_range_and_a_custom_range_with_to_before_from_is_refused", async ({ page, app }) => {
  const c = launched();
  const { log } = await openReport(page, app, { reports: { [c.id]: REPORT }, recipients: { [c.id]: { opened: [who(1)] } } }, c, "opens");
  await expect(page.getByRole("table", { name: "First opened" })).toBeVisible();
  const asks = () => log.filter((x) => x.path.endsWith("/recipients")).length;
  expect(asks()).toBe(1);
  await page.getByRole("button", { name: "Custom" }).click();
  await page.getByLabel("From").fill("2027-03-02T00:00");
  await page.getByLabel("To").fill("2027-03-01T00:00");
  await page.getByRole("button", { name: "Apply range" }).click();
  await expect(page.getByRole("alert")).toContainText("before its start");
  expect(asks()).toBe(1);
  await page.getByRole("button", { name: "Last 7 days" }).click();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("the_csv_link_is_shown_to_an_admin_only_and_carries_the_kind_link_and_range", async ({ page, app }) => {
  const c = launched();
  const seed = { reports: { [c.id]: { ...REPORT, feedback_collected: true } }, recipients: { [c.id]: { opened: [who(1)] } } };
  await openReport(page, app, seed, c, "opens");
  await expect(csv(page)).toHaveAttribute("href", `/api/v1/workspaces/11111111-1111-4111-8111-111111111111/campaigns/${c.id}/report/recipients.csv?kind=opened`);
  await expect(csv(page)).toHaveAttribute("download", "");

  await page.unrouteAll();
  await openReport(page, app, seed, c, "opens", "viewer");
  await expect(page.getByRole("table", { name: "First opened" })).toBeVisible();
  await expect(csv(page)).toHaveCount(0);
});

test("the_most_popular_link_is_marked_and_a_link_row_lists_that_links_clickers", async ({ page, app }) => {
  const c = launched({ variants: TWO });
  const url = "https://example.test/sale";
  const recipients = { [c.id]: { clicked: [who(1, { detail: url, count: 3 }), who(2, { detail: "https://example.test/shoes?utm=spring" })] } };
  await openReport(page, app, { reports: { [c.id]: { ...REPORT, feedback_collected: true } }, recipients }, c, "links");
  const rows = page.getByRole("table", { name: "Clicks by link" }).getByRole("row");
  await expect(rows.nth(1)).toContainText("Most popular");
  await expect(rows.nth(2)).not.toContainText("Most popular");
  await expect(rows.nth(3)).not.toContainText("Most popular");
  await expect(page.locator("dt", { hasText: "Clicks per open" }).locator("xpath=following-sibling::dd[1]")).toHaveText("0.51");

  await expect(page.getByText("Who clicked https")).toHaveCount(0);
  await rows.nth(1).getByRole("button").click();
  const list = page.getByRole("table", { name: "First clicked" });
  await expect(list.getByRole("row")).toHaveCount(2);
  await expect(list).toContainText("person1@example.test");
  await expect(list).not.toContainText("person2@example.test");
});

test("the_totals_do_not_change_with_the_range_and_an_empty_list_says_why", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c, "bounces");
  await expect(page.getByText("Nothing has bounced.")).toBeVisible();
  await page.getByRole("link", { name: "Unsubscribes", exact: true }).click();
  await expect(page.getByText("Nobody has unsubscribed from this campaign.")).toBeVisible();
  await page.getByRole("link", { name: "Opens", exact: true }).click();
  await expect(page.locator("dt", { hasText: "Unique opens" }).locator("xpath=following-sibling::dd[1]")).toHaveText("41");
  await page.getByRole("button", { name: "Last 24 hours" }).click();
  await expect(page.locator("dt", { hasText: "Unique opens" }).locator("xpath=following-sibling::dd[1]")).toHaveText("41");
  await expect(page.getByText("Totals are all time")).toBeVisible();
});

test("a_bounce_shows_its_reason", async ({ page, app }) => {
  const c = launched();
  const recipients = { [c.id]: { bounced: [who(1, { count: null, detail: "550 5.1.1 no such mailbox" })] } };
  await openReport(page, app, { reports: { [c.id]: REPORT }, recipients }, c, "bounces");
  await expect(page.getByRole("table", { name: "Bounced" })).toContainText("550 5.1.1 no such mailbox");
});

test("every_populated_tab_passes_axe_in_both_themes", async ({ page, app }) => {
  const c = launched({ variants: TWO });
  const url = "https://example.test/sale";
  const seed = {
    reports: { [c.id]: { ...REPORT, feedback_collected: true } },
    timelines: { [c.id]: { bucket: "day" as const, buckets: [day(1, 5, 2), day(2, 0, 0), day(3, 3, 1)] } },
    recipients: {
      [c.id]: {
        opened: [who(1), who(2, { email: null, variant: 1 })],
        clicked: [who(1, { detail: url })],
        bounced: [who(3, { count: null, detail: "550 5.1.1 no such mailbox" })],
        complained: [who(5, { count: null, detail: "abuse report" })],
        unsubscribed: [who(4, { count: null })],
      },
    },
    domains: { [c.id]: { domains: [{ domain: "example.test", sent: 3, unique_opens: 2, unique_clicks: 1, bounced: 1 }] } },
  };
  await openReport(page, app, seed, c, "overview");
  for (const theme of ["light", "dark"] as const) {
    await page.evaluate((t) => document.documentElement.setAttribute("data-theme", t), theme);
    for (const tab of ["overview", "opens", "links", "bounces", "complaints", "unsubscribes", "devices", "domains"]) {
      await page.getByRole("navigation", { name: "Report sections" }).getByRole("link", { name: tab, exact: false }).first().click();
      await expect(page).toHaveURL(new RegExp(`tab=${tab}$`));
      if (tab === "opens") await expect(page.getByRole("table", { name: "First opened" })).toBeVisible();
      if (tab === "links") await page.getByRole("button", { name: /Show who clicked/ }).first().click();
      if (tab === "domains") await expect(page.getByRole("table", { name: /By recipient domain/ })).toBeVisible();
      await expectNoViolations(new AxeBuilder({ page }), `${tab}, ${theme}`);
    }
  }
});

test("a_launched_campaign_with_all_zero_buckets_says_there_is_nothing_to_chart", async ({ page, app }) => {
  const c = launched();
  await openReport(
    page,
    app,
    { reports: { [c.id]: REPORT }, timelines: { [c.id]: { bucket: "day", buckets: [day(1, 0, 0), day(2, 0, 0)] } } },
    c,
    "opens",
  );
  await expect(page.getByText("Nothing to chart yet")).toBeVisible();
  await expect(page.getByRole("img", { name: "First opens and first clicks" })).toHaveCount(0);
});

test("the_range_choice_survives_a_visit_to_another_tab", async ({ page, app }) => {
  const c = launched();
  await openReport(page, app, { reports: { [c.id]: REPORT } }, c, "opens");
  await page.getByRole("button", { name: "Last 7 days" }).click();
  await page.getByRole("link", { name: "Overview", exact: true }).click();
  await page.getByRole("link", { name: "Opens", exact: true }).click();
  await expect(page.getByRole("button", { name: "Last 7 days" })).toHaveAttribute("aria-pressed", "true");
});
