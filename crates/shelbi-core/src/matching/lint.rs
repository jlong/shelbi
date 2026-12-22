//! The `config lint` codes for board rules (plan §4.5).
//!
//! [`validate_rules`] runs every check that needs nothing from the tracker;
//! [`check_references`] runs the ones that need a [`Resolution`] (unknown and
//! ambiguous names, a team out of scope, no creatable rule). Wiring them into
//! `shelbi config lint` is the CLI's job.

use serde::Serialize;

use super::creation::{creation_rule, CreationRule};
use super::{
    broken_references, BoardRule, BrokenProblem, Condition, Field, Resolution, Value,
    MAX_GROUP_DEPTH,
};
use crate::model::{IssueTrackerBackend, IssueTrackerConfig};

/// How serious a finding is: errors fail lint, warnings and hints don't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLevel {
    Error,
    Warning,
    Hint,
}

/// One finding about the board rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleDiagnostic {
    /// The lint code, e.g. `rules.name-duplicate`.
    pub code: &'static str,
    pub level: DiagnosticLevel,
    /// The rule it is about, when it is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub message: String,
}

impl RuleDiagnostic {
    fn new(code: &'static str, level: DiagnosticLevel, rule: Option<&str>, message: String) -> Self {
        RuleDiagnostic { code, level, rule: rule.map(str::to_string), message }
    }
}

/// What the offline checks know beyond the rules themselves.
#[derive(Debug, Clone, Copy)]
pub struct RulesContext<'a> {
    /// The tracker the rules are for.
    pub backend: IssueTrackerBackend,
    /// The project's workflow ids, when known (`rules.workflow-unknown`).
    pub workflows: Option<&'a [String]>,
    /// Status names (or ids) that are terminal, when known
    /// (`rules.terminal-status`); compared case-insensitively.
    pub terminal_statuses: Option<&'a [String]>,
}

impl<'a> RulesContext<'a> {
    pub fn new(backend: IssueTrackerBackend) -> Self {
        RulesContext { backend, workflows: None, terminal_statuses: None }
    }
}

fn tracker_name(backend: IssueTrackerBackend) -> &'static str {
    match backend {
        IssueTrackerBackend::Github => "GitHub",
        IssueTrackerBackend::Linear => "Linear",
        IssueTrackerBackend::Jira => "Jira",
        IssueTrackerBackend::FileSystem => "the file-system board",
    }
}

