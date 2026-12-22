//! Board rules as one Linear `IssueFilter` (`docs:Plans/tracker-matching-rules.md`
//! D13), and a Linear issue's facts for the evaluator. No I/O.
//!
//! The filter is the team scope ANDed with the rules: any enabled include
//! rule (an `or`), and the negation of each enabled exclude rule (De Morgan,
//! down to field negations). An exclude rule with a broken reference is left
//! out, as the evaluator ignores it (U10); a name that didn't resolve makes
//! its positive test match nothing. Everything compares ids from the
//! [`Resolution`], so the server's answer is exactly what
//! [`shelbi_core::matching::evaluate`] says of each issue's [`IssueFacts`]
//! ([`linear_facts`]); the tests hold the two to that.
//!
//! Linear's nullable relations (assignee, creator, project, milestone) pass
//! `neq` / `nin` when unset (confirmed live, plan §7), which is what "is not"
//! means to the evaluator too. Cycle negations spell the unset case out.

use serde_json::{json, Map, Value as Json};
use shelbi_core::matching::{
    broken_references, BoardRule, Condition, CycleFact, CycleRef, FactRef, Field, FieldCondition,
    IssueFacts, Priority, Resolution, Value,
};

use crate::linear_client::LinearIssue;

/// A filter expression on its way to JSON, kept simple as it is built:
/// constants fold away, so a rule list that can't match anything is
/// [`Expr::False`] rather than a query.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    True,
    False,
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Leaf(Json),
}

impl Expr {
    pub(crate) fn and(items: impl IntoIterator<Item = Expr>) -> Expr {
        let mut out = Vec::new();
        for item in items {
            match item {
                Expr::True => {}
                Expr::False => return Expr::False,
                Expr::And(inner) => out.extend(inner),
                other => out.push(other),
            }
        }
        match out.len() {
            0 => Expr::True,
            1 => out.pop().unwrap_or(Expr::True),
            _ => Expr::And(out),
        }
    }

    pub(crate) fn or(items: impl IntoIterator<Item = Expr>) -> Expr {
        let mut out = Vec::new();
        for item in items {
            match item {
                Expr::False => {}
                Expr::True => return Expr::True,
                Expr::Or(inner) => out.extend(inner),
                other => out.push(other),
            }
        }
        match out.len() {
            0 => Expr::False,
            1 => out.pop().unwrap_or(Expr::False),
            _ => Expr::Or(out),
        }
    }

    fn leaf(v: Json) -> Expr {
        Expr::Leaf(v)
    }

    /// The expression as an `IssueFilter` object; `None` for a constant
    /// (true has no keys to add; false is handled by the caller).
    fn json(&self) -> Option<Json> {
        match self {
            Expr::True | Expr::False => None,
            Expr::Leaf(v) => Some(v.clone()),
            Expr::And(items) => Some(json!({ "and": items.iter().filter_map(Expr::json).collect::<Vec<_>>() })),
            Expr::Or(items) => Some(json!({ "or": items.iter().filter_map(Expr::json).collect::<Vec<_>>() })),
        }
    }
}

/// The rules as one expression (plan D2): any enabled include rule (every
/// issue when there is none) and no enabled exclude rule. A broken exclude
/// rule is skipped, as the evaluator skips it.
pub(crate) fn rules_expr(rules: &[BoardRule], res: &Resolution) -> Expr {
    let includes: Vec<&BoardRule> = rules.iter().filter(|r| r.is_active_include()).collect();
    let include = if includes.is_empty() {
        Expr::True
    } else {
        Expr::or(includes.iter().map(|r| condition(&r.matcher, res, true)))
    };
    let excludes = rules
        .iter()
        .filter(|r| r.is_active_exclude() && broken_references(r, res).is_empty())
        .map(|r| condition(&r.matcher, res, false));
    Expr::and(std::iter::once(include).chain(excludes))
}

/// `number in [..]`: issues by their team-scoped number.
pub(crate) fn numbers_expr(numbers: &[i64]) -> Expr {
    if numbers.is_empty() {
        Expr::False
    } else {
        Expr::leaf(json!({ "number": { "in": numbers } }))
    }
}

