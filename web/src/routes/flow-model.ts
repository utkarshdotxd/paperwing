// SPDX-License-Identifier: AGPL-3.0-only

/**
 * What the flow screens know of a flow: the generated types, the empty step of each kind, and the
 * edits to a tree of steps. Every edit returns a new tree; nothing here touches the network.
 *
 * A *list path* names one list of steps in the tree: `[]` is the flow's own, `[2, "yes"]` is the
 * yes arm of the branch at index 2, `[2, "yes", 0, "no"]` the no arm of a branch inside it.
 */

import type { components } from "../api/schema";

export type Flow = components["schemas"]["Flow"];
export type FlowSummary = components["schemas"]["FlowSummary"];
export type FlowInput = components["schemas"]["FlowInput"];
export type Step = components["schemas"]["Step"];
export type Trigger = components["schemas"]["Trigger"];
export type Reentry = components["schemas"]["Reentry"];
export type Wait = components["schemas"]["Wait"];
export type Condition = components["schemas"]["Condition"];
export type RunItem = components["schemas"]["RunItem"];
export type StepType = Step["type"];

export type ListPath = (number | "yes" | "no")[];

export const STEP_LABEL: Record<StepType, string> = {
  wait: "Wait",
  send_email: "Send an email",
  branch: "Branch on a condition",
  add_tag: "Add a tag",
  remove_tag: "Remove a tag",
  update_field: "Set a custom field",
  exit: "Exit the flow",
};

export const STEP_TYPES = Object.keys(STEP_LABEL) as StepType[];

export const TRIGGER_LABEL: Record<Trigger["kind"], string> = {
  list_joined: "Joins a list",
  tag_added: "Gets a tag",
  form_submitted: "Submits a form",
  link_clicked: "Clicks a link in a campaign",
  api_event: "An event is sent from your own system",
  date: "A date in a custom field comes",
};

export const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

const NIL = "00000000-0000-0000-0000-000000000000";

/** The server keeps a pick not yet made as the nil id; the builder shows it as `""`. */
function blankNil<T>(v: T): T {
  return JSON.parse(JSON.stringify(v), (_k, x) => (x === NIL ? "" : x)) as T;
}

/** The draft as the PUT takes it. */
export function toInput(f: Flow): FlowInput {
  return {
    name: f.name,
    list_id: f.list_id ?? null,
    sending_domain_id: f.sending_domain_id ?? null,
    from_local_part: f.from_local_part ?? null,
    from_name: f.from_name ?? null,
    reply_to: f.reply_to ?? null,
    trigger: blankNil(f.trigger ?? null),
    reentry: f.reentry,
    steps: blankNil(f.steps),
  };
}

/** A new step of this kind with nothing chosen yet. A pick that needs an id starts as `""`. */
export function emptyStep(type: StepType, id: string): Step {
  switch (type) {
    case "wait":
      return { type, id, wait: { kind: "duration", amount: 1, unit: "days" } };
    case "send_email":
      return { type, id, subject: "", template_id: "", from_name: null };
    case "branch":
      return { type, id, condition: { kind: "has_tag", tag_id: "" }, yes: [], no: [] };
    case "add_tag":
    case "remove_tag":
      return { type, id, tag_id: "" };
    case "update_field":
      return { type, id, field_key: "", value: "" };
    case "exit":
      return { type, id };
  }
}

/** Every step in the tree, in reading order. */
export function allSteps(steps: Step[]): Step[] {
  return steps.flatMap((s) => (s.type === "branch" ? [s, ...allSteps(s.yes), ...allSteps(s.no)] : [s]));
}

/** `step-N` for the smallest N no step uses. Ids are the key a run holds, so one is never reused after publish. */
export function nextId(steps: Step[]): string {
  const used = new Set(allSteps(steps).map((s) => s.id));
  let n = used.size + 1;
  while (used.has(`step-${n}`)) n += 1;
  return `step-${n}`;
}

function inList(steps: Step[], list: ListPath, fn: (l: Step[]) => Step[]): Step[] {
  if (list.length === 0) return fn(steps);
  const [i, arm, ...rest] = list as [number, "yes" | "no", ...ListPath];
  return steps.map((s, k) => (k === i && s.type === "branch" ? { ...s, [arm]: inList(s[arm], rest, fn) } : s));
}

export const addStep = (steps: Step[], list: ListPath, step: Step): Step[] =>
  inList(steps, list, (l) => [...l, step]);

export const removeStep = (steps: Step[], list: ListPath, index: number): Step[] =>
  inList(steps, list, (l) => l.filter((_, k) => k !== index));

export const replaceStep = (steps: Step[], list: ListPath, index: number, step: Step): Step[] =>
  inList(steps, list, (l) => l.map((s, k) => (k === index ? step : s)));

export function moveStep(steps: Step[], list: ListPath, index: number, by: -1 | 1): Step[] {
  return inList(steps, list, (l) => {
    const to = index + by;
    if (to < 0 || to >= l.length) return l;
    const out = [...l];
    const [moved] = out.splice(index, 1);
    out.splice(to, 0, moved as Step);
    return out;
  });
}

/** `steps[step-3]` errors by step id; whatever else the server said stays in `general`. */
export function splitErrors(errors: { field: string; message: string }[]): {
  byStep: Record<string, string>;
  general: { field: string; message: string }[];
} {
  const byStep: Record<string, string> = {};
  const general: { field: string; message: string }[] = [];
  for (const e of errors) {
    const m = /^steps\[(.+)\]$/.exec(e.field);
    if (m?.[1]) byStep[m[1]] = byStep[m[1]] ? `${byStep[m[1]]} ${e.message}` : e.message;
    else general.push(e);
  }
  return { byStep, general };
}
