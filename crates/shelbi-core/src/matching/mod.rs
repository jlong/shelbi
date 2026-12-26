//! Board rules: which tracker issues are on a project's board.
//!
//! See `docs:Plans/tracker-matching-rules.md` (§1, and its "Decisions (user,
//! 2026-12-18)" section). A tracker connection block (`issue_tracker.github`
//! or `issue_tracker.linear`) carries an ordered list of named
//! [`BoardRule`]s. An issue is on the board when it matches **any** enabled
//! include rule (or there are no enabled include rules) and **no** enabled
//! exclude rule, whatever their order. Order only decides which rule supplies
//! an issue's attributes ([`ResolvedAttrs`]) and which rule new issues are
//! created under ([`creation_rule`]).
//!
//! The model is tracker-neutral: a rule names labels, users, projects and so
//! on by name, a per-backend resolver turns those names into the tracker's ids
//! (a [`Resolution`]), and the evaluator compares ids against an issue's
//! [`IssueFacts`]. A field one tracker doesn't have is a lint error
//! ([`Field::supported_by`]), not a different schema.
//!
//! ```yaml
//! issue_tracker:
//!   backend: linear
//!   linear:
//!     team: ENG
//!     rules:
//!       - name: My work
//!         match:
//!           assignee: me
//!           project: [Shelbi, Desktop]
//!           label: { none: [wontfix] }
//!       - name: Private
//!         exclude: true
//!         match: { label: private }
//! ```
//!
//! Pieces:
//! - the model and its YAML shorthand (this module and `serde_impl`);
//! - [`evaluate`] and [`explain`] (`eval`);
//! - [`derive_creation`] / [`creation_rule`]: what a new issue must have to
//!   match a rule (`creation`);
//! - [`validate_rules`] / [`check_references`]: the `config lint` codes
//!   (`lint`);
//! - [`plan_new_issue`] / [`new_issue_options`]: creating an issue that
//!   matches a rule, or refusing with what it is missing (`plan`);
//! - [`IssueWhy`] / [`trace_rows`]: `shelbi issue why` and the issue pane's
//!   reason, worded (`why`);
//! - [`add_rule`], [`move_rule`] and the other list edits, [`RuleFlags`]
//!   and [`describe_condition`]: `shelbi tracker rules` (`edit`);
//! - [`preview_rules`] / [`preview_rule`]: `rules test` and Settings' live
//!   preview (`preview`);
//! - [`legacy_linear_rule`]: today's `linear.project/label/assignee` filters as
//!   one rule (`legacy`).

mod creation;
mod edit;
mod eval;
mod legacy;
mod lint;
mod plan;
mod preview;
mod serde_impl;
mod why;
#[cfg(test)]
mod why_tests;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod edit_tests;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

pub use creation::{
    creation_rule, derive_creation, Blocker, Choice, Creation, CreationRule, Need,
};
pub use edit::{
    add_rule, closest, copy_rule, describe_attrs, describe_condition, describe_field, find_rule,
    move_rule, remove_rule, rename_rule, replace_rule, rule_kind, set_rule_enabled, FlagKind,
    RuleFlags, RulePosition,
};
pub use eval::{
    evaluate, explain, CheckKind, CheckTrace, ConditionTrace, FieldTrace, IgnoredRule,
    MatchResult, MatchTrace, ResolvedAttrs, RuleOutcome, RuleTrace, Sourced,
};
pub use legacy::{legacy_linear_rule, starter_rule, LEGACY_LINEAR_RULE_NAME};
pub use plan::{
    field_flag, new_issue_options, plan_new_issue, CreateRefusal, HintStyle, NewIssueAsk,
    NewIssueOptions, NewIssuePlan, Pick, PickText, Problem, RuleOption, RuleOptions,
};
pub use preview::{
    preview_rule, preview_rules, PreviewIssue, RuleCount, RulePreview, RulesPreview, SampleIssue,
};
pub use why::{
    attrs_line, render_rows, trace_rows, HeldBy, IssueWhy, RuleHead, RuleMark, TraceRow, WhyOutcome,
};
pub use lint::{
    check_references, validate_rules, validate_tracker_rules, DiagnosticLevel, RuleDiagnostic,
    RulesContext,
};

use crate::model::IssueTrackerBackend;

/// How deep groups may nest before `config lint` refuses the rule
/// (`rules.too-deep`, plan D5).
pub const MAX_GROUP_DEPTH: usize = 4;

