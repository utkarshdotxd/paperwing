// SPDX-License-Identifier: AGPL-3.0-only

//! Automation flows (spec M4): a trigger lets a contact in, steps run one after another, the run
//! ends. A flow is a draft tree of steps; publishing freezes a version, and a run stays on the
//! version it started on. See `docs/ROADMAP.md` and the spec for what is and is not here.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::FieldError;

pub mod engine;
pub mod routes;
pub mod wait;

/// A draft may have a pick not made yet: the builder sends `""`, kept as the nil id so the draft
/// saves, and publishing refuses it with a message that says to choose one.
fn uuid_or_blank<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let s = String::deserialize(d)?;
    if s.is_empty() {
        Ok(Uuid::nil())
    } else {
        Uuid::parse_str(&s).map_err(D::Error::custom)
    }
}

/// The most steps a flow may have, branches included.
pub const MAX_STEPS: usize = 50;
/// The deepest a branch may nest in another.
pub const MAX_DEPTH: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Trigger {
    /// Subscribed to a list (after confirming, for a double opt-in list).
    ListJoined {
        #[serde(deserialize_with = "uuid_or_blank")]
        list_id: Uuid,
    },
    TagAdded {
        #[serde(deserialize_with = "uuid_or_blank")]
        tag_id: Uuid,
    },
    FormSubmitted {
        #[serde(deserialize_with = "uuid_or_blank")]
        form_id: Uuid,
    },
    /// Clicked a link in a campaign: any link, or the one at `link` (0-based).
    LinkClicked {
        #[serde(deserialize_with = "uuid_or_blank")]
        campaign_id: Uuid,
        link: Option<i32>,
    },
    /// `POST /flow-events` with this name.
    ApiEvent { name: String },
    /// A date field plus an offset in days (negative: before), at the start of that day in the
    /// contact's time zone, or the workspace's.
    Date { field_key: String, offset_days: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "policy", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reentry {
    /// A contact goes through the flow once, ever.
    Once,
    /// ...again only when the last run began more than `days` ago.
    AfterDays { days: u32 },
    /// ...every time the trigger fires, when no run of it is active.
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Minutes,
    Hours,
    Days,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Wait {
    Duration {
        amount: u32,
        unit: Unit,
    },
    /// The next `HH:MM`, on `weekday` (0 is Monday) when given, in the contact's time zone or the
    /// workspace's.
    UntilTime {
        time: String,
        weekday: Option<u8>,
    },
    /// The start of the day a date field names; at once if it has passed or the field is not a date.
    UntilDate {
        field_key: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    HasTag {
        #[serde(deserialize_with = "uuid_or_blank")]
        tag_id: Uuid,
    },
    FieldEquals {
        field_key: String,
        value: String,
    },
    /// Opened the email sent by the earlier step `step_id` in this run.
    OpenedEmail {
        step_id: String,
    },
    ClickedEmail {
        step_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Wait {
        id: String,
        wait: Wait,
    },
    SendEmail {
        id: String,
        subject: String,
        #[serde(deserialize_with = "uuid_or_blank")]
        template_id: Uuid,
        from_name: Option<String>,
    },
    Branch {
        id: String,
        condition: Condition,
        /// `no_recursion`: a branch holds steps, which hold branches.
        #[schema(no_recursion)]
        yes: Vec<Step>,
        #[schema(no_recursion)]
        no: Vec<Step>,
    },
    AddTag {
        id: String,
        #[serde(deserialize_with = "uuid_or_blank")]
        tag_id: Uuid,
    },
    RemoveTag {
        id: String,
        #[serde(deserialize_with = "uuid_or_blank")]
        tag_id: Uuid,
    },
    UpdateField {
        id: String,
        field_key: String,
        value: String,
    },
    Exit {
        id: String,
    },
}

impl Step {
    pub fn id(&self) -> &str {
        match self {
            Step::Wait { id, .. }
            | Step::SendEmail { id, .. }
            | Step::Branch { id, .. }
            | Step::AddTag { id, .. }
            | Step::RemoveTag { id, .. }
            | Step::UpdateField { id, .. }
            | Step::Exit { id } => id,
        }
    }
}

/// What a version holds, as published.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub list_id: Uuid,
    pub sending_domain_id: Uuid,
    pub from_local_part: String,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub trigger: Trigger,
    pub reentry: Reentry,
    pub steps: Vec<Step>,
}

/// One step, linked to what follows it.
#[derive(Debug, Clone)]
pub struct Node {
    pub step: Step,
    pub next: Option<String>,
    pub yes: Option<String>,
    pub no: Option<String>,
}

/// The tree as a map of steps, for a run that holds only its current step's id.
#[derive(Debug, Clone, Default)]
pub struct Graph {
    pub start: Option<String>,
    pub nodes: HashMap<String, Node>,
}

/// Links `steps` so each knows its successor; an arm of a branch runs on into whatever follows the
/// branch.
pub fn compile(steps: &[Step]) -> Graph {
    fn link(
        steps: &[Step],
        after: Option<String>,
        nodes: &mut HashMap<String, Node>,
    ) -> Option<String> {
        let mut next = after;
        for s in steps.iter().rev() {
            let id = s.id().to_owned();
            let (yes, no) = match s {
                Step::Branch { yes, no, .. } => (
                    link(yes, next.clone(), nodes),
                    link(no, next.clone(), nodes),
                ),
                _ => (None, None),
            };
            nodes.insert(
                id.clone(),
                Node {
                    step: s.clone(),
                    next: next.clone(),
                    yes,
                    no,
                },
            );
            next = Some(id);
        }
        next
    }
    let mut nodes = HashMap::new();
    let start = link(steps, None, &mut nodes);
    Graph { start, nodes }
}

/// Every step, branches' arms included, in the order a person reads them.
pub fn walk(steps: &[Step]) -> Vec<(&Step, usize)> {
    fn go<'a>(steps: &'a [Step], depth: usize, out: &mut Vec<(&'a Step, usize)>) {
        for s in steps {
            out.push((s, depth));
            if let Step::Branch { yes, no, .. } = s {
                go(yes, depth + 1, out);
                go(no, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    go(steps, 0, &mut out);
    out
}

/// What a draft must satisfy to be saved at all: few enough steps, nested no deeper than allowed,
/// ids that are unique. The rest waits for publishing, so a half-built flow can be kept.
pub fn check_limits(steps: &[Step]) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let all = walk(steps);
    if all.len() > MAX_STEPS {
        errors.push(FieldError::new(
            "steps",
            format!("a flow may have at most {MAX_STEPS} steps"),
        ));
    }
    let mut seen: Vec<&str> = Vec::new();
    for (s, depth) in &all {
        let at = format!("steps[{}]", s.id());
        if s.id().is_empty() || s.id().len() > 64 {
            errors.push(FieldError::new(&at, "needs an id of 1 to 64 characters"));
        }
        if seen.contains(&s.id()) {
            errors.push(FieldError::new(&at, "its id is used by another step"));
        }
        seen.push(s.id());
        if *depth >= MAX_DEPTH && matches!(s, Step::Branch { .. }) {
            errors.push(FieldError::new(
                &at,
                format!("branches nest at most {MAX_DEPTH} deep"),
            ));
        }
    }
    errors
}

/// What can be refused without reading the database, for publishing. Each error names its step:
/// `steps[id]`.
pub fn check_shape(steps: &[Step]) -> Vec<FieldError> {
    let mut errors = check_limits(steps);
    if steps.is_empty() {
        errors.push(FieldError::new("steps", "a flow needs at least one step"));
    }
    for (s, _) in walk(steps) {
        let at = format!("steps[{}]", s.id());
        match s {
            Step::Wait { wait, .. } => {
                if let Err(m) = wait::check(wait) {
                    errors.push(FieldError::new(&at, m));
                }
            }
            Step::SendEmail { subject, .. } if subject.trim().is_empty() => {
                errors.push(FieldError::new(&at, "an email needs a subject"));
            }
            Step::UpdateField { field_key, .. } if field_key.trim().is_empty() => {
                errors.push(FieldError::new(&at, "name the field to set"));
            }
            _ => {}
        }
    }
    // An opened/clicked condition names an email step on the way to it: earlier in its own list or
    // in a list around it. An email inside another arm may never have been sent.
    fn refs(steps: &[Step], mut emails: Vec<String>, errors: &mut Vec<FieldError>) {
        for s in steps {
            match s {
                Step::SendEmail { id, .. } => emails.push(id.clone()),
                Step::Branch {
                    id,
                    condition:
                        Condition::OpenedEmail { step_id } | Condition::ClickedEmail { step_id },
                    yes,
                    no,
                } => {
                    if !emails.contains(step_id) {
                        errors.push(FieldError::new(
                            format!("steps[{id}]"),
                            "must name an email step that comes before it",
                        ));
                    }
                    refs(yes, emails.clone(), errors);
                    refs(no, emails.clone(), errors);
                }
                Step::Branch { yes, no, .. } => {
                    refs(yes, emails.clone(), errors);
                    refs(no, emails.clone(), errors);
                }
                _ => {}
            }
        }
    }
    refs(steps, Vec::new(), &mut errors);
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(id: &str) -> Step {
        Step::Exit { id: id.into() }
    }
    fn tag(id: &str) -> Step {
        Step::AddTag {
            id: id.into(),
            tag_id: Uuid::nil(),
        }
    }

    #[test]
    fn a_branchs_arms_run_on_into_what_follows_it() {
        let steps = vec![
            tag("a"),
            Step::Branch {
                id: "b".into(),
                condition: Condition::HasTag {
                    tag_id: Uuid::nil(),
                },
                yes: vec![tag("y1"), tag("y2")],
                no: vec![],
            },
            tag("z"),
        ];
        let g = compile(&steps);
        assert_eq!(g.start.as_deref(), Some("a"));
        assert_eq!(g.nodes["a"].next.as_deref(), Some("b"));
        let b = &g.nodes["b"];
        assert_eq!(
            (b.yes.as_deref(), b.no.as_deref(), b.next.as_deref()),
            (Some("y1"), Some("z"), Some("z"))
        );
        assert_eq!(g.nodes["y2"].next.as_deref(), Some("z"));
        assert_eq!(g.nodes["z"].next, None);
    }

    #[test]
    fn shape_refuses_empty_duplicate_deep_and_backward_references() {
        assert!(!check_shape(&[]).is_empty());
        assert!(
            check_shape(&[tag("a"), tag("a")])
                .iter()
                .any(|e| e.message.contains("another step"))
        );
        let looks_back = vec![
            Step::Branch {
                id: "b".into(),
                condition: Condition::OpenedEmail {
                    step_id: "mail".into(),
                },
                yes: vec![],
                no: vec![],
            },
            Step::SendEmail {
                id: "mail".into(),
                subject: "Hi".into(),
                template_id: Uuid::nil(),
                from_name: None,
            },
        ];
        assert!(
            check_shape(&looks_back)
                .iter()
                .any(|e| e.message.contains("comes before"))
        );
        let mut deep = vec![exit("x")];
        for i in 0..MAX_DEPTH + 1 {
            deep = vec![Step::Branch {
                id: format!("b{i}"),
                condition: Condition::HasTag {
                    tag_id: Uuid::nil(),
                },
                yes: deep,
                no: vec![],
            }];
        }
        assert!(
            check_shape(&deep)
                .iter()
                .any(|e| e.message.contains("nest"))
        );
        assert!(check_shape(&[tag("a")]).is_empty());
    }
}
