// SPDX-License-Identifier: AGPL-3.0-only

import { useId, useState, type ReactNode } from "react";

import { Button } from "../components/button";
import { Alert, Field } from "../components/field";
import { Select } from "../components/select";
import {
  type Condition,
  type ListPath,
  type Step,
  type Wait,
  STEP_LABEL,
  STEP_TYPES,
  WEEKDAYS,
  addStep,
  emptyStep,
  moveStep,
  nextId,
  removeStep,
  replaceStep,
} from "./flow-model";

export type Pickable = { id: string; name: string };
export type FieldOption = { key: string; label: string; kind: string };

/** What a step may name: the workspace's tags, templates and custom fields. */
export type StepOptions = { tags: Pickable[]; templates: Pickable[]; fields: FieldOption[] };

export type Edit = (change: (root: Step[]) => Step[]) => void;

const DATE_KINDS = new Set(["date", "datetime"]);

/** A labelled native select with an empty first choice, for a value that must be picked. */
function Pick({
  id,
  label,
  value,
  onChange,
  disabled,
  children,
  none = "Choose…",
}: {
  id: string;
  label: string;
  value: string;
  onChange: (v: string) => void;
  disabled: boolean;
  children: ReactNode;
  none?: string | null;
}) {
  return (
    <div className="mt-4">
      <label className="block font-medium" htmlFor={id}>
        {label}
      </label>
      <Select id={id} className="mt-1" value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
        {none === null ? null : <option value="">{none}</option>}
        {children}
      </Select>
    </div>
  );
}

const named = (xs: Pickable[]) =>
  xs.map((x) => (
    <option key={x.id} value={x.id}>
      {x.name}
    </option>
  ));

/**
 * One list of steps and the control that adds to it. A branch renders its two arms with the same
 * component, so the tree is as deep as the person builds it.
 */
export function StepList({
  steps,
  list,
  prefix,
  edit,
  opts,
  errors,
  disabled,
  emails,
}: {
  steps: Step[];
  list: ListPath;
  /** The number of the branch arm this list is, as shown ("3.yes."), or "" for the flow's own. */
  prefix: string;
  edit: Edit;
  opts: StepOptions;
  errors: Record<string, string>;
  disabled: boolean;
  /** The email steps a condition here may ask about: earlier in this list or in a list around it. */
  emails: Pickable[];
}) {
  const [kind, setKind] = useState<string>("");
  const addId = useId();
  const before = [...emails];
  return (
    <div>
      {steps.length === 0 ? <p className="mt-3 text-fg-muted">No steps here yet.</p> : null}
      <ol className="list-none p-0">
        {steps.map((s, i) => {
          const number = `${prefix}${i + 1}`;
          const here = [...before];
          if (s.type === "send_email") before.push({ id: s.id, name: `${number}. ${s.subject || "(no subject)"}` });
          return (
            <StepCard
              key={s.id}
              step={s}
              number={number}
              first={i === 0}
              last={i === steps.length - 1}
              emails={here}
              onChange={(next) => edit((r) => replaceStep(r, list, i, next))}
              onMove={(by) => edit((r) => moveStep(r, list, i, by))}
              onRemove={() => edit((r) => removeStep(r, list, i))}
              opts={opts}
              error={errors[s.id]}
              disabled={disabled}
            >
              {s.type === "branch" ? (
                <div className="mt-4 grid gap-4 md:grid-cols-2">
                  {(["yes", "no"] as const).map((arm) => (
                    <section key={arm} aria-label={`Step ${number}, ${arm === "yes" ? "if yes" : "if no"}`}>
                      <h5 className="font-medium">{arm === "yes" ? "If yes" : "If no"}</h5>
                      <StepList
                        steps={s[arm]}
                        list={[...list, i, arm]}
                        prefix={`${number}.${arm}.`}
                        edit={edit}
                        opts={opts}
                        errors={errors}
                        disabled={disabled}
                        emails={here}
                      />
                    </section>
                  ))}
                </div>
              ) : null}
            </StepCard>
          );
        })}
      </ol>
      {disabled ? null : (
        <div className="mt-3 flex flex-wrap items-end gap-3">
          <div>
            <label className="block font-medium" htmlFor={addId}>
              {prefix ? `Add a step to ${prefix.slice(0, -1).replace(".", " ")}` : "Add a step"}
            </label>
            <Select id={addId} className="mt-1" value={kind} onChange={(e) => setKind(e.target.value)}>
              <option value="">Choose a step…</option>
              {STEP_TYPES.map((t) => (
                <option key={t} value={t}>
                  {STEP_LABEL[t]}
                </option>
              ))}
            </Select>
          </div>
          <Button
            disabled={kind === ""}
            onClick={() => {
              const type = STEP_TYPES.find((t) => t === kind);
              if (!type) return;
              edit((r) => addStep(r, list, emptyStep(type, nextId(r))));
              setKind("");
            }}
          >
            Add step
          </Button>
        </div>
      )}
    </div>
  );
}

