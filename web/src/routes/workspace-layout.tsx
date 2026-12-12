// SPDX-License-Identifier: AGPL-3.0-only

import { Link, Outlet, useNavigate, useParams, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";

import { CommandPalette, type Destination } from "../components/command-palette";
import { Icon, type IconName } from "../components/icons";
import { NoticeBanner } from "../components/notice-banner";
import { atLeast } from "../lib/roles";
import { signOut, useMe } from "../lib/session";
import { setTheme, useTheme } from "../lib/theme";
import { SELECT } from "../lib/ui";

/**
 * The workspace the `$slug` in the URL names, resolved from `/me.workspaces` — the same list the
 * switcher is built from. It is `null` while `/me` is loading and for any slug the signed-in
 * person is not a member of.
 *
 * Membership is deliberately the only thing consulted: the API answers 404 for another tenant's
 * workspace and never 403, so asking the server about a slug we have no standing in could only
 * tell us something the server refuses to say. The screens behind this are still every one of
 * them authorised server-side on each request.
 */
export function useWorkspace() {
  const { slug } = useParams({ from: "/w/$slug" });
  const me = useMe();
  return { me, slug, workspace: me.data?.workspaces.find((w) => w.slug === slug) ?? null };
}

type WsPath =
  | "/w/$slug/contacts"
  | "/w/$slug/lists"
  | "/w/$slug/forms"
  | "/w/$slug/imports"
  | "/w/$slug/segments"
  | "/w/$slug/tags"
  | "/w/$slug/custom-fields"
  | "/w/$slug/suppressions"
  | "/w/$slug/relays"
  | "/w/$slug/sending-domains"
  | "/w/$slug/templates"
  | "/w/$slug/campaigns"
  | "/w/$slug/flows"
  | "/w/$slug/brand-kit"
  | "/w/$slug/members"
  | "/w/$slug/feedback-sources"
  | "/w/$slug/safety"
  | "/w/$slug/api-keys"
  | "/w/$slug/webhooks"
  | "/w/$slug/audit-log";

type Item = { to: WsPath; label: string; icon: IconName; admin?: boolean };

/** The navigation, grouped by what a person is trying to do, not by what the database calls it. */
const GROUPS: { title: string; items: Item[] }[] = [
  {
    title: "Marketing",
    items: [
      { to: "/w/$slug/campaigns", label: "Campaigns", icon: "campaigns" },
      { to: "/w/$slug/flows", label: "Automations", icon: "flows" },
      { to: "/w/$slug/templates", label: "Templates", icon: "templates" },
      { to: "/w/$slug/brand-kit", label: "Brand kit", icon: "brand" },
    ],
  },
  {
    title: "Audience",
    items: [
      { to: "/w/$slug/contacts", label: "Contacts", icon: "contacts" },
      { to: "/w/$slug/lists", label: "Lists", icon: "lists" },
      { to: "/w/$slug/segments", label: "Segments", icon: "segments" },
      { to: "/w/$slug/tags", label: "Tags", icon: "tags" },
      { to: "/w/$slug/custom-fields", label: "Custom fields", icon: "fields" },
      { to: "/w/$slug/forms", label: "Forms", icon: "forms" },
      { to: "/w/$slug/imports", label: "Import", icon: "import" },
      { to: "/w/$slug/suppressions", label: "Suppressions", icon: "suppress" },
    ],
  },
  {
    title: "Delivery",
    items: [
      { to: "/w/$slug/relays", label: "Relays", icon: "relays" },
      { to: "/w/$slug/sending-domains", label: "Sending domains", icon: "domains" },
      { to: "/w/$slug/feedback-sources", label: "Feedback sources", icon: "feedback", admin: true },
      { to: "/w/$slug/safety", label: "Sending limits", icon: "limits", admin: true },
    ],
  },
  {
    title: "Workspace",
    items: [
      { to: "/w/$slug/members", label: "Members", icon: "members" },
      { to: "/w/$slug/api-keys", label: "API keys", icon: "keys", admin: true },
      { to: "/w/$slug/webhooks", label: "Webhooks", icon: "webhooks", admin: true },
      { to: "/w/$slug/audit-log", label: "Audit log", icon: "audit", admin: true },
    ],
  },
];

export default function WorkspaceLayout() {
  const navigate = useNavigate();
  const { me, workspace } = useWorkspace();
  const [open, setOpen] = useState(false);
  const [palette, setPalette] = useState(false);
  const path = useRouterState({ select: (r) => r.location.pathname });

  // A drawer that stays open after the tap that chose a screen is a drawer in the way.
  useEffect(() => setOpen(false), [path]);
  useEffect(() => {
    if (!open) return;
    const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, [open]);

  // Ctrl/⌘ K from anywhere, even a field: the same chord every Mac app uses for "go to".
  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPalette((p) => !p);
      }
    };
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, []);

  if (me.isPending || !me.data) return <Shell>Loading…</Shell>;
  if (!workspace) return <Shell>Workspace not found</Shell>;

  const admin = atLeast(workspace.role, "admin");
  const destinations: Destination[] = GROUPS.flatMap((g) =>
    g.items
      .filter((i) => !i.admin || admin)
      .map((i) => ({
        label: i.label,
        group: g.title,
        icon: i.icon,
        go: () => void navigate({ to: i.to, params: { slug: workspace.slug } }),
      })),
  );

  return (
    <div data-app className="min-h-dvh lg:grid lg:grid-cols-[16.5rem_minmax(0,1fr)]">
      <header className="sticky top-0 z-30 flex items-center gap-3 border-b border-(--glass-border) bg-glass px-4 py-2.5 backdrop-blur-xl backdrop-saturate-150 lg:hidden">
        <button
          type="button"
          className="-ms-1.5 grid size-10 place-items-center rounded-full text-fg hover:bg-sunken"
          aria-label={open ? "Close menu" : "Open menu"}
          aria-expanded={open}
          aria-controls="sidebar"
          onClick={() => setOpen((o) => !o)}
        >
          <Icon name={open ? "close" : "menu"} />
        </button>
        <span className="flex items-center gap-2 font-semibold tracking-tight">
          <Icon name="logo" className="text-accent" /> Paperwing
        </span>
      </header>

      {open ? (
        <button
          type="button"
          aria-label="Close menu"
          tabIndex={-1}
          className="fixed inset-0 z-30 cursor-default bg-backdrop backdrop-blur-sm lg:hidden"
          onClick={() => setOpen(false)}
        />
      ) : null}

      <aside
        id="sidebar"
        className={
          "fixed inset-y-0 start-0 z-40 flex w-[16.5rem] flex-col border-e border-(--glass-border) bg-glass backdrop-blur-xl backdrop-saturate-150 " +
          "transition-[transform,visibility] duration-(--dur-3) ease-(--ease-out) " +
          "lg:sticky lg:top-0 lg:h-dvh lg:translate-x-0 lg:visible " +
          (open ? "translate-x-0" : "invisible max-lg:-translate-x-full")
        }
      >
        <div className="flex items-center gap-2.5 px-5 pt-5 pb-3">
          <span className="grid size-8 place-items-center rounded-[9px] bg-accent text-on-accent">
            <Icon name="logo" width="18" height="18" />
          </span>
          <h1 className="text-md font-semibold tracking-tight">Paperwing</h1>
        </div>

        <div className="px-4 pb-2">
          <label className="mb-1 block px-1 text-2xs font-semibold tracking-wider text-fg-muted uppercase" htmlFor="workspace">
            Workspace
          </label>
          <select
            id="workspace"
            className={`${SELECT} w-full font-medium`}
            value={workspace.slug}
            onChange={(event) =>
              void navigate({ to: "/w/$slug/members", params: { slug: event.target.value } })
            }
          >
            {me.data.workspaces.map((w) => (
              <option key={w.id} value={w.slug}>
                {w.name}
              </option>
            ))}
          </select>
          {me.data.is_instance_admin ? (
            <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 px-1 text-sm">
              <Link className="font-medium text-accent-text hover:underline" to="/workspaces/new">
                New workspace
              </Link>
              {/* Instance-wide, not this workspace's: a workspace admin never sees this. */}
              <Link className="font-medium text-accent-text hover:underline" to="/admin/suppressions">
                Instance suppressions
              </Link>
            </div>
          ) : null}
        </div>

        <div className="px-4 pb-1">
          <button
            type="button"
            onClick={() => setPalette(true)}
            className="flex min-h-9 w-full cursor-pointer items-center gap-2 rounded-md bg-sunken px-3 text-fg-muted hover:bg-border"
          >
            <Icon name="search" width="16" height="16" />
            <span className="flex-1 text-start">Search</span>
            <kbd className="rounded-xs border border-border bg-surface px-1.5 font-sans text-2xs">Ctrl K</kbd>
          </button>
        </div>

        <nav className="min-h-0 flex-1 overflow-y-auto px-3 pb-4" aria-label="Workspace">
          {GROUPS.map((g) => {
            const items = g.items.filter((i) => !i.admin || admin);
            if (items.length === 0) return null;
            return (
              <div key={g.title} className="mt-3 first:mt-1">
                <p className="px-3 pb-1 text-2xs font-semibold tracking-wider text-fg-muted uppercase">
                  {g.title}
                </p>
                <ul className="m-0 list-none p-0">
                  {items.map((i) => (
                    <li key={i.to}>
                      <NavItem slug={workspace.slug} item={i} />
                    </li>
                  ))}
                </ul>
              </div>
            );
          })}
        </nav>

        <div className="flex items-center gap-1 border-t border-(--glass-border) p-3">
          <p className="min-w-0 flex-1 truncate ps-2 text-xs text-fg-muted" title={me.data.email}>
            Signed in as {me.data.email}
          </p>
          <Link
            className={ICON}
            inactiveProps={{ className: ICON_IDLE }}
            activeProps={{ className: ICON_ACTIVE, "aria-current": "page" }}
            to="/account/security"
            aria-label="Account security"
            title="Account security"
          >
            <Icon name="account" />
          </Link>
          <ThemeToggle />
          <button type="button" className={`${ICON} ${ICON_IDLE}`} onClick={() => void signOut()} aria-label="Sign out" title="Sign out">
            <Icon name="signout" />
          </button>
        </div>
      </aside>

      <CommandPalette open={palette} onClose={() => setPalette(false)} destinations={destinations} />

      <main className="min-w-0">
        <div className="page-in mx-auto max-w-6xl px-5 py-8 sm:px-8 lg:px-10 lg:py-10 [&>section]:mt-0" key={path}>
          <NoticeBanner ws={workspace.id} slug={workspace.slug} />
          <Outlet />
        </div>
      </main>
    </div>
  );
}