/// One named board rule (plan §1.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardRule {
    /// Shown in Settings, `issue why` and events; unique in the project,
    /// case-insensitively (`rules.name-duplicate`).
    #[serde(default)]
    pub name: String,
    /// `false` keeps the rule but it matches nothing. Omitted when `true`.
    #[serde(default = "crate::model::default_true", skip_serializing_if = "crate::model::is_true")]
    pub enabled: bool,
    /// An exclude rule removes what it matches from the board. Omitted when
    /// `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub exclude: bool,
    /// The condition (YAML `match`). Absent matches everything in scope.
    #[serde(rename = "match", default, skip_serializing_if = "Condition::is_empty_map")]
    pub matcher: Condition,
    /// Workflow for matched issues that carry no Shelbi metadata (plan D6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Per-rule overrides of the project's agent rules (plan D7).
    #[serde(default, skip_serializing_if = "AgentRulesOverride::is_empty")]
    pub agent_rules: AgentRulesOverride,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl BoardRule {
    /// An enabled include rule named `name` matching `matcher`.
    pub fn include(name: impl Into<String>, matcher: Condition) -> Self {
        BoardRule {
            name: name.into(),
            enabled: true,
            exclude: false,
            matcher,
            workflow: None,
            agent_rules: AgentRulesOverride::default(),
        }
    }

    /// An enabled exclude rule named `name` matching `matcher`.
    pub fn exclude(name: impl Into<String>, matcher: Condition) -> Self {
        BoardRule { exclude: true, ..BoardRule::include(name, matcher) }
    }

    /// An enabled include rule.
    pub fn is_active_include(&self) -> bool {
        self.enabled && !self.exclude
    }

    /// An enabled exclude rule.
    pub fn is_active_exclude(&self) -> bool {
        self.enabled && self.exclude
    }
}

/// A rule's per-rule `agent_rules` (plan D7): each set key overrides the
/// project's [`AgentRules`](crate::model::AgentRules) for the issues the rule
/// supplies it to (plan D8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRulesOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_review: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_only: Option<bool>,
}

impl AgentRulesOverride {
    /// No key set (the block is omitted).
    pub fn is_empty(&self) -> bool {
        self.require_review.is_none() && self.assigned_only.is_none()
    }
}

/// A rule's condition tree (plan §1.2).
///
/// `Fields` is the map form, `{ label: bug, assignee: me }`: one entry per
/// field, ANDed, kept in the order written so a round trip writes the same
/// shorthand back. `All` / `Any` are the explicit groups. There is no generic
/// `not` group (plan D4): negation lives on fields (`none:`) and on exclude
/// rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Fields(Vec<FieldCondition>),
}

impl Default for Condition {
    /// The empty map: matches everything.
    fn default() -> Self {
        Condition::Fields(Vec::new())
    }
}

impl Condition {
    /// The empty map form (what an absent `match` reads as).
    pub fn is_empty_map(&self) -> bool {
        matches!(self, Condition::Fields(f) if f.is_empty())
    }

    /// A map of one field condition.
    pub fn field(fc: FieldCondition) -> Self {
        Condition::Fields(vec![fc])
    }

    /// True when this condition can't rule anything out: it matches every
    /// issue whatever its facts (`rules.matches-everything` /
    /// `rules.exclude-everything`).
    pub fn is_unconstrained(&self) -> bool {
        match self {
            Condition::Fields(fields) => fields.iter().all(FieldCondition::is_vacuous),
            Condition::All(items) => items.iter().all(Condition::is_unconstrained),
            Condition::Any(items) => items.iter().any(Condition::is_unconstrained),
        }
    }

    /// Group nesting depth: a map is 0, a group one more than its deepest
    /// item.
    pub fn depth(&self) -> usize {
        match self {
            Condition::Fields(_) => 0,
            Condition::All(items) | Condition::Any(items) => {
                1 + items.iter().map(Condition::depth).max().unwrap_or(0)
            }
        }
    }

    /// Every field condition in the tree, depth first.
    pub fn field_conditions(&self) -> Vec<&FieldCondition> {
        let mut out = Vec::new();
        self.collect_fields(&mut out);
        out
    }

    fn collect_fields<'a>(&'a self, out: &mut Vec<&'a FieldCondition>) {
        match self {
            Condition::Fields(fields) => out.extend(fields.iter()),
            Condition::All(items) | Condition::Any(items) => {
                for item in items {
                    item.collect_fields(out);
                }
            }
        }
    }
}

