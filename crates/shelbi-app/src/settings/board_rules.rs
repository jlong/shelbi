//! Settings ▸ Issues' **Board rules** (`Plans/tracker-matching-rules.md`
//! §4.1–4.2), toolkit-free: the rule list's rows and the edits it saves as
//! they're made, the rule builder's draft ([`draft`]), the values its
//! pickers offer, and the live preview. The desktop app's Issues page draws
//! them (the TUI's comes with `tmr-settings-tui`).
//!
//! ```text
//!  Board rules                                         38 issues on the board
//!  An issue is on the board when it matches any rule below, unless an
//!  exclude rule matches it.
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ ( ●) My work           assignee is me and label has none of …   24 ⋯ │
//!  │                        New issues get: assigned to you  ★            │
//!  │ ( ●) Private  Exclude  label is private                  hides 2  ⋯ │
//!  │ (○ ) Q1 experiment     label is experiment                   (5)  ⋯ │
//!  └──────────────────────────────────────────────────────────────────────┘
//!  [+ Add rule]  [+ Add exclude rule]          3 issues match more than one
//! ```
//!
//! Rules live in the connected tracker's block (`issue_tracker.github.rules`
//! or `issue_tracker.linear.rules`, the user's decision U1). The list saves
//! itself on each change (turn on or off, move, duplicate, delete) and the
//! builder on Save, each through [`TrackerService::rules`] where the project
//! lives: it validates, refuses a save whose touched rule names something the
//! tracker doesn't have, and writes through `tracker_config::write_board_rules`
//! (comment-preserving). An edit is shown at once and put back when its save
//! is refused.
//!
//! [`TrackerService::rules`]: super::tracker::TrackerService::rules

pub mod draft;
#[doc(hidden)]
pub mod fixture;

use serde::{Deserialize, Serialize};
use shelbi_core::matching::{
    self as matching, creation_rule, describe_attrs, describe_condition, BoardRule, CreationRule, RuleCount,
    RulePreview, RulesPreview,
};
use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig};

pub use draft::{Join, Op, RuleBuilder, RuleDraft};

/// The words both clients show.
pub mod copy {
    pub const TITLE: &str = "Board rules";
    pub const HELP: &str =
        "An issue is on the board when it matches any rule below, unless an exclude rule matches it.";
    pub const ADD: &str = "Add rule";
    pub const ADD_EXCLUDE: &str = "Add exclude rule";
    pub const EXCLUDE_CHIP: &str = "Exclude";
    pub const NEW_ISSUES_STAR: &str = "New issues ★";
    pub const EDIT: &str = "Edit…";
    pub const DUPLICATE: &str = "Duplicate";
    pub const TURN_OFF: &str = "Turn off";
    pub const TURN_ON: &str = "Turn on";
    pub const MOVE_UP: &str = "Move up";
    pub const MOVE_DOWN: &str = "Move down";
    pub const DELETE: &str = "Delete";
    pub const DELETE_CONFIRM: &str = "Delete rule";
    pub const SAVING: &str = "Saving…";
    pub const COUNTING: &str = "Counting…";
    /// The builder's titles.
    pub const NEW_RULE: &str = "New rule";
    pub const NEW_EXCLUDE_RULE: &str = "New exclude rule";
    pub const EDIT_RULE: &str = "Edit rule";
    pub const EDIT_EXCLUDE_RULE: &str = "Edit exclude rule";
    pub const BUILDER_HELP: &str = "Which issues this rule brings onto the board.";
    pub const BUILDER_HELP_EXCLUDE: &str = "Which issues this rule keeps off the board, whatever else matches them.";
    pub const NAME: &str = "Name";
    pub const KIND: &str = "Kind";
    pub const INCLUDE: &str = "Include";
    pub const EXCLUDE: &str = "Exclude";
    pub const ON: &str = "On";
    pub const MATCH: &str = "Match";
    pub const OF_THESE: &str = "of these";
    pub const ADD_CONDITION: &str = "Add condition";
    pub const ADD_GROUP: &str = "Add group";
    pub const EVERY_ISSUE: &str = "No conditions: the rule matches every open issue.";
    pub const ATTRS: &str = "For issues this rule brings in";
    pub const WORKFLOW: &str = "Workflow (issues Shelbi didn't create)";
    pub const REQUIRE_REVIEW: &str = "Require review before work starts";
    pub const ASSIGNED_ONLY: &str = "Only issues assigned to me";
    pub const PROJECT_DEFAULT: &str = "Project default";
    pub const YES: &str = "Yes";
    pub const NO: &str = "No";
    pub const EDIT_AS_YAML: &str = "Edit as YAML";
    pub const SAVE: &str = "Save";
    pub const CANCEL: &str = "Cancel";
    pub const PICK_VALUE: &str = "Add…";
    pub const TOO_DEEP: &str =
        "This rule nests groups deeper than the builder shows. Edit it as YAML to change its conditions.";
    /// The note while a Linear project is on the older filters, and what the
    /// save that turns them into rules says.
    pub const OLDER_FILTERS: &str = "This board uses Linear filters from before board rules.";
    pub const OLDER_FILTERS_SAVED: &str =
        "The older Linear filters are now saved as board rules. Shelbi 0.17 and earlier don't read rules, so update Shelbi wherever this project file is shared.";
    pub const GRANT_TITLE: &str = "GitHub Projects need the read:project permission.";
    pub const GRANT_BODY: &str =
        "Shelbi's GitHub login can't read Projects yet, so the Project condition is hidden. Grant access runs `gh auth refresh -s read:project`; finish it in the terminal, then check again.";
    pub const GRANT: &str = "Grant access";
    pub const CHECK_AGAIN: &str = "Check again";
    pub const GRANT_COMMAND: &str = "gh auth refresh -h github.com -s read:project";
}

