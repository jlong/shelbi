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
    let mut fields = Vec::new();
    if let Some(project) = conn.project_ref() {
        fields.push(FieldCondition::any_of(Field::Project, [Value::name(project)]));
    }
    if let Some(label) = conn.label_ref() {
        fields.push(FieldCondition::any_of(Field::Label, [Value::name(label)]));
    }
    if let Some(assignee) = conn.assignee_ref() {
        let value = if assignee.eq_ignore_ascii_case("me") { Value::Me } else { Value::name(assignee) };
        fields.push(FieldCondition::any_of(Field::Assignee, [value]));
    }
    (!fields.is_empty()).then(|| BoardRule::include(LEGACY_LINEAR_RULE_NAME, Condition::Fields(fields)))
}