/// The fields a rule can test (plan §1.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Label,
    Assignee,
    Author,
    Project,
    Team,
    Milestone,
    Status,
    Type,
    Priority,
    Cycle,
}

impl Field {
    /// Every field, in the plan's table order.
    pub const ALL: [Field; 10] = [
        Field::Label,
        Field::Assignee,
        Field::Author,
        Field::Project,
        Field::Team,
        Field::Milestone,
        Field::Status,
        Field::Type,
        Field::Priority,
        Field::Cycle,
    ];

    /// The YAML key.
    pub fn key(self) -> &'static str {
        match self {
            Field::Label => "label",
            Field::Assignee => "assignee",
            Field::Author => "author",
            Field::Project => "project",
            Field::Team => "team",
            Field::Milestone => "milestone",
            Field::Status => "status",
            Field::Type => "type",
            Field::Priority => "priority",
            Field::Cycle => "cycle",
        }
    }

    /// The field for a YAML key.
    pub fn from_key(key: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.key() == key)
    }

    /// Whether `backend` can test this field (plan §1.3): GitHub has no
    /// team, priority or cycle; Linear has no issue type. Other backends
    /// have no rules, so nothing is supported.
    pub fn supported_by(self, backend: IssueTrackerBackend) -> bool {
        match backend {
            IssueTrackerBackend::Github => {
                !matches!(self, Field::Team | Field::Priority | Field::Cycle)
            }
            IssueTrackerBackend::Linear => self != Field::Type,
            IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => false,
        }
    }

    /// The fields `backend` supports, in table order.
    pub fn supported_fields(backend: IssueTrackerBackend) -> Vec<Field> {
        Field::ALL.into_iter().filter(|f| f.supported_by(backend)).collect()
    }

    /// Whether an issue can hold several values of this field on `backend`
    /// (labels everywhere; assignees and projects on GitHub).
    pub fn multi_valued(self, backend: IssueTrackerBackend) -> bool {
        match self {
            Field::Label => true,
            Field::Assignee | Field::Project => backend == IssueTrackerBackend::Github,
            _ => false,
        }
    }

    /// Whether values of this field are names the resolver turns into ids
    /// (everything but priority and cycle, whose values are fixed words).
    pub fn takes_names(self) -> bool {
        !matches!(self, Field::Priority | Field::Cycle)
    }

    /// Whether `me` names the connected account in this field.
    pub fn takes_me(self) -> bool {
        matches!(self, Field::Assignee | Field::Author)
    }
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

/// One field's test (plan §1.2 "Field value forms"). The present keys are
/// ANDed. `None` means the key is absent; `Some(vec![])` is an explicit empty
/// list (`any: []` matches nothing, `all: []` / `none: []` everything).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldCondition {
    pub field: Field,
    /// Has / is any of these.
    pub any: Option<Vec<Value>>,
    /// Has all of these (set-valued fields; on a single-valued field every
    /// value must name the one it has).
    pub all: Option<Vec<Value>>,
    /// Has none of these / is not.
    pub none: Option<Vec<Value>>,
    /// Ordered fields (priority): at least this.
    pub at_least: Option<Priority>,
    /// Ordered fields (priority): at most this.
    pub at_most: Option<Priority>,
}

impl FieldCondition {
    fn empty(field: Field) -> Self {
        FieldCondition { field, any: None, all: None, none: None, at_least: None, at_most: None }
    }

    /// `field` is / has any of `values` (a scalar when there is one).
    pub fn any_of(field: Field, values: impl IntoIterator<Item = Value>) -> Self {
        FieldCondition { any: Some(values.into_iter().collect()), ..Self::empty(field) }
    }

    /// `field` has all of `values`.
    pub fn all_of(field: Field, values: impl IntoIterator<Item = Value>) -> Self {
        FieldCondition { all: Some(values.into_iter().collect()), ..Self::empty(field) }
    }

    /// `field` has none of `values`.
    pub fn none_of(field: Field, values: impl IntoIterator<Item = Value>) -> Self {
        FieldCondition { none: Some(values.into_iter().collect()), ..Self::empty(field) }
    }

    /// `priority: { at_least: p }`.
    pub fn priority_at_least(p: Priority) -> Self {
        FieldCondition { at_least: Some(p), ..Self::empty(Field::Priority) }
    }

    /// `priority: { at_most: p }`.
    pub fn priority_at_most(p: Priority) -> Self {
        FieldCondition { at_most: Some(p), ..Self::empty(Field::Priority) }
    }

