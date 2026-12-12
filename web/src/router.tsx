// SPDX-License-Identifier: AGPL-3.0-only

import {
  Outlet,
  createRootRoute,
  createRoute,
  createRouter,
  lazyRouteComponent,
} from "@tanstack/react-router";

// Every route component is a lazy import: only the shell counts towards the 150 KB budget.
const rootRoute = createRootRoute({ component: () => <Outlet /> });

const homeRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/",
  component: lazyRouteComponent(() => import("./routes/home")),
});

const loginRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/login",
  component: lazyRouteComponent(() => import("./routes/login")),
});

const accountSecurityRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/account/security",
  component: lazyRouteComponent(() => import("./routes/account-security")),
});

// `invite_url` in the API's create-invite response points here.
const inviteRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/invite/$token",
  component: lazyRouteComponent(() => import("./routes/invite")),
});

// The named export, so the create-workspace form stays in home's chunk rather than a second one.
const newWorkspaceRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/workspaces/new",
  component: lazyRouteComponent(() => import("./routes/home"), "NewWorkspace"),
});

// The workspace shell: the switcher, the navigation, and "Workspace not found" for a slug the
// signed-in person is not a member of. Its children render inside its `Outlet`.
const workspaceRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/w/$slug",
  component: lazyRouteComponent(() => import("./routes/workspace-layout")),
});

const text = (value: unknown) => (typeof value === "string" && value !== "" ? value : undefined);

const pick = <T extends string>(value: unknown, allowed: readonly T[]) =>
  allowed.find((a) => a === value);

type ContactsSearch = {
  q?: string | undefined;
  sort?: "created" | "email" | undefined;
  dir?: "asc" | "desc" | undefined;
  list_id?: string | undefined;
  list_status?: "pending" | "subscribed" | "unsubscribed" | undefined;
  tag_id?: string | undefined;
};

// The view lives in the URL, so it can be linked and the back button works. An unknown value is
// dropped rather than rejected: a hand-edited link still opens.
const contactsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "contacts",
  // Optional keys, so a plain link to the contacts page need not spell out an empty search.
  validateSearch: (search: Record<string, unknown>): ContactsSearch => ({
    q: text(search["q"]),
    sort: pick(search["sort"], ["created", "email"]),
    dir: pick(search["dir"], ["asc", "desc"]),
    list_id: text(search["list_id"]),
    list_status: pick(search["list_status"], ["pending", "subscribed", "unsubscribed"]),
    tag_id: text(search["tag_id"]),
  }),
  component: lazyRouteComponent(() => import("./routes/contacts")),
});

const contactRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "contacts/$contactId",
  component: lazyRouteComponent(() => import("./routes/contact-detail")),
});

const listsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "lists",
  component: lazyRouteComponent(() => import("./routes/lists")),
});

// The named export, so the one lists chunk serves both screens.
const listRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "lists/$listId",
  component: lazyRouteComponent(() => import("./routes/lists"), "ListDetail"),
});

const formsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "forms",
  component: lazyRouteComponent(() => import("./routes/forms")),
});

const formRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "forms/$formId",
  component: lazyRouteComponent(() => import("./routes/form-detail")),
});

const segmentsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "segments",
  component: lazyRouteComponent(() => import("./routes/segments")),
});

const tagsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "tags",
  component: lazyRouteComponent(() => import("./routes/tags")),
});

const customFieldsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "custom-fields",
  component: lazyRouteComponent(() => import("./routes/custom-fields")),
});

const suppressionsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "suppressions",
  component: lazyRouteComponent(() => import("./routes/suppressions")),
});

// Outside the workspace tree on purpose: an instance-wide suppression belongs to no workspace,
// and it is gated on `is_instance_admin`, which a workspace admin is not. The named export keeps
// both suppression screens in the one chunk.
const instanceSuppressionsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/admin/suppressions",
  component: lazyRouteComponent(() => import("./routes/suppressions"), "InstanceSuppressions"),
});

const relaysRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "relays",
  component: lazyRouteComponent(() => import("./routes/relays")),
});

const feedbackSourcesRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "feedback-sources",
  component: lazyRouteComponent(() => import("./routes/feedback-sources")),
});

const safetyRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "safety",
  component: lazyRouteComponent(() => import("./routes/safety")),
});

const sendingDomainsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "sending-domains",
  component: lazyRouteComponent(() => import("./routes/sending-domains")),
});

const templatesRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "templates",
  component: lazyRouteComponent(() => import("./routes/templates")),
});

const templateRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "templates/$templateId",
  component: lazyRouteComponent(() => import("./routes/template-detail")),
});

const campaignsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "campaigns",
  component: lazyRouteComponent(() => import("./routes/campaigns")),
});

// The named export, so the one campaigns chunk serves both screens until W2 splits the detail out.
const flowsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "flows",
  component: lazyRouteComponent(() => import("./routes/flows")),
});

const flowRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "flows/$flowId",
  component: lazyRouteComponent(() => import("./routes/flow-detail")),
});

const campaignRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "campaigns/$campaignId",
  component: lazyRouteComponent(() => import("./routes/campaign-detail")),
});

const reportTabs = ["overview", "opens", "links", "bounces", "complaints", "unsubscribes", "devices", "domains"] as const;

// The tab is in the URL, so one can be linked; an unknown value opens the overview.
const campaignReportRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "campaigns/$campaignId/report",
  validateSearch: (search: Record<string, unknown>): { tab: (typeof reportTabs)[number] } => ({
    tab: pick(search["tab"], reportTabs) ?? "overview",
  }),
  component: lazyRouteComponent(() => import("./routes/campaign-report")),
});

const brandKitRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "brand-kit",
  component: lazyRouteComponent(() => import("./routes/brand-kit")),
});

const membersRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "members",
  component: lazyRouteComponent(() => import("./routes/members")),
});

const apiKeysRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "api-keys",
  component: lazyRouteComponent(() => import("./routes/api-keys")),
});

const webhooksRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "webhooks",
  component: lazyRouteComponent(() => import("./routes/webhooks")),
});

const auditLogRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "audit-log",
  component: lazyRouteComponent(() => import("./routes/audit-log")),
});

const importsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "imports",
  component: lazyRouteComponent(() => import("./routes/imports")),
});

const importRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "imports/$importId",
  component: lazyRouteComponent(() => import("./routes/import-detail")),
});

export const router = createRouter({
  routeTree: rootRoute.addChildren([
    homeRoute,
    loginRoute,
    accountSecurityRoute,
    inviteRoute,
    newWorkspaceRoute,
    instanceSuppressionsRoute,
    workspaceRoute.addChildren([
      contactsRoute,
      contactRoute,
      listsRoute,
      listRoute,
      formsRoute,
      formRoute,
      segmentsRoute,
      tagsRoute,
      customFieldsRoute,
      suppressionsRoute,
      relaysRoute,
      feedbackSourcesRoute,
      safetyRoute,
      webhooksRoute,
      sendingDomainsRoute,
      templatesRoute,
      templateRoute,
      campaignsRoute,
      campaignRoute,
      campaignReportRoute,
      flowsRoute,
      flowRoute,
      brandKitRoute,
      membersRoute,
      apiKeysRoute,
      auditLogRoute,
      importsRoute,
      importRoute,
    ]),
  ]),
  // Snappy: a screen's code is fetched when a pointer or focus gets near its link, so the click
  // finds it already loaded. 50ms of hover is the usual "they meant it" threshold.
  defaultPreload: "intent",
  defaultPreloadDelay: 50,
  scrollRestoration: true,
});

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