/// The team scope with `expr`: the filter a read sends. `None` when `expr`
/// matches nothing (skip the read).
pub(crate) fn scope_filter(team_id: &str, expr: &Expr) -> Option<Map<String, Json>> {
    let mut m = Map::new();
    m.insert("team".into(), json!({ "id": { "eq": team_id } }));
    match expr {
        Expr::False => return None,
        Expr::True => {}
        Expr::And(items) => {
            m.insert("and".into(), Json::Array(items.iter().filter_map(Expr::json).collect()));
        }
        other => {
            m.insert("and".into(), Json::Array(other.json().into_iter().collect()));
        }
    }
    Some(m)
}

/// A condition tree, or its negation when `positive` is false (De Morgan).
fn condition(c: &Condition, res: &Resolution, positive: bool) -> Expr {
    let parts = |items: &[Condition]| items.iter().map(|i| condition(i, res, positive)).collect::<Vec<_>>();
    match (c, positive) {
        (Condition::All(items), true) | (Condition::Any(items), false) => Expr::and(parts(items)),
        (Condition::Any(items), true) | (Condition::All(items), false) => Expr::or(parts(items)),
        (Condition::Fields(fields), true) => Expr::and(fields.iter().map(|f| field(f, res, true))),
        (Condition::Fields(fields), false) => Expr::or(fields.iter().map(|f| field(f, res, false))),
    }
}

/// One field condition (its keys ANDed), or its negation.
fn field(fc: &FieldCondition, res: &Resolution, positive: bool) -> Expr {
    let holds = |v: &Value, yes: bool| holds(fc.field, v, res, yes);
    let mut checks: Vec<Expr> = Vec::new();
    if let Some(vs) = &fc.any {
        checks.push(if positive {
            Expr::or(vs.iter().map(|v| holds(v, true)))
        } else {
            Expr::and(vs.iter().map(|v| holds(v, false)))
        });
    }
    if let Some(vs) = &fc.all {
        checks.push(if positive {
            Expr::and(vs.iter().map(|v| holds(v, true)))
        } else {
            Expr::or(vs.iter().map(|v| holds(v, false)))
        });
    }
    if let Some(vs) = &fc.none {
        checks.push(if positive {
            Expr::and(vs.iter().map(|v| holds(v, false)))
        } else {
            Expr::or(vs.iter().map(|v| holds(v, true)))
        });
    }
    let priority = fc.field == Field::Priority;
    if let Some(p) = fc.at_least {
        let n = p.linear_number();
        checks.push(match (priority, positive) {
            (false, yes) => constant(!yes),
            (true, true) => Expr::leaf(json!({ "priority": { "gte": 1, "lte": n } })),
            (true, false) => Expr::or([
                Expr::leaf(json!({ "priority": { "eq": 0 } })),
                Expr::leaf(json!({ "priority": { "gt": n } })),
            ]),
        });
    }
    if let Some(p) = fc.at_most {
        let n = p.linear_number();
        checks.push(match (priority, positive) {
            (false, yes) => constant(!yes),
            (true, true) => Expr::leaf(json!({ "priority": { "gte": n } })),
            (true, false) => Expr::leaf(json!({ "priority": { "lt": n } })),
        });
    }
    if positive {
        Expr::and(checks)
    } else {
        Expr::or(checks)
    }
}

fn constant(value: bool) -> Expr {
    if value {
        Expr::True
    } else {
        Expr::False
    }
}

/// The `IssueFilter` key a field compares by id, for the fields that are a
/// single relation.
fn relation(field: Field) -> Option<&'static str> {
    Some(match field {
        Field::Assignee => "assignee",
        Field::Author => "creator",
        Field::Project => "project",
        Field::Milestone => "projectMilestone",
        Field::Status => "state",
        Field::Team => "team",
        Field::Label | Field::Type | Field::Priority | Field::Cycle => return None,
    })
}