/// One request to the project's rules service, run where the project lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesRequest {
    /// Validate and write `rules` as the connected tracker's rule list.
    /// `touched` names the rule the edit is about: its problems refuse the
    /// save (an unknown label, a duplicate name); problems elsewhere are only
    /// reported.
    Save { rules: Vec<BoardRule>, touched: Option<String> },
    /// Count `rules` over the open issues in scope; with `rule`, also that
    /// rule's own count and sample (the builder's preview).
    Preview { rules: Vec<BoardRule>, rule: Option<usize>, sample: usize },
    /// The values the builder's pickers offer.
    Choices,
}

/// The rules service's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesReply {
    Saved(Result<Saved, String>),
    Preview(Result<PreviewAnswer, String>),
    Choices(Result<RuleChoices, String>),
}

/// A save that was written, with the problems it was written with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The project file written.
    pub file: String,
    /// Problems with other rules than the one saved (shown, not refused).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A preview: the list's counts, and the asked rule's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewAnswer {
    pub list: RulesPreview,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<RulePreview>,
    /// The scope was read up to a cap: counts are floors ("250+").
    #[serde(default)]
    pub capped: bool,
    /// Where the issues came from ("the last board read", "GitHub, read
    /// now").
    #[serde(default)]
    pub source: String,
    /// What the rules' names resolved to (for "New issues get").
    #[serde(default)]
    pub resolution: shelbi_core::matching::Resolution,
}

/// One value a picker offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceItem {
    /// What the rule records (a label's name, a login).
    pub value: String,
    /// How the row reads (a user's display name).
    pub label: String,
    /// A label's color, `rrggbb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl ChoiceItem {
    pub fn named(value: impl Into<String>) -> Self {
        let value = value.into();
        ChoiceItem { label: value.clone(), value, color: None }
    }
}

/// Whether the GitHub login can read Projects (`read:project`, U6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectsAccess {
    /// Not a GitHub board, or not known.
    #[default]
    NotApplicable,
    Granted,
    /// The token lacks `read:project`: the Project field is hidden and
    /// Grant access offered.
    Missing,
}

