// SPDX-License-Identifier: AGPL-3.0-only

import type { ReactNode } from "react";

/**
 * A titled block on a screen of several: a white rounded surface with a hairline, the way a
 * grouped list sits on a Settings page. `title` is an `<h3>`; the screen's own title is the `<h2>`.
 */
export function Section({
  title,
  hint,
  children,
  wide,
}: {
  title: string;
  hint?: ReactNode;
  children: ReactNode;
  /** Steps and tables want the full width; a form reads better narrow. */
  wide?: boolean;
}) {
  return (
    <section
      className={`card mt-6 rounded-lg border border-border bg-surface p-6 shadow-card ${wide ? "" : "max-w-3xl"}`}
    >
      <h3 className="text-lg font-semibold">{title}</h3>
      {hint ? <p className="mt-1 text-fg-muted">{hint}</p> : null}
      {children}
    </section>
  );
}