/// Whether the field is set: `positive` false asks whether it is unset.
/// Mirrors [`IssueFacts::is_set`] over [`linear_facts`].
fn is_set(field: Field, positive: bool) -> Expr {
    let unset = !positive;
    match field {
        Field::Label => {
            let op = if positive { "gt" } else { "eq" };
            Expr::leaf(json!({ "labels": { "length": { op: 0 } } }))
        }
        Field::Priority => {
            let op = if positive { "neq" } else { "eq" };
            Expr::leaf(json!({ "priority": { op: 0 } }))
        }
        Field::Cycle => Expr::leaf(json!({ "cycle": { "null": unset } })),
        // Every Linear issue has a state and a team.
        Field::Status | Field::Team => constant(positive),
        // Linear issues have no type.
        Field::Type => constant(!positive),
        other => match relation(other) {
            Some(key) => Expr::leaf(json!({ key: { "null": unset } })),
            None => constant(!positive),
        },
    }
}

/// Whether `value` holds for the issue's `field` (or doesn't, when `yes` is
/// false). Mirrors the evaluator's `holds` over [`linear_facts`].
fn holds(field: Field, value: &Value, res: &Resolution, yes: bool) -> Expr {
    match value {
        Value::Priority(p) => {
            if field != Field::Priority {
                return constant(!yes);
            }
            let op = if yes { "eq" } else { "neq" };
            Expr::leaf(json!({ "priority": { op: p.linear_number() } }))
        }
        Value::Cycle(c) => {
            if field != Field::Cycle {
                return constant(!yes);
            }
            let test = match c {
                CycleRef::Number(n) => Some(json!({ "number": { (if yes { "eq" } else { "neq" }): n } })),
                relative => {
                    let id = match relative {
                        CycleRef::Current => &res.current_cycle,
                        CycleRef::Next => &res.next_cycle,
                        _ => &res.previous_cycle,
                    };
                    id.as_ref().map(|id| json!({ "id": { (if yes { "eq" } else { "neq" }): id } }))
                }
            };
            match (test, yes) {
                (None, yes) => constant(!yes),
                (Some(t), true) => Expr::leaf(json!({ "cycle": t })),
                // An issue with no cycle isn't in this one.
                (Some(t), false) => Expr::or([
                    Expr::leaf(json!({ "cycle": { "null": true } })),
                    Expr::leaf(json!({ "cycle": t })),
                ]),
            }
        }
        Value::NoneSet | Value::Unassigned => is_set(field, !yes),
        Value::AnySet | Value::Anyone => is_set(field, yes),
        Value::Me => match (&res.me, field) {
            (Some(me), Field::Assignee | Field::Author) => ids_test(field, std::slice::from_ref(me), yes),
            _ => constant(!yes),
        },
        Value::Name(name) => match res.ids(field, name) {
            Some(ids) => ids_test(field, ids, yes),
            None => constant(!yes),
        },
    }
}

/// The field has one of `ids` (or none of them, when `yes` is false).
fn ids_test(field: Field, ids: &[String], yes: bool) -> Expr {
    if field == Field::Label {
        return if yes {
            Expr::leaf(json!({ "labels": { "some": { "id": { "in": ids } } } }))
        } else {
            Expr::leaf(json!({ "labels": { "every": { "id": { "nin": ids } } } }))
        };
    }
    match relation(field) {
        Some(key) => {
            let op = if yes { "in" } else { "nin" };
            Expr::leaf(json!({ key: { "id": { op: ids } } }))
        }
        // Type, priority and cycle have no names on Linear.
        None => constant(!yes),
    }
}