/// Every board-rule check that doesn't need the tracker.
pub fn validate_rules(rules: &[BoardRule], ctx: &RulesContext<'_>) -> Vec<RuleDiagnostic> {
    use DiagnosticLevel::*;
    let mut out = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        let name = rule.name.trim();
        let label = if name.is_empty() { format!("rule #{}", i + 1) } else { format!("rule `{name}`") };
        let rule_name = (!name.is_empty()).then_some(name);
        if name.is_empty() {
            out.push(RuleDiagnostic::new("rules.name-missing", Error, None, format!("{label} has no name")));
        } else if rules[..i].iter().any(|r| r.name.trim().eq_ignore_ascii_case(name)) {
            out.push(RuleDiagnostic::new(
                "rules.name-duplicate",
                Error,
                rule_name,
                format!("two rules are named `{name}`; rule names must be unique (case doesn't count)"),
            ));
        }

        let fields = rule.matcher.field_conditions();
        let mut unsupported: Vec<Field> = Vec::new();
        for fc in &fields {
            if !fc.field.supported_by(ctx.backend) && !unsupported.contains(&fc.field) {
                unsupported.push(fc.field);
                let hint = match fc.field {
                    Field::Type => " (use a label)",
                    _ => "",
                };
                out.push(RuleDiagnostic::new(
                    "rules.field-unsupported",
                    Error,
                    rule_name,
                    format!(
                        "{label} tests `{}`, which {} issues don't have{hint}",
                        fc.field,
                        tracker_name(ctx.backend)
                    ),
                ));
            }
        }

        let depth = rule.matcher.depth();
        if depth > MAX_GROUP_DEPTH {
            out.push(RuleDiagnostic::new(
                "rules.too-deep",
                Error,
                rule_name,
                format!("{label} nests groups {depth} deep; at most {MAX_GROUP_DEPTH} are allowed"),
            ));
        }

        if let Some(terminal) = ctx.terminal_statuses {
            let is_terminal = |v: &Value| match v {
                Value::Name(n) => terminal.iter().any(|t| t.trim().eq_ignore_ascii_case(n.trim())),
                _ => false,
            };
            for fc in fields.iter().filter(|fc| fc.field == Field::Status) {
                for list in [&fc.any, &fc.all].into_iter().flatten() {
                    if !list.is_empty() && list.iter().all(is_terminal) {
                        out.push(RuleDiagnostic::new(
                            "rules.terminal-status",
                            Error,
                            rule_name,
                            format!(
                                "{label} only matches finished statuses, so its issues would never \
                                 be on the open board; the Done column already shows finished work"
                            ),
                        ));
                    }
                }
            }
        }

        if let (Some(workflow), Some(known)) = (&rule.workflow, ctx.workflows) {
            if !known.iter().any(|w| w == workflow) {
                out.push(RuleDiagnostic::new(
                    "rules.workflow-unknown",
                    Error,
                    rule_name,
                    format!("{label} uses workflow `{workflow}`, which this project doesn't have"),
                ));
            }
        }

        if has_empty_group(&rule.matcher) {
            out.push(RuleDiagnostic::new(
                "rules.empty-group",
                Warning,
                rule_name,
                format!("{label} has an empty `all: []` or `any: []` group"),
            ));
        }
        if rule.is_active_include() && rule.matcher.is_unconstrained() {
            out.push(RuleDiagnostic::new(
                "rules.matches-everything",
                Warning,
                rule_name,
                format!("{label} has no conditions, so it matches every issue and the other include rules do nothing"),
            ));
        }
        if rule.is_active_exclude() && rule.matcher.is_unconstrained() {
            out.push(RuleDiagnostic::new(
                "rules.exclude-everything",
                Warning,
                rule_name,
                format!("{label} is an exclude rule with no conditions, so the board is empty"),
            ));
        }
    }

    for include in rules.iter().filter(|r| r.is_active_include()) {
        let needed = required_values(&include.matcher);
        for exclude in rules.iter().filter(|r| r.is_active_exclude()) {
            let Some((field, value)) = single_positive(&exclude.matcher) else { continue };
            if needed.iter().any(|(f, v)| *f == field && same_value(v, value)) {
                out.push(RuleDiagnostic::new(
                    "rules.unreachable",
                    DiagnosticLevel::Warning,
                    Some(include.name.trim()),
                    format!(
                        "every issue rule `{}` matches is hidden by exclude rule `{}` ({field} {value})",
                        include.name.trim(),
                        exclude.name.trim()
                    ),
                ));
            }
        }
    }
    out
}

/// The tracker-free checks for every connection block in `cfg`, plus the
/// legacy Linear filter codes.
pub fn validate_tracker_rules(
    cfg: &IssueTrackerConfig,
    workflows: Option<&[String]>,
    terminal_statuses: Option<&[String]>,
) -> Vec<RuleDiagnostic> {
    let mut out = Vec::new();
    let ctx = |backend| RulesContext { backend, workflows, terminal_statuses };
    if let Some(github) = &cfg.github {
        out.extend(validate_rules(&github.rules, &ctx(IssueTrackerBackend::Github)));
    }
    if let Some(linear) = &cfg.linear {
        out.extend(validate_rules(&linear.rules, &ctx(IssueTrackerBackend::Linear)));
        let legacy: Vec<String> = [
            ("project", linear.project_ref()),
            ("label", linear.label_ref()),
            ("assignee", linear.assignee_ref()),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| format!("`linear.{k}: {v}`")))
        .collect();
        if !legacy.is_empty() {
            if linear.rules.is_empty() {
                out.push(RuleDiagnostic::new(
                    "rules.legacy-filters",
                    DiagnosticLevel::Hint,
                    None,
                    format!(
                        "{} {} the older Linear filter form; it becomes the rule `{}`",
                        legacy.join(", "),
                        if legacy.len() == 1 { "is" } else { "are" },
                        super::LEGACY_LINEAR_RULE_NAME
                    ),
                ));
            } else {
                out.push(RuleDiagnostic::new(
                    "rules.legacy-and-rules",
                    DiagnosticLevel::Error,
                    None,
                    format!(
                        "`linear.rules` is set together with {}; move the filter into a rule \
                         (until then it narrows every include rule)",
                        legacy.join(", ")
                    ),
                ));
            }
        }
    }
    out
}

