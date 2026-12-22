//! Why one issue is, or isn't, on the board (plan §5, D19): the answer
//! `shelbi issue why` prints and the issue pane's line and trace.
//!
//! Tracker-neutral: a backend works out *which* outcome applies (it finds the
//! issue, its facts, whether it is held, local, a pull request, out of scope)
//! and this module words it. [`IssueWhy`] is the whole answer, text and JSON;
//! [`trace_rows`] flattens a [`MatchTrace`] into the rows both the CLI and the
//! clients draw.

use serde::Serialize;

use super::eval::{CheckKind, CheckTrace, ConditionTrace, FieldTrace, MatchTrace, RuleOutcome};
use super::{Field, Value};

/// What decided an issue's place on the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WhyOutcome {
    /// On the board through these include rules (list order).
    Matched { rules: Vec<String> },
    /// On the board because no enabled include rule narrows the board (no
    /// rules at all, or only exclude rules, none of which hides it).
    Unnarrowed {
        /// Whether any enabled exclude rule exists (it didn't match).
        exclude_rules: bool,
    },
    /// Off the board: these exclude rules hide it.
    Excluded { rules: Vec<String> },
    /// Off the board: no enabled include rule matches it.
    NotMatched,
    /// On the board although it no longer matches, because work has started
    /// on it (the user's decision U4).
    Held { by: HeldBy },
    /// Not something this project's board reads: another repository or team.
    OutOfScope {
        /// Where the issue lives (`team DES`, `octo/other`).
        place: String,
    },
    /// A Shelbi-only issue: board rules don't apply to it.
    Local,
    /// A pull request: the board shows issues only.
    PullRequest,
    /// The tracker filters the board itself and Shelbi can't trace its rules
    /// yet (Linear until its rules are evaluated locally): only whether the
    /// issue is on the board is known.
    Untraced { on_board: bool },
    /// The reference names no issue Shelbi can find.
    Unresolved {
        /// Why ("no issue #99999 in octo/shelbi").
        problem: String,
    },
}

/// What keeps a held issue on the board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
pub enum HeldBy {
    /// A workspace is working on it.
    Workspace(String),
    /// Its status is in progress, in review or a later gate.
    Status(String),
}

impl WhyOutcome {
    /// Whether the outcome puts the issue on the board.
    pub fn on_board(&self) -> bool {
        matches!(
            self,
            WhyOutcome::Matched { .. }
                | WhyOutcome::Unnarrowed { .. }
                | WhyOutcome::Held { .. }
                | WhyOutcome::Local
                | WhyOutcome::Untraced { on_board: true }
        )
    }

    /// The outcome of a rule evaluation: matched, unnarrowed, excluded or not
    /// matched.
    pub fn of_trace(trace: &MatchTrace) -> WhyOutcome {
        let matched = |exclude: bool| -> Vec<String> {
            trace
                .rules
                .iter()
                .filter(|r| r.exclude == exclude && r.outcome == RuleOutcome::Matched)
                .map(|r| r.name.clone())
                .collect()
        };
        let excluded = matched(true);
        if !excluded.is_empty() {
            return WhyOutcome::Excluded { rules: excluded };
        }
        if trace.no_include_rules {
            let exclude_rules = trace
                .rules
                .iter()
                .any(|r| r.exclude && matches!(r.outcome, RuleOutcome::NotMatched | RuleOutcome::Matched));
            return WhyOutcome::Unnarrowed { exclude_rules };
        }
        let included = matched(false);
        if included.is_empty() {
            WhyOutcome::NotMatched
        } else {
            WhyOutcome::Matched { rules: included }
        }
    }

