//! What a new issue must have to match a rule (plan §3.2, the user's U7).
//!
//! [`derive_creation`] reads a rule's condition as a recipe: the fields to
//! set (`set`), fields that need some value with any one doing (`open`),
//! values to keep off (`avoid`), and open either/or choices the user must
//! pick from before saving (`choices`, from a field's `any` list or an `any`
//! group). What no creator can satisfy (an author other than you, a team out
//! of scope, a name that doesn't resolve, a contradiction) is a [`Blocker`],
//! and a rule with blockers is not creatable.

use serde::Serialize;

use super::{
    BoardRule, BrokenProblem, BrokenRef, Condition, Field, FieldCondition, Lookup, Priority,
    Resolution, Value,
};
use crate::model::IssueTrackerBackend;

/// One field value a new issue must carry. `Unassigned` / `NoneSet` mean the
/// field must be left empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Need {
    pub field: Field,
    pub value: Value,
}

impl Need {
    fn new(field: Field, value: Value) -> Self {
        Need { field, value }
    }

    /// The same field and value (names compared case-insensitively).
    pub fn same(&self, other: &Need) -> bool {
        self.field == other.field && same_value(&self.value, &other.value)
    }

    /// The field is to be left empty (`unassigned`, `none`).
    pub fn is_empty_value(&self) -> bool {
        matches!(self.value, Value::NoneSet | Value::Unassigned)
    }

    /// The need in words: "assigned to you", "label bug", "no milestone".
    pub fn describe(&self) -> String {
        match (&self.value, self.field) {
            (Value::Me, Field::Assignee) => "assigned to you".into(),
            (Value::Unassigned, _) => "unassigned".into(),
            (Value::NoneSet, f) => format!("no {f}"),
            (v, f) => format!("{f} {v}"),
        }
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Name(x), Value::Name(y)) => x.trim().eq_ignore_ascii_case(y.trim()),
        _ => a == b,
    }
}

/// An open either/or: exactly one option must be picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub options: Vec<Creation>,
}

/// Why a rule can't hold a new issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Blocker {
    /// The rule is turned off.
    Disabled,
    /// An exclude rule holds nothing.
    Exclude,
    /// A name the rule needs doesn't resolve.
    Broken { reference: BrokenRef },
    /// The rule needs an author other than the connected account (or none).
    AuthorNotMe { value: Value },
    /// The rule needs a team this project doesn't read.
    TeamOutOfScope { name: String },
    /// The rule asks for two things one issue can't have.
    Contradiction { field: Option<Field>, detail: String },
    /// A list or group that matches nothing (`any: []`, a priority range
    /// with no priority in it).
    MatchesNothing { field: Option<Field> },
}

impl Blocker {
    /// The blocker in words, for `issue add`'s refusal and New Issue.
    pub fn describe(&self) -> String {
        match self {
            Blocker::Disabled => "it is turned off".into(),
            Blocker::Exclude => "it is an exclude rule".into(),
            Blocker::Broken { reference } => format!("it {}", reference.describe()),
            Blocker::AuthorNotMe { value: Value::Me } => {
                "it needs an author other than you".into()
            }
            Blocker::AuthorNotMe { value } => format!("it needs author `{value}`"),
            Blocker::TeamOutOfScope { name } => {
                format!("it needs team `{name}`, which this project doesn't read")
            }
            Blocker::Contradiction { detail, .. } => format!("it asks for {detail}"),
            Blocker::MatchesNothing { field: Some(f) } => format!("its `{f}` condition matches nothing"),
            Blocker::MatchesNothing { field: None } => "an empty `any:` group matches nothing".into(),
        }
    }
}

/// What a new issue must have to match a rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Creation {
    /// Values to set.
    pub set: Vec<Need>,
    /// Fields that need some value; any will do (`milestone: any`).
    pub open: Vec<Field>,
    /// Values the issue must not get.
    pub avoid: Vec<Need>,
    /// Either/or choices still open; New Issue can't save until each is
    /// picked.
    pub choices: Vec<Choice>,
    /// Why the rule can't hold a new issue; empty when it can.
    pub blockers: Vec<Blocker>,
}

impl Creation {
    /// The rule can hold a new issue.
    pub fn is_creatable(&self) -> bool {
        self.blockers.is_empty()
    }

    /// Nothing is required: any new issue matches.
    pub fn is_trivial(&self) -> bool {
        self.set.is_empty()
            && self.open.is_empty()
            && self.avoid.is_empty()
            && self.choices.is_empty()
            && self.blockers.is_empty()
    }