function StepCard({
  step,
  number,
  first,
  last,
  emails,
  onChange,
  onMove,
  onRemove,
  opts,
  error,
  disabled,
  children,
}: {
  step: Step;
  number: string;
  first: boolean;
  last: boolean;
  emails: Pickable[];
  onChange: (s: Step) => void;
  onMove: (by: -1 | 1) => void;
  onRemove: () => void;
  opts: StepOptions;
  error: string | undefined;
  disabled: boolean;
  children?: ReactNode;
}) {
  const name = `${STEP_LABEL[step.type]} (step ${number})`;
  const id = `${step.id}`;
  return (
    <li className="mt-3 rounded-lg border border-border bg-canvas p-4" aria-label={name}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h4 className="font-medium">
          {number}. {STEP_LABEL[step.type]}
        </h4>
        {disabled ? null : (
          <div className="flex flex-wrap gap-2">
            <Button disabled={first} onClick={() => onMove(-1)} aria-label={`Move up: ${name}`}>
              Move up
            </Button>
            <Button disabled={last} onClick={() => onMove(1)} aria-label={`Move down: ${name}`}>
              Move down
            </Button>
            <Button onClick={onRemove} aria-label={`Remove: ${name}`}>
              Remove
            </Button>
          </div>
        )}
      </div>
      <Fields step={step} id={id} emails={emails} onChange={onChange} opts={opts} disabled={disabled} />
      {error ? <Alert>{error}</Alert> : null}
      {children}
    </li>
  );
}

function Fields({
  step,
  id,
  emails,
  onChange,
  opts,
  disabled,
}: {
  step: Step;
  id: string;
  emails: Pickable[];
  onChange: (s: Step) => void;
  opts: StepOptions;
  disabled: boolean;
}) {
  const dates = opts.fields.filter((f) => DATE_KINDS.has(f.kind));
  const fieldOptions = (fs: FieldOption[]) =>
    fs.map((f) => (
      <option key={f.key} value={f.key}>
        {f.label}
      </option>
    ));
  switch (step.type) {
    case "wait":
      return (
        <WaitFields
          id={id}
          wait={step.wait}
          dates={dates}
          disabled={disabled}
          onChange={(wait) => onChange({ ...step, wait })}
          fieldOptions={fieldOptions}
        />
      );
    case "send_email":
      return (
        <>
          <Field
            id={`${id}-subject`}
            label="Subject"
            value={step.subject}
            disabled={disabled}
            onChange={(e) => onChange({ ...step, subject: e.target.value })}
            hint="Merge tags such as {{ first_name }} work here."
          />
          <Pick
            id={`${id}-template`}
            label="Template"
            value={step.template_id}
            disabled={disabled}
            onChange={(template_id) => onChange({ ...step, template_id })}
          >
            {named(opts.templates)}
          </Pick>
          <Field
            id={`${id}-from`}
            label="From name for this email (optional)"
            value={step.from_name ?? ""}
            disabled={disabled}
            onChange={(e) => onChange({ ...step, from_name: e.target.value === "" ? null : e.target.value })}
          />
        </>
      );
    case "branch":
      return (
        <ConditionFields
          id={id}
          condition={step.condition}
          emails={emails}
          opts={opts}
          disabled={disabled}
          onChange={(condition) => onChange({ ...step, condition })}
          fieldOptions={fieldOptions}
        />
      );
    case "add_tag":
    case "remove_tag":
      return (
        <Pick
          id={`${id}-tag`}
          label="Tag"
          value={step.tag_id}
          disabled={disabled}
          onChange={(tag_id) => onChange({ ...step, tag_id })}
        >
          {named(opts.tags)}
        </Pick>
      );
    case "update_field":
      return (
        <>
          <Pick
            id={`${id}-field`}
            label="Custom field"
            value={step.field_key}
            disabled={disabled}
            onChange={(field_key) => onChange({ ...step, field_key })}
          >
            {fieldOptions(opts.fields)}
          </Pick>
          <Field
            id={`${id}-value`}
            label="Set it to"
            value={step.value}
            disabled={disabled}
            onChange={(e) => onChange({ ...step, value: e.target.value })}
            hint="A number, true or false, a date as YYYY-MM-DD, or text, as the field takes."
          />
        </>
      );
    case "exit":
      return <p className="mt-2 text-fg-muted">The contact leaves the flow here.</p>;
  }
}