    /// The headline's right side: "on the board", "held on the board", "not
    /// on the board", "out of scope", "local issue", "pull request",
    /// "unresolved".
    pub fn headline(&self) -> &'static str {
        match self {
            WhyOutcome::Matched { .. }
            | WhyOutcome::Unnarrowed { .. }
            | WhyOutcome::Untraced { on_board: true } => "on the board",
            WhyOutcome::Held { .. } => "held on the board",
            WhyOutcome::Excluded { .. }
            | WhyOutcome::NotMatched
            | WhyOutcome::Untraced { on_board: false } => "not on the board",
            WhyOutcome::OutOfScope { .. } => "out of scope",
            WhyOutcome::Local => "local issue",
            WhyOutcome::PullRequest => "pull request",
            WhyOutcome::Unresolved { .. } => "unresolved",
        }
    }

    /// The reason in one line, lowercase-first so it reads after a headline
    /// (`shelbi issue why`): "on the board through My work, Triage".
    pub fn reason(&self) -> String {
        match self {
            WhyOutcome::Matched { rules } => format!("on the board through {}", rules.join(", ")),
            WhyOutcome::Unnarrowed { exclude_rules: false } => {
                "on the board: there are no board rules, so every open issue is".into()
            }
            WhyOutcome::Unnarrowed { exclude_rules: true } => {
                "on the board: there are no include rules, and no exclude rule hides it".into()
            }
            WhyOutcome::Excluded { rules } => format!("not on the board: hidden by {}", rules.join(", ")),
            WhyOutcome::NotMatched => "not on the board: no board rule matches it".into(),
            WhyOutcome::Held { by: HeldBy::Workspace(ws) } => {
                format!("held: no longer matches, kept while {ws} is working on it")
            }
            WhyOutcome::Held { by: HeldBy::Status(status) } => {
                format!("held: no longer matches, kept while it is {status}")
            }
            WhyOutcome::OutOfScope { place } => {
                format!("out of scope: in {place}, which this project doesn't read")
            }
            WhyOutcome::Local => "a local issue: board rules don't apply".into(),
            WhyOutcome::PullRequest => "a pull request: the board shows issues only".into(),
            WhyOutcome::Untraced { on_board: true } => {
                "on the board: the tracker's own filter returns it (Shelbi can't trace this tracker's rules yet)"
                    .into()
            }
            WhyOutcome::Untraced { on_board: false } => {
                "not on the board: the tracker's own filter doesn't return it (Shelbi can't trace this \
                 tracker's rules yet)"
                    .into()
            }
            WhyOutcome::Unresolved { problem } => format!("unresolved reference: {problem}"),
        }
    }

    /// [`reason`](Self::reason) as a sentence for the issue pane: capitalized,
    /// no trailing period.
    pub fn pane_line(&self) -> String {
        capitalize(&self.reason())
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Why one issue is, or isn't, on the board: `shelbi issue why`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueWhy {
    /// The reference as asked (`#1412`, `ENG-482`, a URL, a Shelbi id).
    pub reference: String,
    /// The issue's Shelbi id, when the reference found one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The tracker's name for it (`#1412`, `ENG-482`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracker_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Closed on the tracker (the board shows open issues; its done history
    /// follows the same rules).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    pub on_board: bool,
    pub outcome: WhyOutcome,
    /// [`WhyOutcome::reason`], for a reader of the JSON.
    pub reason: String,
    /// Every rule's verdict, condition by condition; `None` where rules
    /// weren't evaluated (local, pull request, out of scope, unresolved).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<MatchTrace>,
    /// Something else worth knowing, as a sentence (a rule's workflow that
    /// keeps its issues on Shelbi's board doesn't move this one there).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl IssueWhy {
    /// The answer for `outcome`, with its reason filled in.
    pub fn new(reference: impl Into<String>, outcome: WhyOutcome) -> Self {
        IssueWhy {
            reference: reference.into(),
            id: None,
            tracker_ref: None,
            title: None,
            closed: false,
            on_board: outcome.on_board(),
            reason: outcome.reason(),
            outcome,
            trace: None,
            note: None,
        }
    }

    /// The answer for an evaluated issue: the outcome its trace gives, unless
    /// `held` keeps it on the board anyway.
    pub fn evaluated(reference: impl Into<String>, trace: MatchTrace, held: Option<HeldBy>) -> Self {
        let outcome = match held {
            Some(by) if !trace.on_board => WhyOutcome::Held { by },
            _ => WhyOutcome::of_trace(&trace),
        };
        let mut why = IssueWhy::new(reference, outcome);
        why.trace = Some(trace);
        why
    }

    /// This answer for a closed issue.
    pub fn closed(mut self) -> Self {
        self.closed = true;
        self
    }

    /// The answer as `shelbi issue why` prints it:
    ///
    /// ```text
    /// #1412  Crash on resume                               not on the board
    ///   not on the board: hidden by Private
    ///   ✓ Mine               assignee is me        ✓ (ada)
    ///   ✓ Private  exclude   label has private     ✓ (private) → hides it
    /// ```
    pub fn text(&self) -> String {
        let name = self.tracker_ref.as_deref().or(self.id.as_deref()).unwrap_or(&self.reference);
        let left = match &self.title {
            Some(title) => format!("{name}  {title}"),
            None => name.to_string(),
        };
        let mut headline = self.outcome.headline().to_string();
        if self.closed {
            headline = format!("closed · {headline}");
        }
        let width = 64usize.max(left.chars().count() + 2);
        let mut out = format!("{left:<width$}{headline}\n");
        out.push_str(&format!("  {}\n", self.reason));
        if self.closed {
            out.push_str("  It's closed: the board shows open issues, and its done history follows the same rules.\n");
        }
        if let Some(trace) = &self.trace {
            let rows = trace_rows(trace);
            out.push_str(&render_rows(&rows));
            if let Some(attrs) = attrs_line(trace) {
                out.push_str(&format!("  {attrs}\n"));
            }
        }
        if let Some(note) = &self.note {
            out.push_str(&format!("  {note}\n"));
        }
        out
    }
}

