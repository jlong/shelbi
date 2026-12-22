//! Membership (plan D2), attribute resolution (plan D8) and the per-condition
//! explanation behind `shelbi issue why` (plan §5).

use serde::{Deserialize, Serialize, Serializer};

use super::{
    broken_references, BoardRule, BrokenRef, Condition, CycleRef, Field, FieldCondition,
    IssueFacts, Lookup, Priority, Resolution, Value,
};
use crate::model::AgentRules;

/// An attribute value and the rule that supplied it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sourced<T> {
    pub value: T,
    pub rule: String,
}

/// The attributes the matching rules give an issue (plan D8). For each one
/// separately, the first enabled include rule in list order that matches the
/// issue and sets it supplies it; `None` means the project default applies.
///
/// `workflow` is only ever given to an issue that carries no Shelbi metadata
/// ([`IssueFacts::native`], plan D6): one Shelbi created, or whose workflow
/// someone set, keeps its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedAttrs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Sourced<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_review: Option<Sourced<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_only: Option<Sourced<bool>>,
    /// A rule that requires review and would come first, but whose conditions
    /// can't be read for this issue (a project without `read:project`, an
    /// ambiguous name). Whether it matches is unknown, so the issue is treated
    /// as needing review ([`agent_rules`](Self::agent_rules)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_unknown: Option<String>,
}

impl ResolvedAttrs {
    /// No rule sets anything for the issue: the project's settings apply.
    pub fn is_empty(&self) -> bool {
        *self == ResolvedAttrs::default()
    }

    /// The project's agent rules with the rules' overrides applied. Review is
    /// required when it can't be told whether a rule requires it.
    pub fn agent_rules(&self, project: AgentRules) -> AgentRules {
        AgentRules {
            require_review: self.review_unknown.is_some()
                || self.require_review.as_ref().map_or(project.require_review, |s| s.value),
            assigned_only: self.assigned_only.as_ref().map_or(project.assigned_only, |s| s.value),
        }
    }

    fn resolve(rules: &[BoardRule], facts: &IssueFacts, res: &Resolution) -> Self {
        let mut attrs = ResolvedAttrs::default();
        for rule in rules.iter().filter(|r| r.is_active_include()) {
            let sets = &rule.agent_rules;
            if !condition_matches(&rule.matcher, facts, res) {
                if sets.require_review == Some(true)
                    && attrs.require_review.is_none()
                    && attrs.review_unknown.is_none()
                    && could_match(&rule.matcher, facts, res)
                {
                    attrs.review_unknown = Some(rule.name.clone());
                }
                continue;
            }
            let from = |value: bool| Sourced { value, rule: rule.name.clone() };
            if attrs.workflow.is_none() && facts.native {
                attrs.workflow = rule.workflow.clone().map(|value| Sourced { value, rule: rule.name.clone() });
            }
            if attrs.require_review.is_none() {
                attrs.require_review = sets.require_review.map(from);
            }
            if attrs.assigned_only.is_none() {
                attrs.assigned_only = sets.assigned_only.map(from);
            }
        }
        attrs
    }
}

/// An exclude rule that was skipped because it names something that doesn't
/// resolve (the user's decision U10: ignored, not failed closed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IgnoredRule {
    pub name: String,
    pub broken: Vec<BrokenRef>,
}

/// Whether an issue is on the board, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchResult {
    pub on_board: bool,
    /// The enabled include rules that matched, in list order.
    pub included_by: Vec<String>,
    /// The enabled exclude rules that matched (and hid the issue).
    pub excluded_by: Vec<String>,
    /// Enabled exclude rules skipped as broken; surface these to the user.
    pub ignored: Vec<IgnoredRule>,
    pub attrs: ResolvedAttrs,
}

