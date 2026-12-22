//! Editing a project's rule list (plan §4.5): the operations behind
//! `shelbi tracker rules add|mv|on|off|cp|rm|rename|edit`, kept free of any
//! file or tracker so Settings can share them.
//!
//! Every operation takes the list as loaded and returns the list to write, or
//! a message saying why it can't (an unknown rule, a name already taken). Rule
//! names are matched case-insensitively, as `rules.name-duplicate` compares
//! them. [`RuleFlags`] builds a rule's condition from command-line style
//! flags, and [`describe_condition`] says a condition in words.

use super::serde_impl::parse_value;
use super::{BoardRule, Condition, Field, FieldCondition, Priority, Value};

/// Where a rule goes in the list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RulePosition {
    First,
    /// The end of the list (where `add` puts a rule by default).
    #[default]
    Last,
    /// Just before the rule with this name.
    Before(String),
    /// Just after the rule with this name.
    After(String),
}

/// The index of the rule named `name` (case-insensitive), or a message naming
/// the rules there are (and the closest one, when it looks like a typo).
pub fn find_rule(rules: &[BoardRule], name: &str) -> Result<usize, String> {
    let wanted = name.trim();
    if let Some(i) = rules.iter().position(|r| r.name.trim().eq_ignore_ascii_case(wanted)) {
        return Ok(i);
    }
    if rules.is_empty() {
        return Err(format!("no rule named `{wanted}`: this project has no board rules"));
    }
    let names: Vec<&str> = rules.iter().map(|r| r.name.trim()).collect();
    let mut msg = format!("no rule named `{wanted}`");
    if let Some(close) = closest(wanted, names.iter().copied()) {
        msg.push_str(&format!(". Did you mean `{close}`?"));
    } else {
        msg.push_str(&format!(" (the rules are: {})", names.join(", ")));
    }
    Err(msg)
}

/// The candidate closest to `wanted` by edit distance, when it is close
/// enough to be a typo (at most a third of its length, and at least one).
pub fn closest<'a>(wanted: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let w = wanted.trim().to_lowercase();
    let limit = (w.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .map(|c| (edit_distance(&w, &c.trim().to_lowercase()), c))
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

fn check_new_name(rules: &[BoardRule], name: &str, except: Option<usize>) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a rule needs a name".into());
    }
    if let Some(i) = rules.iter().position(|r| r.name.trim().eq_ignore_ascii_case(name)) {
        if Some(i) != except {
            return Err(format!(
                "there is already a rule named `{}`; rule names must be unique (case doesn't count)",
                rules[i].name.trim()
            ));
        }
    }
    Ok(name.to_string())
}

/// The index `pos` puts a rule at in `rules` (the list without that rule).
fn insertion_index(rules: &[BoardRule], pos: &RulePosition) -> Result<usize, String> {
    Ok(match pos {
        RulePosition::First => 0,
        RulePosition::Last => rules.len(),
        RulePosition::Before(r) => find_rule(rules, r)?,
        RulePosition::After(r) => find_rule(rules, r)? + 1,
    })
}

/// `rules` with `rule` added at `pos`. Its name must be new.
pub fn add_rule(rules: &[BoardRule], mut rule: BoardRule, pos: &RulePosition) -> Result<Vec<BoardRule>, String> {
    rule.name = check_new_name(rules, &rule.name, None)?;
    let mut out = rules.to_vec();
    let at = insertion_index(&out, pos)?;
    out.insert(at, rule);
    Ok(out)
}

/// `rules` with the rule `name` moved to `pos` (relative to the other rules).
pub fn move_rule(rules: &[BoardRule], name: &str, pos: &RulePosition) -> Result<Vec<BoardRule>, String> {
    let from = find_rule(rules, name)?;
    let mut out = rules.to_vec();
    let rule = out.remove(from);
    if let RulePosition::Before(r) | RulePosition::After(r) = pos {
        if r.trim().eq_ignore_ascii_case(rule.name.trim()) {
            return Err(format!("can't move `{}` relative to itself", rule.name.trim()));
        }
    }
    let at = insertion_index(&out, pos)?;
    out.insert(at, rule);
    Ok(out)
}

/// `rules` with the rule `name` turned on or off.
pub fn set_rule_enabled(rules: &[BoardRule], name: &str, enabled: bool) -> Result<Vec<BoardRule>, String> {
    let i = find_rule(rules, name)?;
    let mut out = rules.to_vec();
    out[i].enabled = enabled;
    Ok(out)
}

