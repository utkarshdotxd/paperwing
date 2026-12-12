// SPDX-License-Identifier: AGPL-3.0-only

import type { ComponentProps } from "react";

/** Shared with `Select`: the two controls must look like one family. Width is the caller's. */
export const CONTROL =
  "min-h-(--control-h) rounded-md border border-border-strong bg-surface px-3 text-fg " +
  "placeholder:text-fg-subtle hover:border-fg-subtle focus-visible:border-accent " +
  "focus-visible:shadow-[0_0_0_4px_color-mix(in_srgb,var(--accent)_22%,transparent)] " +
  "focus-visible:outline-offset-0 disabled:cursor-not-allowed disabled:opacity-50 " +
  "aria-[invalid=true]:border-danger";

/** A native input. Give it a visible <label> (see `Field`); a placeholder is never a label. */
export function Input({ className, ...rest }: ComponentProps<"input">) {
  return <input className={`w-full ${CONTROL}${className ? ` ${className}` : ""}`} {...rest} />;
}