const NAV =
  "flex min-h-8 items-center gap-3 rounded-md px-3 py-1 text-start font-medium cursor-pointer";
const NAV_IDLE = "text-fg-muted hover:bg-sunken hover:text-fg";
const NAV_ACTIVE = "bg-accent-subtle text-accent-text";
const ICON = "grid size-9 shrink-0 cursor-pointer place-items-center rounded-full";
const ICON_IDLE = "text-fg-muted hover:bg-sunken hover:text-fg";
const ICON_ACTIVE = "bg-accent-subtle text-accent-text";

function NavItem({ slug, item }: { slug: string; item: Item }) {
  return (
    <Link
      className={NAV}
      inactiveProps={{ className: NAV_IDLE }}
      to={item.to}
      params={{ slug }}
      preload="intent"
      activeProps={{ "aria-current": "page", className: NAV_ACTIVE }}
    >
      <Icon name={item.icon} />
      {item.label}
    </Link>
  );
}

function ThemeToggle() {
  const theme = useTheme();
  const next = theme === "dark" ? "light" : "dark";
  return (
    <button
      type="button"
      className={`${ICON} ${ICON_IDLE}`}
      onClick={() => setTheme(next)}
      aria-label={`Use ${next} theme`}
      title={`Use ${next} theme`}
    >
      <Icon name={theme === "dark" ? "sun" : "moon"} />
    </button>
  );
}

/** The chrome the loading and not-found states share, so they are not bare text. */
function Shell({ children }: { children: ReactNode }) {
  return (
    <main data-app className="mx-auto max-w-4xl p-8">
      <h1 className="flex items-center gap-2.5 text-xl font-semibold tracking-tight">
        <Icon name="logo" className="text-accent" /> Paperwing
      </h1>
      <p className="mt-6 text-fg-muted">{children}</p>
    </main>
  );
}