/// `rules` with a copy of the rule `name`, called `new_name`, just after it.
pub fn copy_rule(rules: &[BoardRule], name: &str, new_name: &str) -> Result<Vec<BoardRule>, String> {
    let i = find_rule(rules, name)?;
    let new_name = check_new_name(rules, new_name, None)?;
    let mut out = rules.to_vec();
    let copy = BoardRule { name: new_name, ..out[i].clone() };
    out.insert(i + 1, copy);
    Ok(out)
}

/// `rules` without the rule `name`.
pub fn remove_rule(rules: &[BoardRule], name: &str) -> Result<Vec<BoardRule>, String> {
    let i = find_rule(rules, name)?;
    let mut out = rules.to_vec();
    out.remove(i);
    Ok(out)
}

/// `rules` with the rule `name` called `new_name`. Changing only the case of
/// a name is allowed.
pub fn rename_rule(rules: &[BoardRule], name: &str, new_name: &str) -> Result<Vec<BoardRule>, String> {
    let i = find_rule(rules, name)?;
    let new_name = check_new_name(rules, new_name, Some(i))?;
    let mut out = rules.to_vec();
    out[i].name = new_name;
    Ok(out)
}

/// `rules` with the rule `name` replaced by `rule` (an edit), in place. The
/// edit may rename it, to a name no other rule has.
pub fn replace_rule(rules: &[BoardRule], name: &str, mut rule: BoardRule) -> Result<Vec<BoardRule>, String> {
    let i = find_rule(rules, name)?;
    rule.name = check_new_name(rules, &rule.name, Some(i))?;
    let mut out = rules.to_vec();
    out[i] = rule;
    Ok(out)
}

/// Which key of a field condition a flag sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagKind {
    /// `--label X` (repeatable): has / is any of.
    Any,
    /// `--all-labels X,Y`: has all of.
    All,
    /// `--no-label X` (repeatable): has none of / is not.
    None,
    /// `--priority-at-least P`.
    AtLeast,
    /// `--priority-at-most P`.
    AtMost,
}

/// A rule's condition built from command-line flags (plan §4.5): each flag
/// adds values to one key of one field. The parts are ANDed into one map
/// (`{ label: { any: [bug], none: [wontfix] }, assignee: me }`), or with
/// [`any`](Self::any) ORed, one branch per flag.
#[derive(Debug, Clone, Default)]
pub struct RuleFlags {
    /// Match when any part matches (`--any`), instead of all of them.
    pub any: bool,
    parts: Vec<(Field, FlagKind, Vec<String>)>,
}

impl RuleFlags {
    pub fn new(any: bool) -> Self {
        RuleFlags { any, parts: Vec::new() }
    }

    /// Add `values` (each one value, as typed) under `kind` for `field`.
    /// Empty lists are skipped.
    pub fn push(&mut self, field: Field, kind: FlagKind, values: impl IntoIterator<Item = impl Into<String>>) {
        let values: Vec<String> = values.into_iter().map(Into::into).collect();
        if values.is_empty() {
            return;
        }
        match self.parts.iter_mut().find(|(f, k, _)| *f == field && *k == kind) {
            Some((_, _, vs)) => vs.extend(values),
            None => self.parts.push((field, kind, values)),
        }
    }

    /// Whether no flag set a condition.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The condition, or the first value that doesn't read for its field.
    pub fn condition(&self) -> Result<Condition, String> {
        let mut fields: Vec<FieldCondition> = Vec::new();
        let mut branches: Vec<Condition> = Vec::new();
        for (field, kind, texts) in &self.parts {
            let mut fc = FieldCondition::empty(*field);
            apply_flag(&mut fc, *kind, texts)?;
            if self.any {
                branches.push(Condition::field(fc));
                continue;
            }
            match fields.iter_mut().find(|f| f.field == *field) {
                Some(existing) => apply_flag(existing, *kind, texts)?,
                None => fields.push(fc),
            }
        }
        Ok(if self.any && branches.len() > 1 {
            Condition::Any(branches)
        } else if self.any {
            branches.pop().unwrap_or_default()
        } else {
            Condition::Fields(fields)
        })
    }
}

