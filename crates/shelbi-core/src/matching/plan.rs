//! Planning a new tracker issue against the board rules (plan §3.2 and the
//! user's U7): which rule it is created under, every field it gets, and,
//! when no rule would show it, a refusal that says what is missing and how
//! to fix it.
//!
//! [`plan_new_issue`] is the one entry point, used by `shelbi issue add`,
//! `shelbi issue track` and the board's New task dialog (all through the
//! daemon). It never guesses an either/or: a rule that needs "project A or
//! B" refuses until one is picked. [`new_issue_options`] is what the dialog
//! reads to prefill and to offer those picks.
//!
//! How the rule is chosen:
//!
//! 1. `rule` named (`--rule`, the dialog's rule picker): that rule, which
//!    must be an enabled include rule that can hold a new issue.
//! 2. Otherwise, when what was asked for already puts the issue on the board
//!    (the picks plus the backend's default of assigning the creator), it is
//!    created as asked, under the first rule it matches.
//! 3. Otherwise the first creatable include rule the picks don't contradict
//!    completes it; it refuses when that rule still needs a choice.
//!
//! Every plan is checked by evaluating the issue it describes against the
//! whole rule list, so an exclude rule refuses it too.

use serde::{Deserialize, Serialize};

use super::{
    derive_creation, evaluate, serde_impl::parse_value, Blocker, BoardRule, CycleFact, CycleRef,
    FactRef, Field, IssueFacts, Need, Resolution, Value,
};
use crate::model::IssueTrackerBackend;

/// A field value asked for: `--label bug`, `--assignee me`, a dialog pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub field: Field,
    pub value: Value,
}

impl Pick {
    /// Read `text` as a value for `field` the way a scalar in a rule reads
    /// (`me`, `unassigned`, `none` are words).
    pub fn parse(field: Field, text: &str) -> Result<Pick, String> {
        let value = parse_value(field, &yaml_serde::Value::String(text.to_string()), false)?;
        Ok(Pick { field, value })
    }

    /// Read a `(field key, value)` pair from the wire.
    pub fn parse_keyed(field: &str, text: &str) -> Result<Pick, String> {
        let f = Field::from_key(field).ok_or_else(|| format!("`{field}` isn't a field a board rule knows"))?;
        Pick::parse(f, text)
    }

    fn need(&self) -> Need {
        Need { field: self.field, value: self.value.clone() }
    }
}

/// A pick as text, for the wire (the dialog sends the options it offers back
/// as these).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickText {
    pub field: Field,
    pub value: String,
}

impl From<&Need> for PickText {
    fn from(n: &Need) -> Self {
        PickText { field: n.field, value: n.value.label() }
    }
}

/// What a create asks for.
#[derive(Debug, Clone, Copy)]
pub struct NewIssueAsk<'a> {
    /// The rule to create under, by name (case-insensitive).
    pub rule: Option<&'a str>,
    /// Field values asked for.
    pub picks: &'a [Pick],
    /// The status the issue starts in (its column id).
    pub status: &'a str,
}

/// How a new issue will be created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIssuePlan {
    /// The rule it is created under; `None` when the project has no enabled
    /// include rules (everything in scope is on the board).
    pub rule: Option<String>,
    /// Every value to set on the tracker (never a status: the column is the
    /// status). `assignee: me` stands for the connected account;
    /// `assignee: unassigned` means none.
    pub set: Vec<Need>,
    /// The values the rule added beyond what was asked for, for the line
    /// that says so.
    pub added: Vec<Need>,
}