    /// True when no key constrains anything (every issue passes).
    pub fn is_vacuous(&self) -> bool {
        self.any.is_none()
            && self.all.as_ref().is_none_or(Vec::is_empty)
            && self.none.as_ref().is_none_or(Vec::is_empty)
            && self.at_least.is_none()
            && self.at_most.is_none()
    }

    /// Every value this condition names, positive or negative.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.any
            .iter()
            .chain(self.all.iter())
            .chain(self.none.iter())
            .flatten()
    }
}

/// A value in a field condition (plan §1.2 "Reserved scalar words").
///
/// Which words are reserved depends on the field and on where the value is
/// written: as a scalar or in a bare list, `unassigned` / `anyone`
/// (assignee) and `none` / `any` (project, milestone, type) are words;
/// inside an explicit `{ any | all | none: [..] }` list they are names, so a
/// project really called "none" is `project: { any: [none] }`. `me` (assignee,
/// author) is a word everywhere. Priority and cycle values are always words.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Value {
    /// The connected account (assignee, author).
    Me,
    /// No assignee.
    Unassigned,
    /// Assigned to someone.
    Anyone,
    /// The field is unset (no project, milestone, type, priority or cycle).
    NoneSet,
    /// The field is set to something.
    AnySet,
    /// A priority word.
    Priority(Priority),
    /// A cycle word or number.
    Cycle(CycleRef),
    /// A label, user, project, team, milestone, status or type, by name (or
    /// id); resolved case-insensitively.
    Name(String),
}

impl Value {
    /// A [`Value::Name`].
    pub fn name(name: impl Into<String>) -> Self {
        Value::Name(name.into())
    }

    /// The value as the user would read it (`me`, `unassigned`, `bug`).
    pub fn label(&self) -> String {
        match self {
            Value::Me => "me".into(),
            Value::Unassigned => "unassigned".into(),
            Value::Anyone => "anyone".into(),
            Value::NoneSet => "none".into(),
            Value::AnySet => "any".into(),
            Value::Priority(p) => p.word().into(),
            Value::Cycle(c) => c.label(),
            Value::Name(n) => n.clone(),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Linear's priorities, most urgent first. "No priority" is
/// [`Value::NoneSet`] / an issue whose priority is `None`; it is unranked, so
/// it never satisfies `at_least` / `at_most`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
}

impl Priority {
    pub const ALL: [Priority; 4] = [Priority::Urgent, Priority::High, Priority::Medium, Priority::Low];

    /// The YAML word.
    pub fn word(self) -> &'static str {
        match self {
            Priority::Urgent => "urgent",
            Priority::High => "high",
            Priority::Medium => "medium",
            Priority::Low => "low",
        }
    }

    /// The priority for a word, case-insensitively.
    pub fn from_word(word: &str) -> Option<Priority> {
        Priority::ALL.into_iter().find(|p| p.word().eq_ignore_ascii_case(word))
    }

    /// Linear's number (1 urgent .. 4 low; 0 is "no priority").
    pub fn linear_number(self) -> u8 {
        self as u8 + 1
    }

    /// The priority for Linear's number; `None` for 0 (no priority) or out of
    /// range.
    pub fn from_linear_number(n: u8) -> Option<Priority> {
        Priority::ALL.into_iter().find(|p| p.linear_number() == n)
    }

    /// `self` is at least as urgent as `other`.
    pub fn at_least(self, other: Priority) -> bool {
        self <= other
    }
}

/// A cycle value: relative to now, or by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CycleRef {
    Current,
    Next,
    Previous,
    Number(u32),
}

impl CycleRef {
    fn label(self) -> String {
        match self {
            CycleRef::Current => "current".into(),
            CycleRef::Next => "next".into(),
            CycleRef::Previous => "previous".into(),
            CycleRef::Number(n) => n.to_string(),
        }
    }
}

/// One fact value: the tracker's id (what evaluation compares) and the name
/// a person reads (what `explain` shows).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FactRef {
    pub id: String,
    pub name: String,
}

impl FactRef {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        FactRef { id: id.into(), name: name.into() }
    }
}

/// An issue's cycle.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CycleFact {
    pub id: String,
    pub number: u32,
}

