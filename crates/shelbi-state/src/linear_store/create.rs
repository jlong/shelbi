//! New Linear issues under the board rules (`docs:Plans/tracker-matching-rules.md`
//! §3.2, U7): the shared planner ([`shelbi_core::matching::plan_new_issue`])
//! picks the rule and the values; this turns them into `issueCreate` fields,
//! and checks the created issue against the rules.
//!
//! For a legacy configuration (`linear.project` / `label` / `assignee`, the
//! rule `Linear filters`) the fields are exactly the ones those filters set
//! before rules: the project, the label, and the assignee, else the API
//! key's owner.

use serde_json::{json, Value};
use shelbi_core::matching::{evaluate, plan_new_issue, CycleRef, Field, NewIssueAsk, NewIssuePlan, Resolution, Value as RuleValue};
use shelbi_core::{Column, Error, IssueTrackerBackend, Result};

use super::compile::linear_facts;
use super::{Ctx, LinearStore};
use crate::linear_client::LinearIssue;

/// The `issueCreate` fields a plan sets (beside the team, title, state and
/// order every create sends).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CreateFields {
    pub project: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub milestone: Option<String>,
    pub cycle: Option<String>,
    pub priority: Option<u8>,
}

impl CreateFields {
    /// Set these on an `issueCreate` input.
    pub(crate) fn apply(&self, input: &mut Value) {
        if let Some(p) = &self.project {
            input["projectId"] = json!(p);
        }
        if !self.labels.is_empty() {
            input["labelIds"] = json!(self.labels);
        }
        if let Some(a) = &self.assignee {
            input["assigneeId"] = json!(a);
        }
        if let Some(m) = &self.milestone {
            input["projectMilestoneId"] = json!(m);
        }
        if let Some(c) = &self.cycle {
            input["cycleId"] = json!(c);
        }
        if let Some(p) = self.priority {
            input["priority"] = json!(p);
        }
    }
}

/// The one id `name` resolved to for `field`, or why it can't be set.
fn one_id(res: &Resolution, field: Field, name: &str) -> Result<String> {
    match res.ids(field, name) {
        Some([id]) => Ok(id.clone()),
        Some(ids) if field == Field::Label && ids.len() > 1 => Err(Error::Other(format!(
            "label `{name}` is a group in Linear, and a group can't be put on an issue; pick one of its labels"
        ))),
        Some(ids) if !ids.is_empty() => Ok(ids[0].clone()),
        _ => Err(Error::Other(format!("no Linear {field} `{name}` to set on the new issue"))),
    }
}

/// The create fields for `plan`: every value it sets, as Linear ids. Linear
/// issues have one assignee, one project, one milestone and one cycle, so the
/// first of each is kept; the team is the board's and the status the column.
/// With no assignee in the plan, the issue is the API key's owner's.
pub(crate) fn creation_fields(plan: &NewIssuePlan, res: &Resolution) -> Result<CreateFields> {
    let mut out = CreateFields::default();
    for need in &plan.set {
        match (need.field, &need.value) {
            (Field::Label, RuleValue::Name(n)) => {
                let id = one_id(res, Field::Label, n)?;
                if !out.labels.contains(&id) {
                    out.labels.push(id);
                }
            }
            (Field::Assignee, RuleValue::Me) => {
                out.assignee = out.assignee.take().or_else(|| res.me.clone());
            }
            (Field::Assignee, RuleValue::Name(n)) if out.assignee.is_none() => {
                out.assignee = Some(one_id(res, Field::Assignee, n)?);
            }
            (Field::Project, RuleValue::Name(n)) if out.project.is_none() => {
                out.project = Some(one_id(res, Field::Project, n)?);
            }
            (Field::Milestone, RuleValue::Name(n)) if out.milestone.is_none() => {
                out.milestone = Some(one_id(res, Field::Milestone, n)?);
            }
            (Field::Cycle, RuleValue::Cycle(c)) if out.cycle.is_none() => {
                out.cycle = match c {
                    CycleRef::Current => res.current_cycle.clone(),
                    CycleRef::Next => res.next_cycle.clone(),
                    CycleRef::Previous => res.previous_cycle.clone(),
                    // A cycle by number isn't resolved to an id; Linear keeps
                    // the issue out of a cycle, and the post-create check says
                    // so.
                    CycleRef::Number(_) => None,
                };
            }
            (Field::Priority, RuleValue::Priority(p)) => out.priority = Some(p.linear_number()),
            _ => {}
        }
    }
    // A plan that leaves the assignee alone gets the API key's owner, as
    // creates always have: the issue is the user's, so Zen can start it.
    if !plan.set.iter().any(|n| n.field == Field::Assignee) {
        out.assignee = res.me.clone();
    }
    Ok(out)
}