impl NewIssuePlan {
    /// The names set for `field` (labels, users, projects, ...).
    pub fn names(&self, field: Field) -> Vec<String> {
        self.set
            .iter()
            .filter(|n| n.field == field)
            .filter_map(|n| match &n.value {
                Value::Name(name) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether the connected account is to be assigned.
    pub fn assigns_me(&self) -> bool {
        self.set.iter().any(|n| n.field == Field::Assignee && n.value == Value::Me)
    }

    /// The line naming the rule and what it added: `Under board rule "My
    /// work": added label bug.` `None` with no rule.
    pub fn note(&self) -> Option<String> {
        let rule = self.rule.as_ref()?;
        // Names set read as "added label bug and label from-support"; the
        // rest as what the issue was left as.
        let mut names: Vec<String> = Vec::new();
        let mut kept: Vec<String> = Vec::new();
        for need in &self.added {
            match (&need.value, need.field) {
                (Value::Me, Field::Assignee) => kept.push("assigned it to you".into()),
                (Value::Unassigned, _) => kept.push("left it unassigned".into()),
                (Value::NoneSet, f) => kept.push(format!("left it without a {f}")),
                _ => names.push(need.describe()),
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if !names.is_empty() {
            parts.push(format!("added {}", and_list(&names)));
        }
        parts.extend(kept);
        Some(if parts.is_empty() {
            format!("On the board through rule \u{201c}{rule}\u{201d}.")
        } else {
            format!("On the board through rule \u{201c}{rule}\u{201d}, which {}.", and_list(&parts))
        })
    }
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Where a refusal is shown: the CLI names flags, the app names fields to
/// pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintStyle {
    Cli,
    App,
}

/// Why one rule can't take the new issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The rule can't hold a new issue at all.
    Blocked(Vec<Blocker>),
    /// A value asked for clashes with the rule: it keeps it off, or needs
    /// something else in a field that holds one value.
    Conflict { asked: Need, needs: Option<Need> },
    /// The rule needs one of these (each a set of values).
    NeedsChoice(Vec<Vec<Need>>),
    /// The rule needs some value in this field.
    NeedsValue(Field),
    /// The rule needs the issue to start in one of these statuses.
    NeedsStatus(Vec<String>),
    /// The issue would match these exclude rules.
    Excluded(Vec<String>),
    /// The issue wouldn't match (a rule this planner can't satisfy).
    NotMatched,
}

/// A refused create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateRefusal {
    /// `--rule` named no rule.
    UnknownRule { name: String, rules: Vec<String> },
    /// `--rule` named a rule that is off or an exclude rule.
    NotInclude { name: String, exclude: bool, rules: Vec<String> },
    /// The rule new issues go under (named, or the default) can't take it.
    Rule { rule: String, named: bool, problem: Problem, others: Vec<String> },
    /// No enabled include rule can take it; each with why.
    NoRule(Vec<(String, Problem)>),
    /// The project has no include rules and an exclude rule hides it.
    Excluded(Vec<String>),
}

impl CreateRefusal {
    /// The refusal in words, with how to fix it.
    pub fn message(&self, style: HintStyle) -> String {
        const LEAD: &str = "No board rule would show this issue, so it wasn\u{2019}t created";
        match self {
            CreateRefusal::UnknownRule { name, rules } => {
                format!("There\u{2019}s no board rule named \u{201c}{name}\u{201d}. {}", rule_list(rules, style))
            }
            CreateRefusal::NotInclude { name, exclude, rules } => {
                let what = if *exclude {
                    "is an exclude rule, which hides issues"
                } else {
                    "is turned off"
                };
                format!("Board rule \u{201c}{name}\u{201d} {what}, so it can\u{2019}t hold a new issue. {}", rule_list(rules, style))
            }
            CreateRefusal::Rule { rule, named, problem, others } => {
                let whose = if *named {
                    format!("board rule \u{201c}{rule}\u{201d}")
                } else {
                    format!("the board rule new issues go under, \u{201c}{rule}\u{201d}")
                };
                let mut out = format!("{LEAD}: {whose} {}", problem.describe());
                if let Some(fix) = problem.fix(style) {
                    out.push_str(&format!(". {fix}"));
                }
                out.push('.');
                if !others.is_empty() {
                    let names = quoted(others);
                    out.push_str(&match style {
                        HintStyle::Cli => format!(" Or create under another rule with `--rule <name>`: {names}."),
                        HintStyle::App => format!(" Or pick another rule: {names}."),
                    });
                }
                out
            }
            CreateRefusal::NoRule(problems) => {
                let mut out = format!("{LEAD}:");
                for (rule, problem) in problems {
                    out.push_str(&format!("\n  \u{2022} \u{201c}{rule}\u{201d} {}", problem.describe()));
                    if let Some(fix) = problem.fix(style) {
                        out.push_str(&format!(". {fix}"));
                    }
                }
                out.push_str(match style {
                    HintStyle::Cli => {
                        "\nCreate under one with `--rule <name>`: Shelbi adds what it requires."
                    }
                    HintStyle::App => "\nPick a rule, or change the board rules in Settings \u{25b8} Issues.",
                });
                out
            }
            CreateRefusal::Excluded(rules) => format!(
                "{LEAD}: the exclude rule {} would hide it. Leave off what it hides{}.",
                quoted(rules),
                match style {
                    HintStyle::Cli => " (`shelbi issue why` explains a rule)",
                    HintStyle::App => "",
                }
            ),
        }
    }
}

fn quoted(names: &[String]) -> String {
    names.iter().map(|n| format!("\u{201c}{n}\u{201d}")).collect::<Vec<_>>().join(", ")
}

fn rule_list(rules: &[String], style: HintStyle) -> String {
    if rules.is_empty() {
        return "This project has no rules that can hold a new issue.".into();
    }
    match style {
        HintStyle::Cli => format!("Pass `--rule` one of: {}.", quoted(rules)),
        HintStyle::App => format!("Pick one of: {}.", quoted(rules)),
    }
}

/// The `shelbi issue add` / `issue track` flag that sets `field`.
pub fn field_flag(field: Field) -> Option<&'static str> {
    Some(match field {
        Field::Label => "--label",
        Field::Assignee => "--assignee",
        Field::Project => "--tracker-project",
        Field::Milestone => "--milestone",
        Field::Type => "--type",
        Field::Status => "--status",
        Field::Author | Field::Team | Field::Priority | Field::Cycle => return None,
    })
}

/// `--label bug`, `--label "needs triage"`, or `label bug` for a field with
/// no flag.
fn flag_text(n: &Need) -> String {
    let value = n.value.label();
    let value = if value.contains(char::is_whitespace) { format!("\"{value}\"") } else { value };
    match field_flag(n.field) {
        Some(flag) => format!("`{flag} {value}`"),
        None => format!("{} {value}", n.field),
    }
}

fn describe_set(needs: &[Need]) -> String {
    needs.iter().map(Need::describe).collect::<Vec<_>>().join(" and ")
}

impl Problem {
    /// "needs project Shelbi or project Desktop", "can't hold a new issue: it
    /// needs author `sam`".
    pub fn describe(&self) -> String {
        match self {
            Problem::Blocked(blockers) => format!(
                "can\u{2019}t hold a new issue: {}",
                blockers.iter().map(Blocker::describe).collect::<Vec<_>>().join("; ")
            ),
            Problem::Conflict { asked, needs: Some(needs) } => {
                format!("needs {}, but {} was asked for", needs.describe(), asked.describe())
            }
            Problem::Conflict { asked, needs: None } => {
                format!("keeps {} off, but it was asked for", asked.describe())
            }
            Problem::NeedsChoice(options) => format!(
                "needs {}",
                options.iter().map(|o| describe_set(o)).collect::<Vec<_>>().join(" or ")
            ),
            Problem::NeedsValue(field) => format!("needs some {field}"),
            Problem::NeedsStatus(names) => format!("needs the status to be {}", names.join(" or ")),
            Problem::Excluded(rules) => format!("would be hidden by the exclude rule {}", quoted(rules)),
            Problem::NotMatched => "wouldn\u{2019}t match the issue".into(),
        }
    }

    /// How to fix it, when the creator can.
    pub fn fix(&self, style: HintStyle) -> Option<String> {
        match (self, style) {
            (Problem::NeedsChoice(options), HintStyle::Cli) => Some(format!(
                "Pass {}",
                options
                    .iter()
                    .map(|o| o.iter().map(flag_text).collect::<Vec<_>>().join(" "))
                    .collect::<Vec<_>>()
                    .join(" or ")
            )),
            (Problem::NeedsChoice(_), HintStyle::App) => Some("Pick one".into()),
            (Problem::NeedsValue(field), HintStyle::Cli) => Some(match field_flag(*field) {
                Some(flag) => format!("Pass `{flag} <name>`"),
                None => format!("Set its {field}"),
            }),
            (Problem::NeedsValue(_), HintStyle::App) => {
                Some("Let the Orchestrator write it up to fill it in".into())
            }
            (Problem::NeedsStatus(names), HintStyle::Cli) => names.first().map(|s| format!("Pass `--status {s}`")),
            (Problem::NeedsStatus(names), HintStyle::App) => names.first().map(|s| format!("Start it in {s}")),
            (Problem::Conflict { asked, .. }, HintStyle::Cli) => {
                Some(format!("Leave off {}", flag_text(asked)))
            }
            _ => None,
        }
    }
}

/// Plan a new issue under the rules (see the module docs).
pub fn plan_new_issue(
    rules: &[BoardRule],
    res: &Resolution,
    backend: IssueTrackerBackend,
    ask: NewIssueAsk<'_>,
) -> Result<NewIssuePlan, CreateRefusal> {
    let includes: Vec<&BoardRule> = rules.iter().filter(|r| r.is_active_include()).collect();
    let creatable: Vec<String> = includes
        .iter()
        .filter(|r| derive_creation(r, res, backend).is_creatable())
        .map(|r| r.name.clone())
        .collect();

    if let Some(name) = ask.rule {
        let wanted = name.trim();
        let Some(rule) = rules.iter().find(|r| r.name.trim().eq_ignore_ascii_case(wanted)) else {
            return Err(CreateRefusal::UnknownRule { name: wanted.to_string(), rules: creatable });
        };
        if !rule.is_active_include() {
            return Err(CreateRefusal::NotInclude { name: rule.name.clone(), exclude: rule.exclude, rules: creatable });
        }
        return try_rule(rule, rules, res, backend, ask).map_err(|problem| CreateRefusal::Rule {
            rule: rule.name.clone(),
            named: true,
            problem,
            others: creatable.iter().filter(|n| **n != rule.name).cloned().collect(),
        });
    }

    // As asked, with the creator assigned unless an assignee was asked for.
    let mut asked: Vec<Need> = ask.picks.iter().map(Pick::need).collect();
    dedupe(&mut asked);
    if !asked.iter().any(|n| n.field == Field::Assignee) {
        asked.push(Need { field: Field::Assignee, value: Value::Me });
    }
    let facts = facts_for(&asked, ask.status, res);
    let m = evaluate(rules, &facts, res);
    if m.on_board {
        asked.retain(|n| n.field != Field::Status);
        return Ok(NewIssuePlan { rule: m.included_by.first().cloned(), added: Vec::new(), set: asked });
    }
    if includes.is_empty() {
        return Err(CreateRefusal::Excluded(m.excluded_by));
    }

    let mut problems: Vec<(String, Problem)> = Vec::new();
    for rule in &includes {
        match try_rule(rule, rules, res, backend, ask) {
            Ok(plan) => return Ok(plan),
            // The first rule the asked-for values don't contradict is the one
            // new issues go under: say what it still needs rather than fall
            // through to a rule nobody asked for.
            Err(problem @ (Problem::NeedsChoice(_) | Problem::NeedsValue(_) | Problem::NeedsStatus(_))) => {
                return Err(CreateRefusal::Rule {
                    rule: rule.name.clone(),
                    named: false,
                    problem,
                    others: creatable.iter().filter(|n| **n != rule.name).cloned().collect(),
                });
            }
            Err(problem) => problems.push((rule.name.clone(), problem)),
        }
    }
    Err(CreateRefusal::NoRule(problems))
}

/// Plan the new issue under `rule`.
fn try_rule(
    rule: &BoardRule,
    rules: &[BoardRule],
    res: &Resolution,
    backend: IssueTrackerBackend,
    ask: NewIssueAsk<'_>,
) -> Result<NewIssuePlan, Problem> {
    let creation = derive_creation(rule, res, backend);
    if !creation.is_creatable() {
        return Err(Problem::Blocked(creation.blockers));
    }
    let picks: Vec<Need> = ask.picks.iter().map(Pick::need).collect();
    let base = creation.set.clone();
    let mut fitting: Vec<(super::Creation, Vec<Need>)> = Vec::new();
    let mut conflict: Option<Problem> = None;
    for alt in creation.alternatives(backend) {
        match merge(&alt, &picks, backend) {
            Ok(merged) => fitting.push((alt, merged)),
            Err(p) => {
                conflict.get_or_insert(p);
            }
        }
    }
    if fitting.is_empty() {
        return Err(conflict.unwrap_or(Problem::NotMatched));
    }
    // The creator is assigned by default, which settles a choice that asks
    // for exactly that.
    let assigned_by_default = !picks.iter().any(|p| p.field == Field::Assignee);
    let covered = |n: &Need| {
        picks.iter().any(|p| p.same(n)) || (assigned_by_default && n.field == Field::Assignee && n.value == Value::Me)
    };
    let from_choice = |alt: &super::Creation| -> Vec<Need> {
        alt.set.iter().filter(|n| !base.iter().any(|b| b.same(n))).cloned().collect()
    };
    let Some((alt, mut merged)) = fitting.iter().find(|(alt, _)| from_choice(alt).iter().all(covered)).cloned()
    else {
        let mut options: Vec<Vec<Need>> = Vec::new();
        for (alt, _) in &fitting {
            let o = from_choice(alt);
            if !o.is_empty() && !options.contains(&o) {
                options.push(o);
            }
        }
        return Err(Problem::NeedsChoice(options));
    };
    for field in &alt.open {
        if !merged.iter().any(|n| n.field == *field && !n.is_empty_value()) {
            return Err(Problem::NeedsValue(*field));
        }
    }
    let statuses: Vec<String> = merged
        .iter()
        .filter(|n| n.field == Field::Status)
        .map(|n| n.value.label())
        .collect();
    if !statuses.is_empty() && !statuses.iter().all(|s| status_is(s, ask.status, res)) {
        return Err(Problem::NeedsStatus(statuses));
    }
    if alt.avoid.iter().any(|n| n.field == Field::Status && status_is(&n.value.label(), ask.status, res)) {
        let avoided: Vec<String> = alt.avoid.iter().filter(|n| n.field == Field::Status).map(|n| n.value.label()).collect();
        return Err(Problem::Conflict {
            asked: Need { field: Field::Status, value: Value::Name(ask.status.to_string()) },
            needs: Some(Need { field: Field::Status, value: Value::Name(format!("not {}", avoided.join(" or "))) }),
        });
    }
    merged.retain(|n| n.field != Field::Status);
    if !merged.iter().any(|n| n.field == Field::Assignee) {
        let me = Need { field: Field::Assignee, value: Value::Me };
        let value = if alt.avoid.iter().any(|a| a.same(&me)) { Value::Unassigned } else { Value::Me };
        merged.push(Need { field: Field::Assignee, value });
    }
    let facts = facts_for(&merged, ask.status, res);
    let m = evaluate(rules, &facts, res);
    if !m.excluded_by.is_empty() {
        return Err(Problem::Excluded(m.excluded_by));
    }
    if !m.on_board || !m.included_by.contains(&rule.name) {
        return Err(Problem::NotMatched);
    }
    let added = merged
        .iter()
        .filter(|n| !picks.iter().any(|p| p.same(n)))
        .filter(|n| !(n.field == Field::Assignee && n.value == Value::Me && assigned_by_default))
        .cloned()
        .collect();
    Ok(NewIssuePlan { rule: Some(rule.name.clone()), set: merged, added })
}

/// The rule's values with the asked-for ones, or the first clash.
fn merge(alt: &super::Creation, picks: &[Need], backend: IssueTrackerBackend) -> Result<Vec<Need>, Problem> {
    for p in picks {
        if alt.avoid.iter().any(|a| a.same(p)) {
            return Err(Problem::Conflict { asked: p.clone(), needs: None });
        }
        for n in alt.set.iter().filter(|n| n.field == p.field) {
            let clash = if n.is_empty_value() || p.is_empty_value() {
                !n.same(p)
            } else {
                !p.field.multi_valued(backend) && !n.same(p)
            };
            if clash {
                return Err(Problem::Conflict { asked: p.clone(), needs: Some(n.clone()) });
            }
        }
    }
    let mut merged: Vec<Need> = alt.set.clone();
    for p in picks {
        // An asked-for empty value (`--assignee unassigned`) stands alone.
        if !merged.iter().any(|n| n.same(p)) {
            merged.push(p.clone());
        }
    }
    dedupe(&mut merged);
    Ok(merged)
}

fn dedupe(needs: &mut Vec<Need>) {
    let mut i = 0;
    while i < needs.len() {
        if needs[..i].iter().any(|n| n.same(&needs[i])) {
            needs.remove(i);
        } else {
            i += 1;
        }
    }
}

/// Whether status `name` (as a rule writes it) is `column`.
fn status_is(name: &str, column: &str, res: &Resolution) -> bool {
    let id = fact_id(Field::Status, column, res);
    match res.ids(Field::Status, name) {
        Some(ids) => ids.contains(&id) || name.trim().eq_ignore_ascii_case(column),
        None => name.trim().eq_ignore_ascii_case(column),
    }
}

/// The id a fact named `name` carries: what the resolution says, else the
/// lowercased name (a name no rule uses matches nothing either way).
fn fact_id(field: Field, name: &str, res: &Resolution) -> String {
    res.ids(field, name)
        .and_then(|ids| ids.first().cloned())
        .unwrap_or_else(|| name.trim().to_lowercase())
}

/// The facts of an issue created with `set`, in status `status`, by the
/// connected account.
fn facts_for(set: &[Need], status: &str, res: &Resolution) -> IssueFacts {
    let me = || res.me.clone().map(|id| FactRef::new(id, "me"));
    let named = |field: Field, name: &str| FactRef::new(fact_id(field, name, res), name);
    let mut facts = IssueFacts {
        author: me(),
        status: Some(named(Field::Status, status)),
        ..IssueFacts::default()
    };
    for n in set {
        let one = match &n.value {
            Value::Me => me(),
            Value::Name(name) => Some(named(n.field, name)),
            _ => None,
        };
        match n.field {
            Field::Label => facts.labels.extend(one),
            Field::Assignee => facts.assignees.extend(one),
            Field::Project => facts.projects.extend(one),
            Field::Team => facts.team = one,
            Field::Milestone => facts.milestone = one,
            Field::Type => facts.issue_type = one,
            Field::Status => facts.status = one.or(facts.status.take()),
            Field::Author => {}
            Field::Priority => {
                if let Value::Priority(p) = n.value {
                    facts.priority = Some(p);
                }
            }
            Field::Cycle => {
                let id = match n.value {
                    Value::Cycle(CycleRef::Current) => res.current_cycle.clone(),
                    Value::Cycle(CycleRef::Next) => res.next_cycle.clone(),
                    Value::Cycle(CycleRef::Previous) => res.previous_cycle.clone(),
                    Value::Cycle(CycleRef::Number(num)) => Some(format!("cycle-{num}")),
                    _ => None,
                };
                let number = match n.value {
                    Value::Cycle(CycleRef::Number(num)) => num,
                    _ => 0,
                };
                facts.cycle = id.map(|id| CycleFact { id, number });
            }
        }
    }
    facts
}

// ---------------------------------------------------------------------------
// What the New task dialog offers.
// ---------------------------------------------------------------------------

/// The board rules as the New task dialog offers them: each enabled include
/// rule, in order, with what it gives a new issue and the choices it needs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewIssueOptions {
    #[serde(default)]
    pub rules: Vec<RuleOptions>,
}

impl NewIssueOptions {
    /// The rule new issues go under by default: the first that can hold one.
    pub fn default_rule(&self) -> Option<usize> {
        self.rules.iter().position(|r| r.blocked.is_empty())
    }
}

/// One rule in the dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuleOptions {
    pub name: String,
    /// Why it can't hold a new issue, in words; empty when it can.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<String>,
    /// What every issue under it gets ("assigned to you · label bug · not
    /// label wontfix"); empty when nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gets: String,
    /// The ways to settle its either/or choices; the dialog can't create
    /// under the rule until one is picked. Empty when it has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<RuleOption>,
    /// Fields that need a value the dialog doesn't offer ("milestone").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<Field>,
}

