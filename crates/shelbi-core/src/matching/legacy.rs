//! Today's Linear filters as a rule (plan D10).

use super::{BoardRule, Condition, Field, FieldCondition, Value};
use crate::model::LinearConnection;

/// The name of the rule the legacy `linear.project` / `label` / `assignee`
/// filters become.
pub const LEGACY_LINEAR_RULE_NAME: &str = "Linear filters";

/// The legacy Linear filters as one include rule named
/// [`LEGACY_LINEAR_RULE_NAME`] whose `match` ANDs the set fields (project,
/// label, assignee, in that order). `None` when none is set (everything in
/// the team is on the board).
///
/// Evaluated against the same resolution, the rule matches exactly what
/// today's `matches_filters` does: project equal, label among the issue's
/// labels, assignee equal (`me`, case-insensitively, is the connected
/// account; an email or id is resolved like any user name).
pub fn legacy_linear_rule(conn: &LinearConnection) -> Option<BoardRule> {
    let fields = filter_fields(conn.project_ref(), conn.label_ref(), conn.assignee_ref());
    (!fields.is_empty()).then(|| BoardRule::include(LEGACY_LINEAR_RULE_NAME, Condition::Fields(fields)))
}

/// The rule a new connection starts with: `project`, `label` and `assignee`
/// (`me`, or a user) ANDed, named after what it holds ("Assigned to me",
/// "Labelled bug in Shelbi"). `None` when none is given (everything in scope
/// is on the board). Used by the connect flows' starter choice, `shelbi init
/// --linear-*` and `shelbi tracker linear connect`.
pub fn starter_rule(project: Option<&str>, label: Option<&str>, assignee: Option<&str>) -> Option<BoardRule> {
    let clean = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let (project, label, assignee) = (clean(project), clean(label), clean(assignee));
    let fields = filter_fields(project.as_deref(), label.as_deref(), assignee.as_deref());
    let who = assignee.map(|a| if a.eq_ignore_ascii_case("me") { "me".to_string() } else { a });
    let what = match (label, who) {
        (Some(label), Some(who)) => Some(format!("Labelled {label}, assigned to {who}")),
        (Some(label), None) => Some(format!("Labelled {label}")),
        (None, Some(who)) => Some(format!("Assigned to {who}")),
        (None, None) => None,
    };
    let name = match (what, project) {
        (Some(what), Some(project)) => format!("{what} in {project}"),
        (Some(what), None) => what,
        (None, Some(project)) => format!("Project {project}"),
        (None, None) => return None,
    };
    Some(BoardRule::include(name, Condition::Fields(fields)))
}

fn filter_fields(project: Option<&str>, label: Option<&str>, assignee: Option<&str>) -> Vec<FieldCondition> {
    let mut fields = Vec::new();
    if let Some(project) = project {
        fields.push(FieldCondition::any_of(Field::Project, [Value::name(project)]));
    }
    if let Some(label) = label {
        fields.push(FieldCondition::any_of(Field::Label, [Value::name(label)]));
    }
    if let Some(assignee) = assignee {
        let value = if assignee.eq_ignore_ascii_case("me") { Value::Me } else { Value::name(assignee) };
        fields.push(FieldCondition::any_of(Field::Assignee, [value]));
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_starter_rule_is_named_after_what_it_holds() {
        let name = |p, l, a| starter_rule(p, l, a).map(|r| r.name);
        assert_eq!(name(None, None, None), None);
        assert_eq!(name(Some(" "), Some(""), None), None, "blanks are unset");
        assert_eq!(name(None, None, Some("Me")).as_deref(), Some("Assigned to me"));
        assert_eq!(name(None, Some("bug"), None).as_deref(), Some("Labelled bug"));
        assert_eq!(name(Some("Shelbi"), None, None).as_deref(), Some("Project Shelbi"));
        assert_eq!(
            name(Some("Shelbi"), Some("bug"), Some("ada@example.com")).as_deref(),
            Some("Labelled bug, assigned to ada@example.com in Shelbi")
        );
    }

    #[test]
    fn new_filters_become_one_named_rule_that_means_the_same() {
        let conn = LinearConnection {
            project: Some("Shelbi".into()),
            label: Some("bug".into()),
            assignee: Some("me".into()),
            ..LinearConnection::for_team("ENG")
        };
        let ruled = conn.with_filters_as_rules();
        assert!(!ruled.has_legacy_filters());
        assert_eq!(ruled.team, "ENG");
        assert_eq!(ruled.rules.len(), 1);
        assert_eq!(ruled.rules[0].name, "Labelled bug, assigned to me in Shelbi");
        assert_eq!(ruled.rules[0].matcher, conn.effective_rules()[0].matcher);
        // A team alone, or a connection already on rules, is unchanged.
        let plain = LinearConnection::for_team("ENG");
        assert_eq!(plain.with_filters_as_rules(), plain);
        assert_eq!(ruled.with_filters_as_rules(), ruled);
        // Filters on top of rules keep narrowing every one, as a migration does.
        let both = LinearConnection { label: Some("x".into()), ..ruled };
        assert_eq!(Some(both.with_filters_as_rules()), both.with_legacy_as_rules());
    }
}