/// The values the builder's pickers list: the tracker's real labels, users,
/// projects and so on, and the project's statuses and workflows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleChoices {
    #[serde(default)]
    pub labels: Vec<ChoiceItem>,
    #[serde(default)]
    pub users: Vec<ChoiceItem>,
    #[serde(default)]
    pub projects: Vec<ChoiceItem>,
    #[serde(default)]
    pub milestones: Vec<ChoiceItem>,
    #[serde(default)]
    pub types: Vec<ChoiceItem>,
    #[serde(default)]
    pub statuses: Vec<ChoiceItem>,
    #[serde(default)]
    pub workflows: Vec<String>,
    #[serde(default)]
    pub projects_access: ProjectsAccess,
    /// Lists that didn't load, in words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// One row of the rule list, as both clients draw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    pub name: String,
    pub enabled: bool,
    pub exclude: bool,
    /// The condition in words ("Assignee is me and label has none of
    /// wontfix").
    pub summary: String,
    /// What it sets ("workflow bugfix · review before an agent starts").
    pub attrs: Option<String>,
    /// "New issues get: assigned to you" for the rule new issues are created
    /// under ([`Self::creates`]).
    pub creation: Option<String>,
    /// New issues are created under this rule by default.
    pub creates: bool,
    /// Its count: "24", "hides 2", "(5)" for a rule that is off; `None`
    /// before a preview.
    pub count: Option<String>,
    /// Why the rule is broken ("names label `x`, which doesn't exist").
    pub broken: Option<String>,
    /// The broken rule is ignored by the board (an exclude rule, U10).
    pub ignored: bool,
}

/// An edit to the list (a row's menu, its switch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListEdit {
    Toggle(usize),
    MoveUp(usize),
    MoveDown(usize),
    Duplicate(usize),
    Delete(usize),
}

/// Where a list's preview read stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Counts {
    #[default]
    Idle,
    Loading,
    Loaded(Box<PreviewAnswer>),
    Failed(String),
}

/// The rule list: the connected tracker's rules as last read, the edit being
/// saved, and the counts.
#[derive(Debug, Clone, Default)]
pub struct BoardRulesList {
    backend: Option<IssueTrackerBackend>,
    /// The rules shown: as read, with an edit in flight applied.
    rules: Vec<BoardRule>,
    /// The rules as last read (an edit refused puts these back).
    saved: Vec<BoardRule>,
    /// A save is running.
    saving: bool,
    /// Why the last edit wasn't saved.
    error: Option<String>,
    /// What the last save was written with.
    warnings: Vec<String>,
    counts: Counts,
    /// Ask for counts again (the rules changed).
    counts_due: bool,
    /// The board's scope in words ("jlong/shelbi", "ENG").
    scope: String,
    /// The rules shown are (or are narrowed by) Linear's older filters: the
    /// first edit saves them as rules.
    older_filters: bool,
}

impl BoardRulesList {
    /// The connection was read (or read again). Rules show for a GitHub or
    /// Linear connection only.
    pub fn load(&mut self, cfg: &IssueTrackerConfig) {
        let (backend, rules, scope) = match cfg.backend {
            IssueTrackerBackend::Github => match &cfg.github {
                Some(g) => (Some(cfg.backend), g.rules.clone(), g.repo.clone()),
                None => (None, Vec::new(), String::new()),
            },
            IssueTrackerBackend::Linear => match &cfg.linear {
                Some(l) => (Some(cfg.backend), l.effective_rules(), l.team.clone()),
                None => (None, Vec::new(), String::new()),
            },
            _ => (None, Vec::new(), String::new()),
        };
        let changed = backend != self.backend || rules != self.saved;
        self.backend = backend;
        self.scope = scope;
        self.older_filters = cfg.has_legacy_filters();
        self.saved = rules.clone();
        if !self.saving {
            self.rules = rules;
        }
        if changed {
            self.counts_due = backend.is_some();
        }
    }

    /// The board the rules are for; `None` for the local board.
    pub fn backend(&self) -> Option<IssueTrackerBackend> {
        self.backend
    }

    /// Whether the section shows (a GitHub or Linear connection).
    pub fn shown(&self) -> bool {
        self.backend.is_some()
    }