/// The checks that need the tracker's names: unknown and ambiguous
/// references, a team out of scope, and no rule able to hold a new issue.
pub fn check_references(
    rules: &[BoardRule],
    res: &Resolution,
    backend: IssueTrackerBackend,
) -> Vec<RuleDiagnostic> {
    let mut out = Vec::new();
    for rule in rules {
        let name = rule.name.trim();
        let consequence = if rule.is_active_exclude() {
            "; the rule is ignored until it's fixed"
        } else {
            ""
        };
        for broken in broken_references(rule, res) {
            let (code, level) = match broken.problem {
                BrokenProblem::Ambiguous(_) => ("rules.reference-ambiguous", DiagnosticLevel::Error),
                BrokenProblem::Unknown | BrokenProblem::NoAccount => {
                    ("rules.reference-unknown", DiagnosticLevel::Error)
                }
                BrokenProblem::NeedsScope(_) => ("rules.projects-scope", DiagnosticLevel::Warning),
            };
            out.push(RuleDiagnostic::new(
                code,
                level,
                Some(name),
                format!("rule `{name}` {}{consequence}", broken.describe()),
            ));
        }
        if let Some(scope) = &res.scope_team {
            for fc in rule.matcher.field_conditions().into_iter().filter(|fc| fc.field == Field::Team) {
                for value in fc.values() {
                    let Value::Name(team) = value else { continue };
                    if res.ids(Field::Team, team).is_some_and(|ids| !ids.contains(scope)) {
                        out.push(RuleDiagnostic::new(
                            "rules.team-out-of-scope",
                            DiagnosticLevel::Error,
                            Some(name),
                            format!("rule `{name}` names team `{team}`, which this project doesn't read"),
                        ));
                    }
                }
            }
        }
    }
    if let CreationRule::Blocked(blocked) = creation_rule(rules, res, backend) {
        let reasons: Vec<String> = blocked
            .iter()
            .map(|(rule, blockers)| {
                let why = blockers.first().map(|b| b.describe()).unwrap_or_default();
                format!("`{rule}` ({why})")
            })
            .collect();
        out.push(RuleDiagnostic::new(
            "rules.not-creatable",
            DiagnosticLevel::Warning,
            None,
            format!("no include rule can hold a new issue: {}", reasons.join(", ")),
        ));
    }
    out
}

fn has_empty_group(c: &Condition) -> bool {
    match c {
        Condition::Fields(_) => false,
        Condition::All(items) | Condition::Any(items) => {
            items.is_empty() || items.iter().any(has_empty_group)
        }
    }
}

/// `(field, value)` pairs every issue matching `c` must have, read from its
/// ANDed parts (an `any` group contributes nothing).
fn required_values(c: &Condition) -> Vec<(Field, &Value)> {
    match c {
        Condition::Fields(fields) => fields
            .iter()
            .flat_map(|fc| {
                let single_any = fc.any.as_ref().filter(|vs| vs.len() == 1).into_iter().flatten();
                single_any.chain(fc.all.iter().flatten()).map(move |v| (fc.field, v))
            })
            .collect(),
        Condition::All(items) => items.iter().flat_map(required_values).collect(),
        Condition::Any(_) => Vec::new(),
    }
}

/// The one `(field, value)` an exclude rule like `{ label: private }` tests.
fn single_positive(c: &Condition) -> Option<(Field, &Value)> {
    let Condition::Fields(fields) = c else { return None };
    let [fc] = fields.as_slice() else { return None };
    let only_any = fc.all.is_none() && fc.none.is_none() && fc.at_least.is_none() && fc.at_most.is_none();
    match (only_any, fc.any.as_deref()) {
        (true, Some([v])) => Some((fc.field, v)),
        _ => None,
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Name(x), Value::Name(y)) => x.trim().eq_ignore_ascii_case(y.trim()),
        _ => a == b,
    }
}