/// Decide whether an issue in scope is on the board (plan D2 and the user's
/// U2/U10): any enabled include rule matches (or there are none) and no
/// enabled exclude rule does, whatever the order. An exclude rule with a
/// broken reference is ignored and reported in [`MatchResult::ignored`].
pub fn evaluate(rules: &[BoardRule], facts: &IssueFacts, res: &Resolution) -> MatchResult {
    let mut has_include = false;
    let mut included: Vec<&BoardRule> = Vec::new();
    let mut excluded_by = Vec::new();
    let mut ignored = Vec::new();
    for rule in rules.iter().filter(|r| r.enabled) {
        if rule.exclude {
            let broken = broken_references(rule, res);
            if !broken.is_empty() {
                ignored.push(IgnoredRule { name: rule.name.clone(), broken });
            } else if condition_matches(&rule.matcher, facts, res) {
                excluded_by.push(rule.name.clone());
            }
        } else {
            has_include = true;
            if condition_matches(&rule.matcher, facts, res) {
                included.push(rule);
            }
        }
    }
    MatchResult {
        on_board: (!has_include || !included.is_empty()) && excluded_by.is_empty(),
        included_by: included.iter().map(|r| r.name.clone()).collect(),
        excluded_by,
        ignored,
        attrs: ResolvedAttrs::resolve(rules, facts, res),
    }
}

pub(super) fn condition_matches(c: &Condition, facts: &IssueFacts, res: &Resolution) -> bool {
    match c {
        Condition::All(items) => items.iter().all(|i| condition_matches(i, facts, res)),
        Condition::Any(items) => items.iter().any(|i| condition_matches(i, facts, res)),
        Condition::Fields(fields) => fields.iter().all(|fc| field_matches(fc, facts, res)),
    }
}

/// Whether the condition matches, or might: a field condition on something the
/// tracker can't be asked about, or this read didn't see, counts as a match. Conditions have no
/// generic negation (plan D4), so this is an upper bound on
/// [`condition_matches`].
fn could_match(c: &Condition, facts: &IssueFacts, res: &Resolution) -> bool {
    match c {
        Condition::All(items) => items.iter().all(|i| could_match(i, facts, res)),
        Condition::Any(items) => items.iter().any(|i| could_match(i, facts, res)),
        Condition::Fields(fields) => {
            fields.iter().all(|fc| {
                facts.unread.contains(&fc.field) || unreadable(fc, res) || field_matches(fc, facts, res)
            })
        }
    }
}

/// Whether a value of `fc` can't be read, as opposed to naming nothing. A name
/// the tracker answered "no such thing" for is a real answer: no issue has it.
fn unreadable(fc: &FieldCondition, res: &Resolution) -> bool {
    fc.values().any(|v| match v {
        Value::Me => res.me.is_none(),
        Value::Name(name) => match res.lookup(fc.field, name) {
            Some(Lookup::NeedsScope(_) | Lookup::Ambiguous(_)) => true,
            Some(Lookup::Found(_)) | None => false,
        },
        _ => false,
    })
}

fn field_matches(fc: &FieldCondition, facts: &IssueFacts, res: &Resolution) -> bool {
    checks(fc, facts, res).iter().all(|c| c.matched)
}

/// Whether `value` holds for the issue's `field`.
pub(super) fn holds(field: Field, value: &Value, facts: &IssueFacts, res: &Resolution) -> bool {
    match value {
        Value::Priority(p) => field == Field::Priority && facts.priority == Some(*p),
        Value::Cycle(c) => {
            field == Field::Cycle
                && facts.cycle.as_ref().is_some_and(|fact| {
                    let relative = |id: &Option<String>| id.as_deref() == Some(fact.id.as_str());
                    match c {
                        CycleRef::Current => relative(&res.current_cycle),
                        CycleRef::Next => relative(&res.next_cycle),
                        CycleRef::Previous => relative(&res.previous_cycle),
                        CycleRef::Number(n) => fact.number == *n,
                    }
                })
        }
        Value::NoneSet | Value::Unassigned => !facts.is_set(field),
        Value::AnySet | Value::Anyone => facts.is_set(field),
        Value::Me => res
            .me
            .as_ref()
            .is_some_and(|me| facts.refs(field).iter().any(|r| r.id == *me)),
        Value::Name(name) => res
            .ids(field, name)
            .is_some_and(|ids| facts.refs(field).iter().any(|r| ids.contains(&r.id))),
    }
}

fn in_range(p: Option<Priority>, at_least: Option<Priority>, at_most: Option<Priority>) -> bool {
    p.is_some_and(|p| at_least.is_none_or(|lo| p.at_least(lo)) && at_most.is_none_or(|hi| hi.at_least(p)))
}