    pub fn rules(&self) -> &[BoardRule] {
        &self.rules
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn counts(&self) -> &Counts {
        &self.counts
    }

    /// The scope in words, for the empty list's line.
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// The note above the list while the project is on Linear's older filters:
    /// its title ([`copy::OLDER_FILTERS`]) and what editing the rules means
    /// for a Shelbi that doesn't read them.
    pub fn older_filters_note(&self) -> Option<(&'static str, String)> {
        self.older_filters.then(|| {
            let detail = format!(
                "They still work, and are shown here as rules. Changing the rules saves them that way. Shelbi 0.17 and \
                 earlier don't read rules, so anyone still on those versions who shares this project file would then \
                 see every open issue in {}.",
                self.scope
            );
            (copy::OLDER_FILTERS, detail)
        })
    }

    /// The line under an empty list (or one whose include rules are all
    /// off).
    pub fn empty_line(&self) -> Option<String> {
        if self.rules.iter().any(BoardRule::is_active_include) {
            return None;
        }
        let scope = if self.scope.is_empty() { "the tracker".to_string() } else { self.scope.clone() };
        Some(if self.rules.is_empty() {
            format!("No rules: every open issue in {scope} is on the board.")
        } else {
            format!("No include rule is on: every open issue in {scope} is on the board, except what an exclude rule hides.")
        })
    }

    /// The header's count: "38 issues on the board".
    pub fn total_line(&self) -> Option<String> {
        let Counts::Loaded(p) = &self.counts else { return None };
        let plus = if p.capped { "+" } else { "" };
        Some(format!("{}{plus} {} on the board", p.list.on_board, plural(p.list.on_board, "issue")))
    }

    /// The footer's overlap: "3 issues match more than one rule".
    pub fn overlap_line(&self) -> Option<String> {
        let Counts::Loaded(p) = &self.counts else { return None };
        (p.list.overlap > 0).then(|| {
            let verb = if p.list.overlap == 1 { "matches" } else { "match" };
            format!("{} {} {verb} more than one rule", p.list.overlap, plural(p.list.overlap, "issue"))
        })
    }

    /// The rows, in list order.
    pub fn rows(&self) -> Vec<RuleRow> {
        let backend = self.backend.unwrap_or(IssueTrackerBackend::Github);
        let loaded = match &self.counts {
            Counts::Loaded(p) => Some(p),
            _ => None,
        };
        let res = loaded.map(|p| p.resolution.clone()).unwrap_or_default();
        let creates = match creation_rule(&self.rules, &res, backend) {
            CreationRule::Rule(rule, creation) => Some((rule.name.clone(), creation.summary())),
            _ => None,
        };
        self.rules
            .iter()
            .map(|rule| {
                let count = loaded
                    .and_then(|p| p.list.rules.iter().find(|c| c.name == rule.name))
                    .map(|c| count_text(c, loaded.is_some_and(|p| p.capped)));
                let broken = loaded
                    .and_then(|p| p.list.rules.iter().find(|c| c.name == rule.name))
                    .and_then(|c| c.broken.first().cloned());
                let is_default = creates.as_ref().is_some_and(|(n, _)| *n == rule.name);
                RuleRow {
                    name: rule.name.clone(),
                    enabled: rule.enabled,
                    exclude: rule.exclude,
                    summary: sentence(&describe_condition(&rule.matcher)),
                    attrs: describe_attrs(rule).map(|a| sentence(&a)),
                    creation: creates
                        .as_ref()
                        .filter(|_| is_default)
                        .and_then(|(_, s)| (!s.is_empty()).then(|| format!("New issues get: {s}"))),
                    creates: is_default,
                    count,
                    ignored: broken.is_some() && rule.exclude && rule.enabled,
                    broken,
                }
            })
            .collect()
    }

    /// Apply `edit` (shown at once) and return the save to run, or `None`
    /// when it changes nothing (the first rule up) or a save is running.
    pub fn edit(&mut self, edit: ListEdit) -> Option<RulesRequest> {
        if self.saving || !self.shown() {
            return None;
        }
        let name = |i: usize| self.rules.get(i).map(|r| r.name.clone());
        let result = match edit {
            ListEdit::Toggle(i) => {
                let n = name(i)?;
                let on = !self.rules[i].enabled;
                matching::set_rule_enabled(&self.rules, &n, on).map(|r| (r, Some(n)))
            }
            ListEdit::MoveUp(i) => {
                if i == 0 {
                    return None;
                }
                let (n, above) = (name(i)?, name(i - 1)?);
                matching::move_rule(&self.rules, &n, &matching::RulePosition::Before(above)).map(|r| (r, None))
            }
            ListEdit::MoveDown(i) => {
                let (n, below) = (name(i)?, name(i + 1)?);
                matching::move_rule(&self.rules, &n, &matching::RulePosition::After(below)).map(|r| (r, None))
            }
            ListEdit::Duplicate(i) => {
                let n = name(i)?;
                let copy = copy_name(&self.rules, &n);
                matching::copy_rule(&self.rules, &n, &copy).map(|r| (r, Some(copy)))
            }
            ListEdit::Delete(i) => {
                let n = name(i)?;
                matching::remove_rule(&self.rules, &n).map(|r| (r, None))
            }
        };
        match result {
            Ok((rules, touched)) => Some(self.save(rules, touched)),
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    /// Show `rules` and return the save that writes them (the builder's
    /// Save lands here too, through [`RuleBuilder::save`]).
    pub fn save(&mut self, rules: Vec<BoardRule>, touched: Option<String>) -> RulesRequest {
        self.rules = rules.clone();
        self.saving = true;
        self.error = None;
        RulesRequest::Save { rules, touched }
    }

    /// A save's answer. A refusal puts the rules back as they were read.
    pub fn saved(&mut self, result: Result<Saved, String>) {
        self.saving = false;
        match result {
            Ok(saved) => {
                self.warnings = saved.warnings;
                self.error = None;
                // The filters went into the rules just written.
                self.older_filters &= self.rules == self.saved;
                self.saved = self.rules.clone();
                self.counts_due = true;
            }
            Err(e) => {
                self.rules = self.saved.clone();
                self.error = Some(e);
            }
        }
    }

    /// The counts' read, when due: run it with the service and answer with
    /// [`Self::counted`].
    pub fn counts_due(&mut self) -> Option<RulesRequest> {
        if !self.counts_due || !self.shown() || self.saving {
            return None;
        }
        self.counts_due = false;
        if !matches!(self.counts, Counts::Loaded(_)) {
            self.counts = Counts::Loading;
        }
        Some(RulesRequest::Preview { rules: self.rules.clone(), rule: None, sample: 0 })
    }

    pub fn counted(&mut self, result: Result<PreviewAnswer, String>) {
        self.counts = match result {
            Ok(p) => Counts::Loaded(Box::new(p)),
            Err(e) => Counts::Failed(e),
        };
    }

    /// Delete's confirm: what deleting the rule at `i` takes off the board.
    pub fn delete_body(&self, i: usize) -> String {
        let Some(rule) = self.rules.get(i) else { return String::new() };
        let count = match &self.counts {
            Counts::Loaded(p) => p.list.rules.iter().find(|c| c.name == rule.name).map(|c| c.only_this),
            _ => None,
        };
        match count {
            Some(n) if n > 0 && rule.is_active_include() => format!(
                "{} brings {n} {} onto the board that no other rule does; {} leave the board.",
                rule.name,
                plural(n, "issue"),
                if n == 1 { "it will" } else { "they'll" }
            ),
            _ if rule.is_active_exclude() => {
                format!("Issues {} hides come back onto the board if another rule matches them.", rule.name)
            }
            _ => format!("{} is removed from the board rules.", rule.name),
        }
    }

    /// A builder for a new rule (`exclude` for Add exclude rule).
    pub fn new_rule(&self, exclude: bool) -> RuleBuilder {
        let base = if exclude { "New exclude rule" } else { "New rule" };
        let name = unique_name(&self.rules, base);
        let rule = if exclude {
            BoardRule::exclude(name, Default::default())
        } else {
            BoardRule::include(name, Default::default())
        };
        RuleBuilder::new(self.backend.unwrap_or(IssueTrackerBackend::Github), self.rules.clone(), None, rule)
    }

    /// A builder for the rule at `i`.
    pub fn edit_rule(&self, i: usize) -> Option<RuleBuilder> {
        let rule = self.rules.get(i)?.clone();
        Some(RuleBuilder::new(
            self.backend.unwrap_or(IssueTrackerBackend::Github),
            self.rules.clone(),
            Some(i),
            rule,
        ))
    }
}

/// A count's words on a row.
fn count_text(c: &RuleCount, capped: bool) -> String {
    let plus = if capped { "+" } else { "" };
    if !c.enabled {
        format!("({}{plus})", c.matches)
    } else if c.exclude {
        format!("hides {}{plus}", c.effective)
    } else {
        format!("{}{plus}", c.effective)
    }
}

/// `word`, plural unless `n` is 1.
pub fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// `text` with its first letter capitalized.
pub fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `base`, or `base 2`, `base 3`… whichever no rule has (case-insensitive).
pub fn unique_name(rules: &[BoardRule], base: &str) -> String {
    let taken = |n: &str| rules.iter().any(|r| r.name.trim().eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
}

/// The name Duplicate gives a copy of `name`: "My work copy", "My work copy
/// 2"…
pub fn copy_name(rules: &[BoardRule], name: &str) -> String {
    unique_name(rules, &format!("{} copy", name.trim()))
}

#[cfg(test)]
mod tests;