fn apply_flag(fc: &mut FieldCondition, kind: FlagKind, texts: &[String]) -> Result<(), String> {
    let field = fc.field;
    let parse = |explicit: bool| -> Result<Vec<Value>, String> {
        let mut out: Vec<Value> = Vec::new();
        for t in texts {
            let v = parse_value(field, &yaml_serde::Value::String(t.clone()), explicit)?;
            if !out.contains(&v) {
                out.push(v);
            }
        }
        Ok(out)
    };
    let extend = |slot: &mut Option<Vec<Value>>, values: Vec<Value>| {
        let list = slot.get_or_insert_with(Vec::new);
        for v in values {
            if !list.contains(&v) {
                list.push(v);
            }
        }
    };
    let priority = |texts: &[String]| -> Result<Priority, String> {
        let [t] = texts else {
            return Err("a priority bound takes one priority".into());
        };
        Priority::from_word(t.trim())
            .ok_or_else(|| format!("`priority` is urgent, high, medium or low, not `{}`", t.trim()))
    };
    match kind {
        // A positive flag reads like a scalar in a rule (`--assignee
        // unassigned` is the word); `--all-labels` / `--no-*` values sit in an
        // explicit list, where every value but `me` is a name (plan §1.2).
        FlagKind::Any => extend(&mut fc.any, parse(false)?),
        FlagKind::All => extend(&mut fc.all, parse(true)?),
        FlagKind::None => extend(&mut fc.none, parse(true)?),
        FlagKind::AtLeast if field == Field::Priority => fc.at_least = Some(priority(texts)?),
        FlagKind::AtMost if field == Field::Priority => fc.at_most = Some(priority(texts)?),
        FlagKind::AtLeast | FlagKind::AtMost => {
            return Err(format!("`{field}` has no order; only `priority` takes a bound"))
        }
    }
    Ok(())
}

/// A condition in words, for `rules list` and `rules show`: "assignee is me
/// and label has none of wontfix", "(label has bug or assignee is me)".
/// The empty map is "every issue".
pub fn describe_condition(c: &Condition) -> String {
    if c.is_empty_map() {
        return "every issue".into();
    }
    describe(c, true)
}

fn describe(c: &Condition, top: bool) -> String {
    let join = |items: &[Condition], word: &str| {
        let parts: Vec<String> = items.iter().map(|i| describe(i, false)).collect();
        let text = parts.join(&format!(" {word} "));
        if top || parts.len() < 2 {
            text
        } else {
            format!("({text})")
        }
    };
    match c {
        Condition::All(items) if items.is_empty() => "every issue (an empty `all:` group)".into(),
        Condition::Any(items) if items.is_empty() => "nothing (an empty `any:` group)".into(),
        Condition::All(items) => join(items, "and"),
        Condition::Any(items) => join(items, "or"),
        Condition::Fields(fields) => {
            let parts: Vec<String> = fields.iter().flat_map(describe_field).collect();
            match parts.len() {
                0 => "every issue".into(),
                1 => parts.into_iter().next().unwrap_or_default(),
                _ if top => parts.join(" and "),
                _ => format!("({})", parts.join(" and ")),
            }
        }
    }
}

/// One field condition in words, one phrase per key.
pub fn describe_field(fc: &FieldCondition) -> Vec<String> {
    use super::eval::{CheckKind, CheckTrace};
    let mut out = Vec::new();
    let mut push = |kind: CheckKind, values: Vec<Value>| {
        let check = CheckTrace { kind, values, matched: false, held: Vec::new() };
        out.push(check.describe(fc.field));
    };
    if let Some(vs) = &fc.any {
        push(CheckKind::Any, vs.clone());
    }
    if let Some(vs) = &fc.all {
        push(CheckKind::All, vs.clone());
    }
    if let Some(vs) = &fc.none {
        push(CheckKind::None, vs.clone());
    }
    if let Some(p) = fc.at_least {
        push(CheckKind::AtLeast, vec![Value::Priority(p)]);
    }
    if let Some(p) = fc.at_most {
        push(CheckKind::AtMost, vec![Value::Priority(p)]);
    }
    out
}

/// The kind of rule in a word: "include", "exclude", with "(off)" when off.
pub fn rule_kind(rule: &BoardRule) -> String {
    let kind = if rule.exclude { "exclude" } else { "include" };
    if rule.enabled {
        kind.into()
    } else {
        format!("{kind} (off)")
    }
}

/// A rule's attributes in words ("workflow bugfix · review before start"),
/// or `None` when it sets none.
pub fn describe_attrs(rule: &BoardRule) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(w) = &rule.workflow {
        parts.push(format!("workflow {w}"));
    }
    match rule.agent_rules.require_review {
        Some(true) => parts.push("review before an agent starts".into()),
        Some(false) => parts.push("agents may start without review".into()),
        None => {}
    }
    match rule.agent_rules.assigned_only {
        Some(true) => parts.push("agents take only issues assigned to you".into()),
        Some(false) => parts.push("agents may take unassigned issues".into()),
        None => {}
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}