function WaitFields({
  id,
  wait,
  dates,
  disabled,
  onChange,
  fieldOptions,
}: {
  id: string;
  wait: Wait;
  dates: FieldOption[];
  disabled: boolean;
  onChange: (w: Wait) => void;
  fieldOptions: (fs: FieldOption[]) => ReactNode;
}) {
  return (
    <>
      <Pick
        id={`${id}-wait`}
        label="Wait"
        none={null}
        value={wait.kind}
        disabled={disabled}
        onChange={(kind) =>
          onChange(
            kind === "until_time"
              ? { kind: "until_time", time: "09:00", weekday: null }
              : kind === "until_date"
                ? { kind: "until_date", field_key: "" }
                : { kind: "duration", amount: 1, unit: "days" },
          )
        }
      >
        <option value="duration">For a length of time</option>
        <option value="until_time">Until a time of day</option>
        <option value="until_date">Until the day in a date field</option>
      </Pick>
      {wait.kind === "duration" ? (
        <div className="flex flex-wrap items-end gap-3">
          <Field
            id={`${id}-amount`}
            label="For"
            type="number"
            min={1}
            step={1}
            value={String(wait.amount)}
            disabled={disabled}
            onChange={(e) => onChange({ ...wait, amount: Number(e.target.value) })}
          />
          <Pick
            id={`${id}-unit`}
            label="Unit"
            none={null}
            value={wait.unit}
            disabled={disabled}
            onChange={(unit) => onChange({ ...wait, unit: unit as "minutes" | "hours" | "days" })}
          >
            <option value="minutes">minutes</option>
            <option value="hours">hours</option>
            <option value="days">days</option>
          </Pick>
        </div>
      ) : null}
      {wait.kind === "until_time" ? (
        <div className="flex flex-wrap items-end gap-3">
          <Field
            id={`${id}-time`}
            label="Time of day, in the contact's time zone"
            type="time"
            value={wait.time}
            disabled={disabled}
            onChange={(e) => onChange({ ...wait, time: e.target.value })}
          />
          <Pick
            id={`${id}-weekday`}
            label="On"
            none="Any day"
            value={wait.weekday == null ? "" : String(wait.weekday)}
            disabled={disabled}
            onChange={(v) => onChange({ ...wait, weekday: v === "" ? null : Number(v) })}
          >
            {WEEKDAYS.map((d, i) => (
              <option key={d} value={i}>
                {d}
              </option>
            ))}
          </Pick>
        </div>
      ) : null}
      {wait.kind === "until_date" ? (
        <Pick
          id={`${id}-date`}
          label="Date field"
          value={wait.field_key}
          disabled={disabled}
          onChange={(field_key) => onChange({ ...wait, field_key })}
        >
          {fieldOptions(dates)}
        </Pick>
      ) : null}
    </>
  );
}

function ConditionFields({
  id,
  condition,
  emails,
  opts,
  disabled,
  onChange,
  fieldOptions,
}: {
  id: string;
  condition: Condition;
  emails: Pickable[];
  opts: StepOptions;
  disabled: boolean;
  onChange: (c: Condition) => void;
  fieldOptions: (fs: FieldOption[]) => ReactNode;
}) {
  return (
    <>
      <Pick
        id={`${id}-cond`}
        label="If the contact"
        none={null}
        value={condition.kind}
        disabled={disabled}
        onChange={(kind) =>
          onChange(
            kind === "field_equals"
              ? { kind, field_key: "", value: "" }
              : kind === "opened_email" || kind === "clicked_email"
                ? { kind, step_id: "" }
                : { kind: "has_tag", tag_id: "" },
          )
        }
      >
        <option value="has_tag">has a tag</option>
        <option value="field_equals">has a custom field set to a value</option>
        <option value="opened_email">opened an email sent earlier in this flow</option>
        <option value="clicked_email">clicked a link in an email sent earlier in this flow</option>
      </Pick>
      {condition.kind === "has_tag" ? (
        <Pick
          id={`${id}-tag`}
          label="Tag"
          value={condition.tag_id}
          disabled={disabled}
          onChange={(tag_id) => onChange({ ...condition, tag_id })}
        >
          {named(opts.tags)}
        </Pick>
      ) : null}
      {condition.kind === "field_equals" ? (
        <>
          <Pick
            id={`${id}-field`}
            label="Custom field"
            value={condition.field_key}
            disabled={disabled}
            onChange={(field_key) => onChange({ ...condition, field_key })}
          >
            {fieldOptions(opts.fields)}
          </Pick>
          <Field
            id={`${id}-value`}
            label="Equal to"
            value={condition.value}
            disabled={disabled}
            onChange={(e) => onChange({ ...condition, value: e.target.value })}
          />
        </>
      ) : null}
      {condition.kind === "opened_email" || condition.kind === "clicked_email" ? (
        <Pick
          id={`${id}-email`}
          label="Which email"
          value={condition.step_id}
          disabled={disabled}
          onChange={(step_id) => onChange({ ...condition, step_id })}
          none={emails.length === 0 ? "No email step comes before this one" : "Choose…"}
        >
          {named(emails)}
        </Pick>
      ) : null}
    </>
  );
}
