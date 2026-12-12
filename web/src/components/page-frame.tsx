// SPDX-License-Identifier: AGPL-3.0-only

import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";

import { signOut, useMe } from "../lib/session";
import { setTheme, useTheme } from "../lib/theme";
import { Icon } from "./icons";

/** The mark: the accent tile and the wing. One place, so the sign-in screen and the shell agree. */
export function Brand({ size = "md" }: { size?: "md" | "lg" }) {
  const big = size === "lg";
  return (
    <span
      className={
        "grid place-items-center bg-accent text-on-accent " +
        (big ? "size-14 rounded-[16px]" : "size-8 rounded-[9px]")
      }
    >
      <Icon name="logo" width={big ? 28 : 18} height={big ? 28 : 18} />
    </span>
  );
}

/**
 * A screen with no sidebar and nobody to show it to yet: sign in, an invitation. Centred, one
 * card, the product's mark above it. `title` is the `<h1>`.
 */
export function AuthPage({ title, children }: { title: string; children: ReactNode }) {
  return (
    <main data-app className="grid min-h-dvh place-items-center px-4 py-10">
      <div className="page-in w-full max-w-sm">
        <div className="flex flex-col items-center text-center">
          <Brand size="lg" />
          <h1 className="mt-6 text-2xl font-semibold">{title}</h1>
        </div>
        <div className="mt-6 rounded-xl border border-border bg-surface p-6 shadow-card [&_form>:first-child]:mt-0">{children}</div>
      </div>
    </main>
  );
}

const WIDTH = { xl: "max-w-2xl", "4xl": "max-w-4xl" } as const;

/**
 * A signed-in screen that lives outside any workspace: account security, the instance's
 * suppressions, a new workspace. A slim glass bar carries the brand, the theme and sign out;
 * `title` is the `<h1>`.
 */
export function StandalonePage({
  title,
  width = "xl",
  children,
}: {
  title: string;
  width?: "xl" | "4xl";
  children: ReactNode;
}) {
  const me = useMe();
  const theme = useTheme();
  const next = theme === "dark" ? "light" : "dark";
  return (
    <div data-app className="min-h-dvh">
      <header className="sticky top-0 z-30 border-b border-(--glass-border) bg-glass backdrop-blur-xl backdrop-saturate-150">
        <div className={`mx-auto flex items-center gap-3 px-5 py-2.5 sm:px-8 ${WIDTH[width]}`}>
          <Link to="/" className="flex items-center gap-2.5 font-semibold tracking-tight">
            <Brand /> Paperwing
          </Link>
          <span className="flex-1" />
          {me.data ? (
            <span className="hidden truncate text-sm text-fg-muted sm:inline">Signed in as {me.data.email}</span>
          ) : null}
          <button
            type="button"
            className="grid size-9 place-items-center rounded-full text-fg-muted hover:bg-sunken hover:text-fg"
            aria-label={`Use ${next} theme`}
            onClick={() => setTheme(next)}
          >
            <Icon name={theme === "dark" ? "sun" : "moon"} />
          </button>
          {me.data ? (
            <button
              type="button"
              className="inline-flex min-h-9 items-center gap-2 rounded-full px-3 font-medium text-fg-muted hover:bg-sunken hover:text-fg"
              onClick={() => void signOut()}
            >
              <Icon name="signout" /> Sign out
            </button>
          ) : null}
        </div>
      </header>
      <main className={`page-in mx-auto px-5 py-10 sm:px-8 ${WIDTH[width]}`}>
        <h1 className="text-2xl font-semibold">{title}</h1>
        {children}
      </main>
    </div>
  );
}