    /// Whether the rule says anything about `field` (if not, the backend's
    /// default applies, e.g. assigning the viewer).
    pub fn constrains(&self, field: Field) -> bool {
        self.set.iter().chain(&self.avoid).any(|n| n.field == field)
            || self.open.contains(&field)
            || self.choices.iter().any(|c| c.options.iter().any(|o| o.constrains(field)))
    }

    /// "assigned to you · project Shelbi or Desktop" (Settings' "New issues
    /// get:" line).
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self.set.iter().map(Need::describe).collect();
        parts.extend(self.open.iter().map(|f| format!("any {f}")));
        parts.extend(self.choices.iter().map(|c| {
            c.options.iter().map(Creation::summary).collect::<Vec<_>>().join(" or ")
        }));
        parts.extend(self.avoid.iter().map(|n| format!("not {}", n.describe())));
        parts.join(" · ")
    }

    /// Every way to settle this creation's either/or choices: one creation
    /// per combination of options, each with no choices left and the options
    /// that clash with the rest pruned. A creation with no choices is its own
    /// only alternative; one with blockers has none.
    pub fn alternatives(&self, backend: IssueTrackerBackend) -> Vec<Creation> {
        let res = Resolution::default();
        Ctx { res: &res, backend }.alternatives(self.clone())
    }

    fn blocked(blocker: Blocker) -> Self {
        Creation { blockers: vec![blocker], ..Creation::default() }
    }

    fn set(need: Need) -> Self {
        Creation { set: vec![need], ..Creation::default() }
    }

    fn avoid(need: Need) -> Self {
        Creation { avoid: vec![need], ..Creation::default() }
    }

    fn open(field: Field) -> Self {
        Creation { open: vec![field], ..Creation::default() }
    }
}

struct Ctx<'a> {
    res: &'a Resolution,
    backend: IssueTrackerBackend,
}

/// What a new issue on `backend` must have to match `rule`.
pub fn derive_creation(rule: &BoardRule, res: &Resolution, backend: IssueTrackerBackend) -> Creation {
    if !rule.enabled {
        return Creation::blocked(Blocker::Disabled);
    }
    if rule.exclude {
        return Creation::blocked(Blocker::Exclude);
    }
    Ctx { res, backend }.condition(&rule.matcher)
}

/// Which rule a new issue is created under by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreationRule<'a> {
    /// No enabled include rules: any new issue in scope is on the board.
    Unconstrained,
    /// The first enabled include rule that can hold a new issue, with what it
    /// needs.
    Rule(&'a BoardRule, Creation),
    /// No enabled include rule can; each with its blockers, in order.
    Blocked(Vec<(String, Vec<Blocker>)>),
}

/// The rule new issues are created under by default (plan §3.2): the first
/// enabled include rule that is creatable.
pub fn creation_rule<'a>(
    rules: &'a [BoardRule],
    res: &Resolution,
    backend: IssueTrackerBackend,
) -> CreationRule<'a> {
    let mut blocked = Vec::new();
    for rule in rules.iter().filter(|r| r.is_active_include()) {
        let creation = derive_creation(rule, res, backend);
        if creation.is_creatable() {
            return CreationRule::Rule(rule, creation);
        }
        blocked.push((rule.name.clone(), creation.blockers));
    }
    if blocked.is_empty() {
        CreationRule::Unconstrained
    } else {
        CreationRule::Blocked(blocked)
    }
}