impl LinearStore {
    /// Plan a new issue in `column` under the rules, or refuse it with what
    /// is missing and how to fix it.
    pub(super) fn plan_create(&self, ctx: &Ctx, ask: &crate::RuleAsk, column: &Column) -> Result<NewIssuePlan> {
        let ask_ = NewIssueAsk { rule: ask.rule.as_deref(), picks: &ask.picks, status: column.as_str() };
        plan_new_issue(&ctx.board.rules, &ctx.board.resolution, IssueTrackerBackend::Linear, ask_)
            .map_err(|refusal| Error::Other(refusal.message(ask.style)))
    }

    /// After a create under a rule: evaluate the issue Linear answered. On
    /// the board, say which rule holds it; not (Linear dropped a value the
    /// key may not set), the create stands and a warning says so.
    pub(super) fn check_created(
        &self,
        ctx: &Ctx,
        plan: &NewIssuePlan,
        created: &LinearIssue,
        notes: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) {
        let facts = linear_facts(created);
        if evaluate(&ctx.board.rules, &facts, &ctx.board.resolution).on_board {
            notes.extend(plan.note());
            return;
        }
        let rule = plan
            .rule
            .as_deref()
            .map(|r| format!("board rule \u{201c}{r}\u{201d}"))
            .unwrap_or_else(|| "the board rules".into());
        warnings.push(format!(
            "{} was created, but it doesn't match {rule}, so it won't show on the board. Check its \
             fields in Linear ({}).",
            created.identifier, created.url
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::matching::Need;

    fn res() -> Resolution {
        let mut r = Resolution { me: Some("u-me".into()), current_cycle: Some("c-8".into()), ..Resolution::default() };
        r.insert(Field::Label, "bug", ["l-bug"]);
        r.insert(Field::Label, "feature", ["l-a", "l-b"]);
        r.insert(Field::Project, "shelbi", ["p-1"]);
        r.insert(Field::Assignee, "grace", ["u-grace"]);
        r
    }

    fn plan(set: Vec<Need>) -> NewIssuePlan {
        NewIssuePlan { rule: Some("R".into()), set, added: Vec::new() }
    }

    #[test]
    fn a_plan_becomes_linear_ids() {
        let p = plan(vec![
            Need { field: Field::Project, value: RuleValue::name("Shelbi") },
            Need { field: Field::Label, value: RuleValue::name("bug") },
            Need { field: Field::Assignee, value: RuleValue::name("grace") },
            Need { field: Field::Cycle, value: RuleValue::Cycle(CycleRef::Current) },
            Need { field: Field::Priority, value: RuleValue::Priority(shelbi_core::matching::Priority::High) },
            Need { field: Field::Status, value: RuleValue::name("todo") },
        ]);
        let f = creation_fields(&p, &res()).unwrap();
        assert_eq!(
            f,
            CreateFields {
                project: Some("p-1".into()),
                labels: vec!["l-bug".into()],
                assignee: Some("u-grace".into()),
                milestone: None,
                cycle: Some("c-8".into()),
                priority: Some(2),
            }
        );
        let mut input = json!({});
        f.apply(&mut input);
        assert_eq!(input["labelIds"], json!(["l-bug"]));
        assert_eq!(input["priority"], 2);
    }

    #[test]
    fn with_no_assignee_in_the_plan_the_issue_is_the_viewers() {
        let p = plan(vec![Need { field: Field::Label, value: RuleValue::name("bug") }]);
        assert_eq!(creation_fields(&p, &res()).unwrap().assignee.as_deref(), Some("u-me"));
        let none = plan(vec![Need { field: Field::Assignee, value: RuleValue::Unassigned }]);
        assert_eq!(creation_fields(&none, &res()).unwrap().assignee, None);
    }

    #[test]
    fn a_group_label_or_an_unknown_name_cant_be_set() {
        let group = plan(vec![Need { field: Field::Label, value: RuleValue::name("feature") }]);
        assert!(creation_fields(&group, &res()).unwrap_err().to_string().contains("is a group"));
        let unknown = plan(vec![Need { field: Field::Project, value: RuleValue::name("nope") }]);
        assert!(creation_fields(&unknown, &res()).unwrap_err().to_string().contains("no Linear project `nope`"));
    }
}