/// What the evaluator knows about one issue, by field. A backend fills what
/// it has; a field it doesn't read stays empty.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IssueFacts {
    #[serde(default)]
    pub labels: Vec<FactRef>,
    #[serde(default)]
    pub assignees: Vec<FactRef>,
    #[serde(default)]
    pub author: Option<FactRef>,
    #[serde(default)]
    pub projects: Vec<FactRef>,
    #[serde(default)]
    pub team: Option<FactRef>,
    #[serde(default)]
    pub milestone: Option<FactRef>,
    #[serde(default)]
    pub status: Option<FactRef>,
    #[serde(default)]
    pub issue_type: Option<FactRef>,
    #[serde(default)]
    pub priority: Option<Priority>,
    #[serde(default)]
    pub cycle: Option<CycleFact>,
    /// The issue was made in the tracker and carries no Shelbi metadata (on
    /// GitHub: its labels don't say it is Shelbi's, whatever its text has). Not
    /// something a condition tests: a rule's `workflow` applies only to these
    /// (plan D6). Off when unknown, so a rule never overrides a workflow it
    /// can't see.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native: bool,
    /// Fields the read that produced these facts couldn't see (GitHub Projects
    /// membership on its REST fallback): empty here means "not read", not
    /// "none". They match nothing, but a rule that depends on one and requires
    /// review holds the issue back ([`ResolvedAttrs::review_unknown`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Field>,
}

impl IssueFacts {
    /// The facts for a name-valued field (empty for priority and cycle).
    pub fn refs(&self, field: Field) -> Vec<&FactRef> {
        match field {
            Field::Label => self.labels.iter().collect(),
            Field::Assignee => self.assignees.iter().collect(),
            Field::Project => self.projects.iter().collect(),
            Field::Author => self.author.iter().collect(),
            Field::Team => self.team.iter().collect(),
            Field::Milestone => self.milestone.iter().collect(),
            Field::Status => self.status.iter().collect(),
            Field::Type => self.issue_type.iter().collect(),
            Field::Priority | Field::Cycle => Vec::new(),
        }
    }

    /// Whether the field has any value.
    pub fn is_set(&self, field: Field) -> bool {
        match field {
            Field::Priority => self.priority.is_some(),
            Field::Cycle => self.cycle.is_some(),
            other => !self.refs(other).is_empty(),
        }
    }

    /// The field's values as a person reads them (for `explain`).
    pub fn display(&self, field: Field) -> Vec<String> {
        match field {
            Field::Priority => self.priority.iter().map(|p| p.word().to_string()).collect(),
            Field::Cycle => self.cycle.iter().map(|c| c.number.to_string()).collect(),
            other => self.refs(other).into_iter().map(|r| r.name.clone()).collect(),
        }
    }
}

/// What a name resolved to on the tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "ids")]
pub enum Lookup {
    /// The ids it names (several for a Linear group label, which matches its
    /// children).
    Found(Vec<String>),
    /// Two or more objects share the name; the YAML must use an id.
    Ambiguous(Vec<String>),
    /// The tracker can't be asked about this name without a token scope the
    /// connection lacks (GitHub Projects need `read:project`).
    NeedsScope(String),
}

/// The tracker's ids for every name the rules use, built by a per-backend
/// resolver (and cached by it, keyed by the rules). Names are looked up
/// case-insensitively; a name with no entry is unknown (a broken reference).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Resolution {
    /// The connected account's user id (`me`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub me: Option<String>,
    /// The project's team id (Linear): a `team` condition naming another team
    /// is out of scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_team: Option<String>,
    /// The active cycle's id, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_cycle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cycle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_cycle: Option<String>,
    /// `"<field>:<lowercased name>"` to what it resolved to.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, Lookup>,
}

impl Resolution {
    fn key(field: Field, name: &str) -> String {
        format!("{}:{}", field.key(), name.trim().to_lowercase())
    }

    /// Record that `name` in `field` resolves to `ids`.
    pub fn insert(&mut self, field: Field, name: &str, ids: impl IntoIterator<Item = impl Into<String>>) {
        let ids = ids.into_iter().map(Into::into).collect();
        self.names.insert(Self::key(field, name), Lookup::Found(ids));
    }

    /// Record that `name` in `field` can't be checked without the token scope
    /// `scope` (it matches nothing until the scope is granted).
    pub fn insert_needs_scope(&mut self, field: Field, name: &str, scope: &str) {
        self.names.insert(Self::key(field, name), Lookup::NeedsScope(scope.to_string()));
    }