/// Which key of a field condition a check is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Any,
    All,
    None,
    AtLeast,
    AtMost,
}

/// One key of a field condition, evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckTrace {
    pub kind: CheckKind,
    pub values: Vec<Value>,
    pub matched: bool,
    /// The listed values that hold for the issue (for `all`, the ones it has;
    /// for `none`, the ones that broke it).
    pub held: Vec<Value>,
}

impl CheckTrace {
    /// The check in words: "label has all of bug, from-support".
    pub fn describe(&self, field: Field) -> String {
        let verb = if field == Field::Label { "has" } else { "is" };
        let list = |vs: &[Value]| vs.iter().map(Value::label).collect::<Vec<_>>().join(", ");
        match (self.kind, self.values.as_slice()) {
            (CheckKind::AtLeast, [v]) => format!("{field} is at least {v}"),
            (CheckKind::AtMost, [v]) => format!("{field} is at most {v}"),
            (CheckKind::Any, [Value::NoneSet]) => format!("{field} is not set"),
            (CheckKind::Any, [Value::AnySet]) => format!("{field} is set"),
            (CheckKind::Any, [v]) => format!("{field} {verb} {v}"),
            (CheckKind::Any, vs) => format!("{field} {verb} any of {}", list(vs)),
            (CheckKind::All, vs) => format!("{field} has all of {}", list(vs)),
            (CheckKind::None, [v]) if field != Field::Label => format!("{field} is not {v}"),
            (CheckKind::None, vs) => format!("{field} {verb} none of {}", list(vs)),
            (CheckKind::AtLeast | CheckKind::AtMost, vs) => format!("{field} {}", list(vs)),
        }
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.label())
    }
}

fn checks(fc: &FieldCondition, facts: &IssueFacts, res: &Resolution) -> Vec<CheckTrace> {
    let held = |vs: &[Value]| -> Vec<Value> {
        vs.iter().filter(|v| holds(fc.field, v, facts, res)).cloned().collect()
    };
    let mut out = Vec::new();
    if let Some(vs) = &fc.any {
        let h = held(vs);
        out.push(CheckTrace { kind: CheckKind::Any, matched: !h.is_empty(), values: vs.clone(), held: h });
    }
    if let Some(vs) = &fc.all {
        let h = held(vs);
        out.push(CheckTrace { kind: CheckKind::All, matched: h.len() == vs.len(), values: vs.clone(), held: h });
    }
    if let Some(vs) = &fc.none {
        let h = held(vs);
        out.push(CheckTrace { kind: CheckKind::None, matched: h.is_empty(), values: vs.clone(), held: h });
    }
    let actual = if fc.field == Field::Priority { facts.priority } else { None };
    for (kind, bound) in [(CheckKind::AtLeast, fc.at_least), (CheckKind::AtMost, fc.at_most)] {
        if let Some(p) = bound {
            let (lo, hi) = if kind == CheckKind::AtLeast { (Some(p), None) } else { (None, Some(p)) };
            let matched = in_range(actual, lo, hi);
            out.push(CheckTrace {
                kind,
                values: vec![Value::Priority(p)],
                matched,
                held: if matched { actual.map(Value::Priority).into_iter().collect() } else { Vec::new() },
            });
        }
    }
    out
}

/// One field condition, evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldTrace {
    pub field: Field,
    pub matched: bool,
    pub checks: Vec<CheckTrace>,
    /// The issue's values for the field, as a person reads them.
    pub actual: Vec<String>,
}

/// A condition tree, evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ConditionTrace {
    All { matched: bool, items: Vec<ConditionTrace> },
    Any { matched: bool, items: Vec<ConditionTrace> },
    Fields { matched: bool, fields: Vec<FieldTrace> },
}

impl ConditionTrace {
    pub fn matched(&self) -> bool {
        match self {
            ConditionTrace::All { matched, .. }
            | ConditionTrace::Any { matched, .. }
            | ConditionTrace::Fields { matched, .. } => *matched,
        }
    }