/// The attributes the rules give the issue, in one line ("Workflow: bugfix
/// (from Bugs from support) · Review before start: on (from Triage)"), or
/// `None` when no rule sets one (the project defaults apply).
pub fn attrs_line(trace: &MatchTrace) -> Option<String> {
    let a = &trace.attrs;
    let on_off = |b: bool| if b { "on" } else { "off" };
    let mut parts: Vec<String> = Vec::new();
    if let Some(w) = &a.workflow {
        parts.push(format!("Workflow: {} (from {})", w.value, w.rule));
    } else if let Some(own) = &trace.own_workflow {
        parts.push(format!("Workflow: {own} (its own)"));
    }
    if let Some(rule) = &a.review_unknown {
        parts.push(format!("Review before start: on (Shelbi can't tell whether {rule} matches)"));
    } else if let Some(r) = &a.require_review {
        parts.push(format!("Review before start: {} (from {})", on_off(r.value), r.rule));
    }
    if let Some(r) = &a.assigned_only {
        parts.push(format!("Only issues assigned to me: {} (from {})", on_off(r.value), r.rule));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A rule's mark in the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMark {
    /// An include rule that matched (`✓`).
    Included,
    /// An include rule that didn't match (`✗`).
    Missed,
    /// An exclude rule that matched and hides the issue (`✓`, "hides it").
    Hides,
    /// An exclude rule that didn't match (`·`).
    Spares,
    /// A rule turned off (`○`).
    Off,
    /// An exclude rule skipped for a broken reference (`!`).
    Ignored,
}

impl RuleMark {
    fn of(exclude: bool, outcome: RuleOutcome) -> RuleMark {
        match (exclude, outcome) {
            (_, RuleOutcome::Off) => RuleMark::Off,
            (_, RuleOutcome::Ignored) => RuleMark::Ignored,
            (false, RuleOutcome::Matched) => RuleMark::Included,
            (false, RuleOutcome::NotMatched) => RuleMark::Missed,
            (true, RuleOutcome::Matched) => RuleMark::Hides,
            (true, RuleOutcome::NotMatched) => RuleMark::Spares,
        }
    }

    /// The glyph the CLI and the TUI draw.
    pub fn glyph(self) -> &'static str {
        match self {
            RuleMark::Included | RuleMark::Hides => "✓",
            RuleMark::Missed => "✗",
            RuleMark::Spares => "·",
            RuleMark::Off => "○",
            RuleMark::Ignored => "!",
        }
    }
}

/// The rule a trace row opens: set on each rule's first row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleHead {
    pub name: String,
    pub exclude: bool,
    pub mark: RuleMark,
}

impl RuleHead {
    /// The name as the trace shows it: "Private  exclude".
    pub fn label(&self) -> String {
        if self.exclude {
            format!("{}  exclude", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// One row of a flattened [`MatchTrace`]: a rule's head (on its first row), a
/// condition at a nesting depth, and its verdict with the issue's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TraceRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<RuleHead>,
    /// Group nesting: 0 for a rule's own conditions.
    pub depth: usize,
    /// The condition in words ("label has none of wontfix", "any of:"), or
    /// the rule's state ("off", "ignored: names label `x`, which doesn't
    /// exist").
    pub condition: String,
    /// Whether the condition held; `None` for a row with no verdict (a
    /// rule that is off or ignored).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched: Option<bool>,
    /// The issue's value, as a person reads it ("John Long", "missing
    /// from-support", "not set").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub actual: String,
    /// "hides it" on a matching exclude rule's first row.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl TraceRow {
    /// The verdict glyph: `✓`, `✗`, or nothing.
    pub fn verdict_glyph(&self) -> &'static str {
        match self.matched {
            Some(true) => "✓",
            Some(false) => "✗",
            None => "",
        }
    }

    /// The verdict and value in one cell: "✓ (John Long)", "✗ (missing
    /// from-support)", plus "→ hides it" on a hiding exclude rule.
    pub fn verdict(&self) -> String {
        let mut out = self.verdict_glyph().to_string();
        if !self.actual.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&format!("({})", self.actual));
        }
        if !self.note.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&format!("→ {}", self.note));
        }
        out
    }
}