    /// Record that `name` in `field` matches several objects.
    pub fn insert_ambiguous(
        &mut self,
        field: Field,
        name: &str,
        ids: impl IntoIterator<Item = impl Into<String>>,
    ) {
        let ids = ids.into_iter().map(Into::into).collect();
        self.names.insert(Self::key(field, name), Lookup::Ambiguous(ids));
    }

    /// What `name` in `field` resolved to; `None` when unknown.
    pub fn lookup(&self, field: Field, name: &str) -> Option<&Lookup> {
        self.names.get(&Self::key(field, name))
    }

    /// The ids `name` resolves to, when it resolves cleanly.
    pub fn ids(&self, field: Field, name: &str) -> Option<&[String]> {
        match self.lookup(field, name) {
            Some(Lookup::Found(ids)) => Some(ids),
            _ => None,
        }
    }
}

/// Every name the rules use that a resolver must look up, by field, each
/// once (case-insensitively), in first-use order. Includes disabled rules,
/// so turning one on needs no new resolve.
pub fn rule_names(rules: &[BoardRule]) -> Vec<(Field, String)> {
    let mut out: Vec<(Field, String)> = Vec::new();
    for rule in rules {
        for fc in rule.matcher.field_conditions() {
            for value in fc.values() {
                if let Value::Name(name) = value {
                    let seen = out
                        .iter()
                        .any(|(f, n)| *f == fc.field && n.eq_ignore_ascii_case(name.trim()));
                    if !seen {
                        out.push((fc.field, name.trim().to_string()));
                    }
                }
            }
        }
    }
    out
}

/// Whether any rule uses `me` (so the resolver must know the viewer).
pub fn rules_use_me(rules: &[BoardRule]) -> bool {
    rules
        .iter()
        .flat_map(|r| r.matcher.field_conditions())
        .any(|fc| fc.values().any(|v| *v == Value::Me))
}

/// A reference in a rule that doesn't resolve (plan §3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenRef {
    pub field: Field,
    /// The name as written (`me` for the connected account).
    pub name: String,
    pub problem: BrokenProblem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "ids")]
pub enum BrokenProblem {
    /// The tracker has nothing by that name.
    Unknown,
    /// Several objects share the name.
    Ambiguous(Vec<String>),
    /// `me`, but the connected account isn't known.
    NoAccount,
    /// The tracker can't be read for this field without the token scope named
    /// (GitHub Projects need `read:project`).
    NeedsScope(String),
}

impl BrokenRef {
    /// One line naming the problem, for Settings, lint and notices.
    pub fn describe(&self) -> String {
        match &self.problem {
            BrokenProblem::Unknown => {
                format!("names {} `{}`, which doesn't exist", self.field, self.name)
            }
            BrokenProblem::Ambiguous(ids) => format!(
                "names {} `{}`, which matches {} objects ({}); use an id",
                self.field,
                self.name,
                ids.len(),
                ids.join(", ")
            ),
            BrokenProblem::NoAccount => {
                format!("uses {} `me`, but the connected account isn't known", self.field)
            }
            BrokenProblem::NeedsScope(scope) => format!(
                "names {} `{}`, which Shelbi can't read without the `{scope}` scope \
                 (run `gh auth refresh -s {scope}`)",
                self.field, self.name
            ),
        }
    }
}

/// The references in `rule` that don't resolve against `res`.
pub fn broken_references(rule: &BoardRule, res: &Resolution) -> Vec<BrokenRef> {
    let mut out: Vec<BrokenRef> = Vec::new();
    for fc in rule.matcher.field_conditions() {
        for value in fc.values() {
            let broken = match value {
                Value::Me if res.me.is_none() => Some(BrokenRef {
                    field: fc.field,
                    name: "me".into(),
                    problem: BrokenProblem::NoAccount,
                }),
                Value::Name(name) => match res.lookup(fc.field, name) {
                    None => Some(BrokenRef {
                        field: fc.field,
                        name: name.clone(),
                        problem: BrokenProblem::Unknown,
                    }),
                    Some(Lookup::Ambiguous(ids)) => Some(BrokenRef {
                        field: fc.field,
                        name: name.clone(),
                        problem: BrokenProblem::Ambiguous(ids.clone()),
                    }),
                    Some(Lookup::NeedsScope(scope)) => Some(BrokenRef {
                        field: fc.field,
                        name: name.clone(),
                        problem: BrokenProblem::NeedsScope(scope.clone()),
                    }),
                    Some(Lookup::Found(_)) => None,
                },
                _ => None,
            };
            if let Some(b) = broken {
                if !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
    out
}
