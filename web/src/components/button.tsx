// SPDX-License-Identifier: AGPL-3.0-only

import type { ComponentProps } from "react";

export type ButtonVariant = "solid" | "outline" | "ghost" | "danger-solid" | "danger-ghost";

const BASE =
  "inline-flex min-h-(--control-h) min-w-(--tap-min) cursor-pointer items-center justify-center gap-2 " +
  "rounded-full px-4 font-medium select-none disabled:cursor-not-allowed disabled:opacity-50";

const VARIANT: Record<ButtonVariant, string> = {
  // One per view.
  solid: "bg-accent text-on-accent hover:bg-accent-hover",
  // iOS's "tinted gray": no outline, a filled capsule that darkens a step on hover.
  outline: "bg-sunken text-fg hover:bg-border",
  ghost: "text-accent-text hover:bg-accent-subtle",
  "danger-solid": "bg-danger text-on-danger hover:bg-danger/90",
  "danger-ghost": "text-danger-text hover:bg-danger-subtle",
};

/** The classes of a button, for the one place that must style a link or a legacy constant as one. */
export function buttonClass(variant: ButtonVariant = "outline"): string {
  return `${BASE} ${VARIANT[variant]}`;
}

type ButtonProps = ComponentProps<"button"> & {
  variant?: ButtonVariant;
  /**
   * Keeps the label, so the width does not change, and says so to assistive technology. It does
   * not disable the button: a form submit is never disabled, it is validated on submit.
   */
  busy?: boolean;
};

export function Button({ variant = "outline", busy, className, type = "button", ...rest }: ButtonProps) {
  return (
    <button
      type={type}
      className={`${buttonClass(variant)}${className ? ` ${className}` : ""}`}
      aria-busy={busy || undefined}
      {...rest}
    />
  );
}