/// Flatten `trace` into rows, rule by rule, groups indented.
pub fn trace_rows(trace: &MatchTrace) -> Vec<TraceRow> {
    let mut rows = Vec::new();
    for rule in &trace.rules {
        let mark = RuleMark::of(rule.exclude, rule.outcome);
        let head = RuleHead { name: rule.name.clone(), exclude: rule.exclude, mark };
        let start = rows.len();
        match rule.outcome {
            RuleOutcome::Off => rows.push(TraceRow {
                rule: None,
                depth: 0,
                condition: "off".into(),
                matched: None,
                actual: String::new(),
                note: String::new(),
            }),
            RuleOutcome::Ignored => {
                let reasons: Vec<String> = rule.broken.iter().map(|b| b.describe()).collect();
                rows.push(TraceRow {
                    rule: None,
                    depth: 0,
                    condition: format!("ignored: it {}", reasons.join("; ")),
                    matched: None,
                    actual: String::new(),
                    note: String::new(),
                });
            }
            RuleOutcome::Matched | RuleOutcome::NotMatched => {
                condition_rows(&rule.condition, 0, &mut rows);
                if rows.len() == start {
                    rows.push(TraceRow {
                        rule: None,
                        depth: 0,
                        condition: "no conditions: matches every issue".into(),
                        matched: Some(true),
                        actual: String::new(),
                        note: String::new(),
                    });
                }
                // An include rule whose broken reference matches nothing says
                // so under its conditions.
                for broken in &rule.broken {
                    rows.push(TraceRow {
                        rule: None,
                        depth: 0,
                        condition: format!("broken: it {}", broken.describe()),
                        matched: None,
                        actual: String::new(),
                        note: String::new(),
                    });
                }
            }
        }
        if mark == RuleMark::Hides {
            rows[start].note = "hides it".into();
        }
        rows[start].rule = Some(head);
    }
    rows
}

fn condition_rows(c: &ConditionTrace, depth: usize, rows: &mut Vec<TraceRow>) {
    match c {
        ConditionTrace::Fields { fields, .. } => {
            for f in fields {
                field_rows(f, depth, rows);
            }
        }
        ConditionTrace::All { items, matched } | ConditionTrace::Any { items, matched } => {
            // An `all` at the rule's top level (or nested in one) is what the
            // rule's conditions already mean, so it flattens; other groups get
            // a heading row with their members indented under it.
            let any = matches!(c, ConditionTrace::Any { .. });
            if depth == 0 && !any {
                for item in items {
                    condition_rows(item, depth, rows);
                }
                return;
            }
            rows.push(TraceRow {
                rule: None,
                depth,
                condition: if any { "any of:".into() } else { "all of:".into() },
                matched: Some(*matched),
                actual: String::new(),
                note: String::new(),
            });
            for item in items {
                condition_rows(item, depth + 1, rows);
            }
        }
    }
}

fn field_rows(f: &FieldTrace, depth: usize, rows: &mut Vec<TraceRow>) {
    for check in &f.checks {
        rows.push(TraceRow {
            rule: None,
            depth,
            condition: check.describe(f.field),
            matched: Some(check.matched),
            actual: actual_text(f, check),
            note: String::new(),
        });
    }
}

/// The issue's value for one check: what it has, what it is missing (an
/// unmet `all`), or what broke a `none`.
fn actual_text(f: &FieldTrace, check: &CheckTrace) -> String {
    let list = |vs: &[Value]| vs.iter().map(Value::label).collect::<Vec<_>>().join(", ");
    match check.kind {
        CheckKind::All if !check.matched => {
            let missing: Vec<Value> = check.values.iter().filter(|v| !check.held.contains(v)).cloned().collect();
            format!("missing {}", list(&missing))
        }
        CheckKind::None if !check.matched => {
            let verb = if f.field == Field::Label { "has" } else { "is" };
            format!("{verb} {}", list(&check.held))
        }
        _ if f.actual.is_empty() => match f.field {
            Field::Label => "no labels".into(),
            Field::Assignee => "unassigned".into(),
            Field::Project => "no project".into(),
            _ => "not set".into(),
        },
        _ => f.actual.join(", "),
    }
}

/// The rows as the CLI prints them, in aligned columns:
/// `  ✓ My work            assignee is me                     ✓ (John Long)`.
pub fn render_rows(rows: &[TraceRow]) -> String {
    let name_w = rows
        .iter()
        .filter_map(|r| r.rule.as_ref())
        .map(|h| h.label().chars().count())
        .max()
        .unwrap_or(0);
    let cond = |r: &TraceRow| format!("{}{}", "  ".repeat(r.depth), r.condition);
    let cond_w = rows
        .iter()
        .filter(|r| r.matched.is_some())
        .map(|r| cond(r).chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for r in rows {
        let (mark, name) = match &r.rule {
            Some(h) => (h.mark.glyph(), h.label()),
            None => (" ", String::new()),
        };
        let c = cond(r);
        let verdict = r.verdict();
        let line = if verdict.is_empty() {
            format!("  {mark} {name:<name_w$}   {c}")
        } else {
            format!("  {mark} {name:<name_w$}   {c:<cond_w$}  {verdict}")
        };
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}