    fn of(c: &Condition, facts: &IssueFacts, res: &Resolution) -> Self {
        match c {
            Condition::All(items) => {
                let items: Vec<_> = items.iter().map(|i| Self::of(i, facts, res)).collect();
                ConditionTrace::All { matched: items.iter().all(Self::matched), items }
            }
            Condition::Any(items) => {
                let items: Vec<_> = items.iter().map(|i| Self::of(i, facts, res)).collect();
                ConditionTrace::Any { matched: items.iter().any(Self::matched), items }
            }
            Condition::Fields(fields) => {
                let fields: Vec<FieldTrace> = fields
                    .iter()
                    .map(|fc| {
                        let checks = checks(fc, facts, res);
                        FieldTrace {
                            field: fc.field,
                            matched: checks.iter().all(|c| c.matched),
                            checks,
                            actual: facts.display(fc.field),
                        }
                    })
                    .collect();
                ConditionTrace::Fields { matched: fields.iter().all(|f| f.matched), fields }
            }
        }
    }
}

/// What a rule did for one issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOutcome {
    /// Turned off; it matches nothing.
    Off,
    /// Matched: an include rule put the issue on the board, an exclude rule
    /// hid it.
    Matched,
    NotMatched,
    /// An exclude rule with a broken reference, skipped (U10).
    Ignored,
}

/// One rule, evaluated against one issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleTrace {
    pub name: String,
    pub exclude: bool,
    pub outcome: RuleOutcome,
    pub condition: ConditionTrace,
    /// References in the rule that don't resolve.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub broken: Vec<BrokenRef>,
}

/// Every rule's verdict on one issue, condition by condition (plan D19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchTrace {
    pub on_board: bool,
    /// No enabled include rules: everything in scope is included.
    pub no_include_rules: bool,
    pub rules: Vec<RuleTrace>,
    pub attrs: ResolvedAttrs,
    /// The issue's own workflow, when a matching rule sets one and the issue
    /// keeps its own ([`keep_own_workflow`](Self::keep_own_workflow)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub own_workflow: Option<String>,
}

impl MatchTrace {
    /// Record that the issue is on `workflow` whatever the rules say, so the
    /// explanation tells the reader why a matching rule's workflow didn't
    /// apply (plan D6). Nothing to say for a [`native`](IssueFacts::native)
    /// issue, or when no matching rule sets a workflow.
    pub fn keep_own_workflow(&mut self, rules: &[BoardRule], facts: &IssueFacts, workflow: &str) {
        let overridden = rules
            .iter()
            .zip(&self.rules)
            .any(|(r, t)| r.workflow.is_some() && !t.exclude && t.outcome == RuleOutcome::Matched);
        self.own_workflow = (overridden && !facts.native).then(|| workflow.to_string());
    }
}

/// Explain [`evaluate`]'s verdict: each rule with each condition's outcome
/// and the issue's actual values. Agrees with [`evaluate`] on membership and
/// attributes.
pub fn explain(rules: &[BoardRule], facts: &IssueFacts, res: &Resolution) -> MatchTrace {
    let mut traces = Vec::with_capacity(rules.len());
    for rule in rules {
        let condition = ConditionTrace::of(&rule.matcher, facts, res);
        let broken = broken_references(rule, res);
        let outcome = if !rule.enabled {
            RuleOutcome::Off
        } else if rule.exclude && !broken.is_empty() {
            RuleOutcome::Ignored
        } else if condition.matched() {
            RuleOutcome::Matched
        } else {
            RuleOutcome::NotMatched
        };
        traces.push(RuleTrace { name: rule.name.clone(), exclude: rule.exclude, outcome, condition, broken });
    }
    let has_include = rules.iter().any(BoardRule::is_active_include);
    let any_included = traces.iter().any(|t| !t.exclude && t.outcome == RuleOutcome::Matched);
    let any_excluded = traces.iter().any(|t| t.exclude && t.outcome == RuleOutcome::Matched);
    MatchTrace {
        on_board: (!has_include || any_included) && !any_excluded,
        no_include_rules: !has_include,
        rules: traces,
        attrs: ResolvedAttrs::resolve(rules, facts, res),
        own_workflow: None,
    }
}