/// One way to settle a rule's choices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOption {
    /// "project Desktop", "label bug and milestone v2".
    pub label: String,
    /// What to send for it.
    pub picks: Vec<PickText>,
}

/// What the New task dialog offers under `rules` (see [`NewIssueOptions`]).
pub fn new_issue_options(rules: &[BoardRule], res: &Resolution, backend: IssueTrackerBackend) -> NewIssueOptions {
    let mut out = NewIssueOptions::default();
    for rule in rules.iter().filter(|r| r.is_active_include()) {
        let creation = derive_creation(rule, res, backend);
        if !creation.is_creatable() {
            out.rules.push(RuleOptions {
                name: rule.name.clone(),
                blocked: creation.blockers.iter().map(Blocker::describe).collect(),
                ..RuleOptions::default()
            });
            continue;
        }
        let fixed = super::Creation { choices: Vec::new(), ..creation.clone() };
        let mut options: Vec<RuleOption> = Vec::new();
        let mut open: Vec<Field> = creation.open.clone();
        if !creation.choices.is_empty() {
            for alt in creation.alternatives(backend) {
                let own: Vec<Need> =
                    alt.set.iter().filter(|n| !creation.set.iter().any(|b| b.same(n))).cloned().collect();
                for f in &alt.open {
                    if !open.contains(f) {
                        open.push(*f);
                    }
                }
                if own.is_empty() {
                    continue;
                }
                let option = RuleOption {
                    label: own.iter().map(Need::describe).collect::<Vec<_>>().join(" and "),
                    picks: own.iter().map(PickText::from).collect(),
                };
                if !options.contains(&option) {
                    options.push(option);
                }
            }
        }
        // A rule asking only for the creator as assignee among its options
        // is settled by default; the dialog still offers the others.
        out.rules.push(RuleOptions {
            name: rule.name.clone(),
            blocked: Vec::new(),
            gets: fixed.summary(),
            options,
            open,
        });
    }
    out
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