/// What board rules know about a Linear issue (ids compared, names shown).
pub(crate) fn linear_facts(issue: &LinearIssue) -> IssueFacts {
    let user = |u: &crate::linear_client::LinearUser| FactRef::new(u.id.clone(), super::mapping::user_token(u));
    let named = |r: &crate::linear_client::LinearRef| FactRef::new(r.id.clone(), r.name.clone());
    IssueFacts {
        labels: issue.labels.iter().flat_map(|c| c.nodes.iter()).map(named).collect(),
        assignees: issue.assignee.iter().map(user).collect(),
        author: issue.creator.as_ref().map(user),
        projects: issue.project.iter().map(named).collect(),
        team: issue.team.as_ref().map(|t| FactRef::new(t.id.clone(), if t.key.is_empty() { t.name.clone() } else { t.key.clone() })),
        milestone: issue.project_milestone.as_ref().map(named),
        status: Some(FactRef::new(issue.state.id.clone(), issue.state.name.clone())),
        issue_type: None,
        priority: Priority::from_linear_number(issue.priority as u8),
        native: issue.shelbi_attachment().is_none(),
        unread: Vec::new(),
        cycle: issue.cycle.as_ref().map(|c| CycleFact { id: c.id.clone(), number: c.number as u32 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::matching::{FieldCondition as FC, Lookup};

    fn res() -> Resolution {
        let mut r = Resolution { me: Some("u-me".into()), ..Resolution::default() };
        r.insert(Field::Label, "bug", ["l-bug"]);
        r.insert(Field::Label, "private", ["l-private"]);
        r.insert(Field::Project, "a", ["p-a"]);
        r.insert(Field::Project, "b", ["p-b"]);
        r
    }

    fn rule(name: &str, c: Condition) -> BoardRule {
        BoardRule::include(name, c)
    }

    #[test]
    fn no_rules_is_the_team_alone() {
        let f = scope_filter("t", &rules_expr(&[], &res())).unwrap();
        assert_eq!(Json::Object(f), json!({ "team": { "id": { "eq": "t" } } }));
    }

    #[test]
    fn includes_or_and_excludes_negate_by_de_morgan() {
        let rules = vec![
            rule(
                "My work",
                Condition::Fields(vec![
                    FC::any_of(Field::Assignee, [Value::Me]),
                    FC::any_of(Field::Project, [Value::name("A"), Value::name("B")]),
                ]),
            ),
            rule("Bugs", Condition::field(FC::all_of(Field::Label, [Value::name("bug")]))),
            BoardRule::exclude(
                "Private",
                Condition::Fields(vec![
                    FC::any_of(Field::Label, [Value::name("private")]),
                    FC::any_of(Field::Assignee, [Value::Unassigned]),
                ]),
            ),
        ];
        let f = scope_filter("t", &rules_expr(&rules, &res())).unwrap();
        assert_eq!(
            Json::Object(f),
            json!({
                "team": { "id": { "eq": "t" } },
                "and": [
                    { "or": [
                        { "and": [
                            { "assignee": { "id": { "in": ["u-me"] } } },
                            { "or": [
                                { "project": { "id": { "in": ["p-a"] } } },
                                { "project": { "id": { "in": ["p-b"] } } },
                            ] },
                        ] },
                        { "labels": { "some": { "id": { "in": ["l-bug"] } } } },
                    ] },
                    { "or": [
                        { "labels": { "every": { "id": { "nin": ["l-private"] } } } },
                        { "assignee": { "null": false } },
                    ] },
                ],
            })
        );
    }

    #[test]
    fn unresolved_names_match_nothing_and_broken_excludes_are_skipped() {
        let only = vec![rule("Gone", Condition::field(FC::any_of(Field::Label, [Value::name("gone")])))];
        assert_eq!(rules_expr(&only, &res()), Expr::False);
        assert!(scope_filter("t", &rules_expr(&only, &res())).is_none());
        let excl = vec![BoardRule::exclude("Gone", Condition::field(FC::any_of(Field::Label, [Value::name("gone")])))];
        assert_eq!(rules_expr(&excl, &res()), Expr::True);
        let mut amb = res();
        amb.names.insert("label:x".into(), Lookup::Ambiguous(vec!["1".into(), "2".into()]));
        let neg = vec![rule("Not x", Condition::field(FC::none_of(Field::Label, [Value::name("x")])))];
        assert_eq!(rules_expr(&neg, &amb), Expr::True, "a none-of an unknown name holds");
    }

    #[test]
    fn a_disabled_rule_is_left_out() {
        let mut r = rule("Bugs", Condition::field(FC::any_of(Field::Label, [Value::name("bug")])));
        r.enabled = false;
        assert_eq!(rules_expr(&[r], &res()), Expr::True);
    }

    #[test]
    fn priority_ranges_compile_to_linear_numbers() {
        let at_least = vec![rule("Hot", Condition::field(FC::priority_at_least(Priority::High)))];
        assert_eq!(rules_expr(&at_least, &res()), Expr::Leaf(json!({ "priority": { "gte": 1, "lte": 2 } })));
        let not_low = vec![BoardRule::exclude("Low", Condition::field(FC::priority_at_most(Priority::Low)))];
        assert_eq!(rules_expr(&not_low, &res()), Expr::Leaf(json!({ "priority": { "lt": 4 } })));
    }
}