impl Ctx<'_> {
    fn condition(&self, c: &Condition) -> Creation {
        match c {
            Condition::Fields(fields) => self.all(fields.iter().map(|fc| self.field(fc))),
            Condition::All(items) => self.all(items.iter().map(|i| self.condition(i))),
            Condition::Any(items) => {
                if items.is_empty() {
                    return Creation::blocked(Blocker::MatchesNothing { field: None });
                }
                self.one_of(items.iter().map(|i| self.condition(i)).collect(), None)
            }
        }
    }

    fn field(&self, fc: &FieldCondition) -> Creation {
        let field = fc.field;
        let mut parts = Vec::new();
        if let Some(values) = &fc.any {
            let options = values.iter().map(|v| self.need(field, v)).collect();
            parts.push(self.one_of(options, Some(field)));
        }
        for v in fc.all.iter().flatten() {
            parts.push(self.need(field, v));
        }
        for v in fc.none.iter().flatten() {
            parts.push(self.keep_off(field, v));
        }
        if fc.at_least.is_some() || fc.at_most.is_some() {
            let options = Priority::ALL
                .into_iter()
                .filter(|p| {
                    fc.at_least.is_none_or(|lo| p.at_least(lo)) && fc.at_most.is_none_or(|hi| hi.at_least(*p))
                })
                .map(|p| Creation::set(Need::new(field, Value::Priority(p))))
                .collect();
            parts.push(self.one_of(options, Some(field)));
        }
        self.all(parts.into_iter())
    }

    /// What `field` = `v` takes from the creator.
    fn need(&self, field: Field, v: &Value) -> Creation {
        let res = self.res;
        if let Some(broken) = self.broken(field, v) {
            return Creation::blocked(Blocker::Broken { reference: broken });
        }
        if field == Field::Author {
            // The creator is the author: only "me" (or a name that is me) can
            // hold, and the issue always has one.
            return match v {
                Value::Me | Value::AnySet => Creation::default(),
                Value::Name(n) if self.is_me(field, n) => Creation::default(),
                other => Creation::blocked(Blocker::AuthorNotMe { value: other.clone() }),
            };
        }
        if let (Field::Team, Value::Name(n), Some(scope)) = (field, v, &res.scope_team) {
            if !res.ids(field, n).is_some_and(|ids| ids.contains(scope)) {
                return Creation::blocked(Blocker::TeamOutOfScope { name: n.clone() });
            }
        }
        match v {
            Value::Anyone | Value::AnySet => Creation::open(field),
            other => Creation::set(Need::new(field, other.clone())),
        }
    }

    /// What `field` != `v` takes from the creator.
    fn keep_off(&self, field: Field, v: &Value) -> Creation {
        if field == Field::Author {
            return match v {
                Value::Me => Creation::blocked(Blocker::AuthorNotMe { value: Value::Me }),
                Value::Name(n) if self.is_me(field, n) => {
                    Creation::blocked(Blocker::AuthorNotMe { value: Value::Me })
                }
                Value::NoneSet => Creation::default(),
                Value::AnySet => Creation::blocked(Blocker::AuthorNotMe { value: Value::NoneSet }),
                _ => Creation::default(),
            };
        }
        match v {
            // A name that doesn't resolve is never added, so avoiding it is free.
            Value::Name(_) | Value::Me if self.broken(field, v).is_some() => Creation::default(),
            Value::NoneSet | Value::Unassigned => Creation::open(field),
            Value::AnySet => Creation::set(Need::new(field, Value::NoneSet)),
            Value::Anyone => Creation::set(Need::new(field, Value::Unassigned)),
            other => Creation::avoid(Need::new(field, other.clone())),
        }
    }

    fn is_me(&self, field: Field, name: &str) -> bool {
        match (&self.res.me, self.res.ids(field, name)) {
            (Some(me), Some(ids)) => ids.contains(me),
            _ => false,
        }
    }

    fn broken(&self, field: Field, v: &Value) -> Option<BrokenRef> {
        match v {
            Value::Me if self.res.me.is_none() => Some(BrokenRef {
                field,
                name: "me".into(),
                problem: BrokenProblem::NoAccount,
            }),
            Value::Name(n) => match self.res.lookup(field, n) {
                None => Some(BrokenRef { field, name: n.clone(), problem: BrokenProblem::Unknown }),
                Some(Lookup::Ambiguous(ids)) => Some(BrokenRef {
                    field,
                    name: n.clone(),
                    problem: BrokenProblem::Ambiguous(ids.clone()),
                }),
                Some(Lookup::NeedsScope(scope)) => Some(BrokenRef {
                    field,
                    name: n.clone(),
                    problem: BrokenProblem::NeedsScope(scope.clone()),
                }),
                Some(Lookup::Found(_)) => None,
            },
            _ => None,
        }
    }

    fn alternatives(&self, c: Creation) -> Vec<Creation> {
        if !c.is_creatable() {
            return Vec::new();
        }
        if c.choices.is_empty() {
            return vec![c];
        }
        let mut rest = c;
        let first = rest.choices.remove(0);
        let mut out: Vec<Creation> = Vec::new();
        for option in first.options {
            let joined = Creation {
                set: rest.set.iter().chain(&option.set).cloned().collect(),
                open: rest.open.iter().chain(&option.open).cloned().collect(),
                avoid: rest.avoid.iter().chain(&option.avoid).cloned().collect(),
                choices: rest.choices.iter().chain(&option.choices).cloned().collect(),
                blockers: option.blockers,
            };
            for alt in self.alternatives(self.normalize(joined)) {
                if !out.contains(&alt) {
                    out.push(alt);
                }
            }
        }
        out
    }

    /// Every part at once.
    fn all(&self, parts: impl Iterator<Item = Creation>) -> Creation {
        let mut out = Creation::default();
        for part in parts {
            out.set.extend(part.set);
            out.open.extend(part.open);
            out.avoid.extend(part.avoid);
            out.choices.extend(part.choices);
            out.blockers.extend(part.blockers);
        }
        self.normalize(out)
    }

    /// Exactly one of `options`: the options that can hold become a choice
    /// (none: blocked; one: taken; any that needs nothing: nothing needed).
    fn one_of(&self, options: Vec<Creation>, field: Option<Field>) -> Creation {
        if options.is_empty() {
            return Creation::blocked(Blocker::MatchesNothing { field });
        }
        let (viable, blocked): (Vec<_>, Vec<_>) = options.into_iter().partition(Creation::is_creatable);
        if viable.is_empty() {
            let mut blockers = Vec::new();
            for b in blocked.into_iter().flat_map(|o| o.blockers) {
                if !blockers.contains(&b) {
                    blockers.push(b);
                }
            }
            return Creation { blockers, ..Creation::default() };
        }
        if viable.iter().any(Creation::is_trivial) {
            return Creation::default();
        }
        let mut unique: Vec<Creation> = Vec::new();
        for o in viable {
            if !unique.contains(&o) {
                unique.push(o);
            }
        }
        if unique.len() == 1 {
            return unique.remove(0);
        }
        Creation { choices: vec![Choice { options: unique }], ..Creation::default() }
    }

    /// Dedupe, find contradictions, and prune choice options that can't sit
    /// beside the rest.
    fn normalize(&self, mut c: Creation) -> Creation {
        dedupe_by(&mut c.set, Need::same);
        dedupe_by(&mut c.avoid, Need::same);
        dedupe_by(&mut c.open, |a, b| a == b);
        let mut blockers = std::mem::take(&mut c.blockers);
        for (i, need) in c.set.iter().enumerate() {
            if c.avoid.iter().any(|a| a.same(need)) {
                blockers.push(Blocker::Contradiction {
                    field: Some(need.field),
                    detail: format!("{} and not {}", need.describe(), need.describe()),
                });
            }
            for other in &c.set[i + 1..] {
                if other.field != need.field {
                    continue;
                }
                let clash = need.is_empty_value() != other.is_empty_value()
                    || (!need.is_empty_value() && !need.field.multi_valued(self.backend));
                if clash {
                    blockers.push(Blocker::Contradiction {
                        field: Some(need.field),
                        detail: format!("{} and {}", need.describe(), other.describe()),
                    });
                }
            }
            if need.is_empty_value() && c.open.contains(&need.field) {
                blockers.push(Blocker::Contradiction {
                    field: Some(need.field),
                    detail: format!("{} and any {}", need.describe(), need.field),
                });
            }
        }
        if !blockers.is_empty() {
            dedupe_by(&mut blockers, |a, b| a == b);
            return Creation { blockers, ..c };
        }
        let choices = std::mem::take(&mut c.choices);
        let mut base = c;
        for choice in choices {
            let options: Vec<Creation> = choice
                .options
                .into_iter()
                .filter(|o| {
                    let joined = Creation {
                        set: base.set.iter().chain(&o.set).cloned().collect(),
                        open: base.open.iter().chain(&o.open).cloned().collect(),
                        avoid: base.avoid.iter().chain(&o.avoid).cloned().collect(),
                        choices: o.choices.clone(),
                        blockers: o.blockers.clone(),
                    };
                    self.normalize(joined).is_creatable()
                })
                .collect();
            let picked = self.one_of(options, None);
            if !picked.is_creatable() {
                // Every option clashes with the rest of the rule.
                let detail = "a choice whose every option clashes with the rest of the rule".to_string();
                return Creation::blocked(Blocker::Contradiction { field: None, detail });
            }
            base = Creation {
                set: base.set.into_iter().chain(picked.set).collect(),
                open: base.open.into_iter().chain(picked.open).collect(),
                avoid: base.avoid.into_iter().chain(picked.avoid).collect(),
                choices: base.choices.into_iter().chain(picked.choices).collect(),
                blockers: Vec::new(),
            };
            dedupe_by(&mut base.set, Need::same);
            dedupe_by(&mut base.avoid, Need::same);
            dedupe_by(&mut base.open, |a, b| a == b);
        }
        base
    }
}

fn dedupe_by<T>(items: &mut Vec<T>, same: impl Fn(&T, &T) -> bool) {
    let mut i = 0;
    while i < items.len() {
        if items[..i].iter().any(|earlier| same(earlier, &items[i])) {
            items.remove(i);
        } else {
            i += 1;
        }
    }
}
