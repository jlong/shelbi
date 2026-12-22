//! `shelbi tracker rules …`: a project's board rules from the command line
//! (`Plans/tracker-matching-rules.md` §4.5).
//!
//! The rules live in the live tracker's connection block
//! (`issue_tracker.github.rules` or `issue_tracker.linear.rules`, decision
//! U1). Every write goes through [`shelbi_state::tracker_config::write_board_rules`],
//! which keeps the file's comments and each untouched rule's text; before it
//! writes, the rule being written is validated and, on GitHub, its names are
//! checked against the repository (an unknown label is refused, with a
//! suggestion). After a write the new match count is printed from the last
//! board read, so no request is spent on it. `rules test` previews a rule list
//! (the saved one, or a draft file) without saving it.
//!
//! The tracker-backed `config lint` codes come from here too
//! ([`reference_diagnostics`]): unknown or ambiguous names, the projects scope,
//! no rule able to hold a new issue. They need GitHub's name check, which is
//! used when it is fresh, made when it isn't, and reported as a warning saying
//! it couldn't be checked when GitHub can't be reached (or with `--offline`).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use shelbi_core::matching::{
    self, check_references, creation_rule, derive_creation, describe_attrs, describe_condition, find_rule,
    preview_rule, preview_rules, rule_kind, validate_rules, BoardRule, CreationRule, DiagnosticLevel, Field,
    FlagKind, PreviewIssue, Resolution, RuleDiagnostic, RuleFlags, RulePosition, RulesContext, RulesPreview,
};
use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, Project, StatusCategory};
use shelbi_state::board_rules::{self as br, GithubRulesCache, ScanRow};
use shelbi_state::tracker_config::{board_rules, rules_block, write_board_rules};

use super::require_project;

/// `writeln!` to the command's output, ignoring a closed stdout.
macro_rules! say {
    ($out:expr) => {{
        let _ = writeln!($out);
    }};
    ($out:expr, $($arg:tt)*) => {{
        let _ = writeln!($out, $($arg)*);
    }};
}

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub enum Format {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Subcommand)]
pub enum RulesCmd {
    /// List the rules in order: on or off, include or exclude, how many open
    /// issues each matches (from the last board read), and what it matches.
    List {
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Show one rule: its YAML, what it matches in words, what it gives its
    /// issues, and what new issues created under it get.
    Show {
        name: String,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Add a rule built from flags. Flags are ANDed (`--any` ORs them);
    /// anything richer goes through `edit` or the YAML.
    #[command(after_long_help = ADD_HELP)]
    Add(Box<AddArgs>),
    /// Edit a rule's YAML in $EDITOR (or replace it with `--from FILE`, `-`
    /// for stdin). It is checked before it is saved.
    Edit {
        name: String,
        /// Read the rule's new YAML from this file (`-` for stdin) instead of
        /// opening an editor.
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
    },
    /// Turn a rule on.
    On { name: String },
    /// Turn a rule off: it stays in the list but matches nothing.
    Off { name: String },
    /// Move a rule. Order decides which rule supplies a workflow or agent
    /// rules, and which rule new issues are created under; it never changes
    /// what is on the board.
    Mv {
        name: String,
        #[command(flatten)]
        to: MoveTo,
    },
    /// Rename a rule.
    Rename { name: String, new_name: String },
    /// Copy a rule under a new name, just after it.
    Cp { name: String, new_name: String },
    /// Remove a rule.
    Rm { name: String },
    /// Preview the rules without saving: how many open issues each rule
    /// matches, how many are on the board, how many more than one rule brings
    /// in, and a sample. With a rule name, that rule on its own.
    Test {
        /// Preview just this rule.
        name: Option<String>,
        /// Preview the rules in this YAML file (a list of rules, one rule, or
        /// a document with `rules:`) instead of the saved ones. `-` reads
        /// stdin.
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// How many issues to list.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Read the open issues from the tracker now instead of the last
        /// board read.
        #[arg(long)]
        refresh: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
}

const ADD_HELP: &str = "\
Examples:
  shelbi tracker rules add \"My work\" --assignee me --no-label wontfix
  shelbi tracker rules add Triage --assignee unassigned --label needs-triage --require-review
  shelbi tracker rules add \"Bugs from support\" --all-labels bug,from-support --workflow bugfix
  shelbi tracker rules add Private --exclude --label private
  shelbi tracker rules add \"Shelbi work\" --any --label shelbi --assignee me

Values: `me` is the connected account; `--assignee unassigned` / `anyone`;
`--tracker-project none` / `any` (and the same for --milestone and --type) test
whether the field is set at all.";

#[derive(Debug, Args)]
pub struct AddArgs {
    /// The rule's name (unique in the project, case doesn't count).
    pub name: String,
    /// An exclude rule: what it matches is never on the board.
    #[arg(long)]
    pub exclude: bool,
    /// Match when any one flag matches, instead of all of them.
    #[arg(long)]
    pub any: bool,
    /// Has this label (repeat for "any of").
    #[arg(long, value_name = "LABEL")]
    pub label: Vec<String>,
    /// Has all of these labels (comma-separated).
    #[arg(long, value_name = "LABEL,..", value_delimiter = ',')]
    pub all_labels: Vec<String>,
    /// Doesn't have this label (repeatable).
    #[arg(long, value_name = "LABEL")]
    pub no_label: Vec<String>,
    /// Assigned to: me, unassigned, anyone, or a user (repeat for "any of").
    #[arg(long, value_name = "WHO")]
    pub assignee: Vec<String>,
    /// Not assigned to this user (repeatable; `me` works).
    #[arg(long, value_name = "WHO")]
    pub no_assignee: Vec<String>,
    /// Opened by: me or a user (repeat for "any of").
    #[arg(long, value_name = "WHO")]
    pub author: Vec<String>,
    /// In this tracker project (a GitHub Project or a Linear project; repeat
    /// for "any of"; `none` / `any`).
    #[arg(long, value_name = "PROJECT")]
    pub tracker_project: Vec<String>,
    /// Not in this tracker project (repeatable).
    #[arg(long, value_name = "PROJECT")]
    pub no_tracker_project: Vec<String>,
    /// In this Linear team (repeatable).
    #[arg(long, value_name = "TEAM")]
    pub team: Vec<String>,
    /// In this milestone (`none` / `any`).
    #[arg(long, value_name = "MILESTONE")]
    pub milestone: Option<String>,
    /// In this status (repeat for "any of").
    #[arg(long, value_name = "STATUS")]
    pub status: Vec<String>,
    /// Not in this status (repeatable).
    #[arg(long, value_name = "STATUS")]
    pub no_status: Vec<String>,
    /// Of this GitHub issue type (`none` / `any`).
    #[arg(long = "type", value_name = "TYPE")]
    pub issue_type: Option<String>,
    /// This Linear priority: urgent, high, medium, low or none.
    #[arg(long, value_name = "PRIORITY", conflicts_with = "priority_at_least")]
    pub priority: Option<String>,
    /// This Linear priority or more urgent.
    #[arg(long, value_name = "PRIORITY")]
    pub priority_at_least: Option<String>,
    /// In this Linear cycle: current, next, previous, none, any, or a number.
    #[arg(long, value_name = "CYCLE")]
    pub cycle: Option<String>,
    /// The workflow for its issues that carry no Shelbi workflow yet.
    #[arg(long, value_name = "WORKFLOW")]
    pub workflow: Option<String>,
    /// Its issues need review before an agent starts them.
    #[arg(long, conflicts_with = "no_require_review")]
    pub require_review: bool,
    /// Its issues don't need review before an agent starts them.
    #[arg(long)]
    pub no_require_review: bool,
    /// Agents take only its issues that are assigned to you.
    #[arg(long, conflicts_with = "no_assigned_only")]
    pub assigned_only: bool,
    /// Agents may take its issues even when unassigned.
    #[arg(long)]
    pub no_assigned_only: bool,
    #[command(flatten)]
    pub at: AddAt,
    /// Add it turned off.
    #[arg(long)]
    pub off: bool,
}

/// Where `add` puts the rule (the end by default).
#[derive(Debug, Args, Default)]
#[group(multiple = false)]
pub struct AddAt {
    /// First in the list.
    #[arg(long)]
    pub first: bool,
    /// Just before this rule.
    #[arg(long, value_name = "RULE")]
    pub before: Option<String>,
    /// Just after this rule.
    #[arg(long, value_name = "RULE")]
    pub after: Option<String>,
}

impl AddAt {
    fn position(&self) -> RulePosition {
        if self.first {
            RulePosition::First
        } else if let Some(r) = &self.before {
            RulePosition::Before(r.clone())
        } else if let Some(r) = &self.after {
            RulePosition::After(r.clone())
        } else {
            RulePosition::Last
        }
    }
}

/// Where `mv` puts the rule.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct MoveTo {
    /// First in the list.
    #[arg(long)]
    pub first: bool,
    /// Last in the list.
    #[arg(long)]
    pub last: bool,
    /// Just before this rule.
    #[arg(long, value_name = "RULE")]
    pub before: Option<String>,
    /// Just after this rule.
    #[arg(long, value_name = "RULE")]
    pub after: Option<String>,
}

impl MoveTo {
    fn position(&self) -> RulePosition {
        if self.first {
            RulePosition::First
        } else if let Some(r) = &self.before {
            RulePosition::Before(r.clone())
        } else if let Some(r) = &self.after {
            RulePosition::After(r.clone())
        } else {
            RulePosition::Last
        }
    }
}

impl AddArgs {
    /// The rule these flags describe.
    fn rule(&self) -> Result<BoardRule> {
        let mut flags = RuleFlags::new(self.any);
        flags.push(Field::Label, FlagKind::Any, self.label.iter().cloned());
        flags.push(Field::Label, FlagKind::All, self.all_labels.iter().map(|s| s.trim().to_string()));
        flags.push(Field::Label, FlagKind::None, self.no_label.iter().cloned());
        flags.push(Field::Assignee, FlagKind::Any, self.assignee.iter().cloned());
        flags.push(Field::Assignee, FlagKind::None, self.no_assignee.iter().cloned());
        flags.push(Field::Author, FlagKind::Any, self.author.iter().cloned());
        flags.push(Field::Project, FlagKind::Any, self.tracker_project.iter().cloned());
        flags.push(Field::Project, FlagKind::None, self.no_tracker_project.iter().cloned());
        flags.push(Field::Team, FlagKind::Any, self.team.iter().cloned());
        flags.push(Field::Milestone, FlagKind::Any, self.milestone.iter().cloned());
        flags.push(Field::Status, FlagKind::Any, self.status.iter().cloned());
        flags.push(Field::Status, FlagKind::None, self.no_status.iter().cloned());
        flags.push(Field::Type, FlagKind::Any, self.issue_type.iter().cloned());
        flags.push(Field::Priority, FlagKind::Any, self.priority.iter().cloned());
        flags.push(Field::Priority, FlagKind::AtLeast, self.priority_at_least.iter().cloned());
        flags.push(Field::Cycle, FlagKind::Any, self.cycle.iter().cloned());
        let matcher = flags.condition().map_err(|e| anyhow!(e))?;
        let mut rule = if self.exclude {
            BoardRule::exclude(self.name.trim(), matcher)
        } else {
            BoardRule::include(self.name.trim(), matcher)
        };
        rule.enabled = !self.off;
        rule.workflow = self.workflow.clone();
        rule.agent_rules.require_review = flag_pair(self.require_review, self.no_require_review);
        rule.agent_rules.assigned_only = flag_pair(self.assigned_only, self.no_assigned_only);
        if rule.exclude && (rule.workflow.is_some() || !rule.agent_rules.is_empty()) {
            bail!("an exclude rule hides issues, so it can't give them a workflow or agent rules");
        }
        Ok(rule)
    }
}

fn flag_pair(on: bool, off: bool) -> Option<bool> {
    match (on, off) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

pub fn run(project: Option<String>, cmd: RulesCmd) -> Result<()> {
    let project = require_project(project)?;
    let stdout = std::io::stdout();
    run_with(&project, cmd, &mut stdout.lock())
}

/// [`run`] for a resolved project, writing to `out`.
pub fn run_with(project: &str, cmd: RulesCmd, out: &mut dyn Write) -> Result<()> {
    let ctx = Ctx::load(project)?;
    match cmd {
        RulesCmd::List { format } => list(&ctx, format, out),
        RulesCmd::Show { name, format } => show(&ctx, &name, format, out),
        RulesCmd::Add(args) => {
            let rule = args.rule()?;
            let name = rule.name.clone();
            let rules = matching::add_rule(&ctx.rules, rule, &args.at.position()).map_err(|e| anyhow!(e))?;
            ctx.save(out, &rules, Some(&name), true, &format!("Added rule `{name}`"))
        }
        RulesCmd::Edit { name, from } => edit(&ctx, &name, from.as_deref(), out),
        RulesCmd::On { name } => {
            let rules = matching::set_rule_enabled(&ctx.rules, &name, true).map_err(|e| anyhow!(e))?;
            let name = ctx.canonical(&name);
            ctx.save(out, &rules, Some(&name), false, &format!("Turned on rule `{name}`"))
        }
        RulesCmd::Off { name } => {
            let rules = matching::set_rule_enabled(&ctx.rules, &name, false).map_err(|e| anyhow!(e))?;
            let name = ctx.canonical(&name);
            ctx.save(out, &rules, None, false, &format!("Turned off rule `{name}`"))
        }
        RulesCmd::Mv { name, to } => {
            let rules = matching::move_rule(&ctx.rules, &name, &to.position()).map_err(|e| anyhow!(e))?;
            let name = ctx.canonical(&name);
            let at = find_rule(&rules, &name).map(|i| i + 1).unwrap_or_default();
            ctx.save(out, &rules, None, false, &format!("Moved rule `{name}` to {}", place(at, rules.len())))
        }
        RulesCmd::Rename { name, new_name } => {
            let rules = matching::rename_rule(&ctx.rules, &name, &new_name).map_err(|e| anyhow!(e))?;
            let old = ctx.canonical(&name);
            let new_name = new_name.trim();
            ctx.save(out, &rules, None, false, &format!("Renamed rule `{old}` to `{new_name}`"))
        }
        RulesCmd::Cp { name, new_name } => {
            let rules = matching::copy_rule(&ctx.rules, &name, &new_name).map_err(|e| anyhow!(e))?;
            let old = ctx.canonical(&name);
            let new_name = new_name.trim().to_string();
            ctx.save(out, &rules, Some(&new_name), false, &format!("Copied rule `{old}` to `{new_name}`"))
        }
        RulesCmd::Rm { name } => {
            let rules = matching::remove_rule(&ctx.rules, &name).map_err(|e| anyhow!(e))?;
            let name = ctx.canonical(&name);
            ctx.save(out, &rules, None, false, &format!("Removed rule `{name}`"))
        }
        RulesCmd::Test { name, file, limit, refresh, format } => {
            test(&ctx, name.as_deref(), file.as_deref(), limit, refresh, format, out)
        }
    }
}

/// "2nd of 4", "first", "last".
fn place(at: usize, of: usize) -> String {
    match at {
        1 => "first".into(),
        n if n == of => "last".into(),
        n => format!("{} of {of}", ordinal(n)),
    }
}

fn ordinal(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// The project a rules command works on.
struct Ctx {
    project: String,
    config: Project,
    backend: IssueTrackerBackend,
    rules: Vec<BoardRule>,
}

impl Ctx {
    fn load(project: &str) -> Result<Ctx> {
        let config = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
        rules_block(&config.issue_tracker).map_err(|e| anyhow!(e))?;
        let backend = config.issue_tracker.backend;
        let rules = board_rules(&config.issue_tracker);
        Ok(Ctx { project: project.to_string(), config, backend, rules })
    }

    fn tracker(&self) -> &IssueTrackerConfig {
        &self.config.issue_tracker
    }

    /// The rule's name as written (for messages), or `name` itself.
    fn canonical(&self, name: &str) -> String {
        find_rule(&self.rules, name).map(|i| self.rules[i].name.clone()).unwrap_or_else(|_| name.trim().into())
    }

    /// Validate, check names (when `check_names`, for a rule with new names),
    /// write, and say what changed. Problems with `touched` (the rule being
    /// written) refuse the save; problems elsewhere are only shown.
    fn save(
        &self,
        out: &mut dyn Write,
        rules: &[BoardRule],
        touched: Option<&str>,
        check_names: bool,
        done: &str,
    ) -> Result<()> {
        let workflows = workflow_ids(&self.project);
        let terminal = terminal_statuses(&self.project);
        let rctx = RulesContext {
            backend: self.backend,
            workflows: workflows.as_deref(),
            terminal_statuses: terminal.as_deref(),
        };
        let mut diags = validate_rules(rules, &rctx);
        let mut notes: Vec<String> = Vec::new();
        if self.backend == IssueTrackerBackend::Linear {
            // Rules beside the older `linear.project/label/assignee` filters:
            // the filters still narrow every include rule until they're moved
            // into a rule (`rules.legacy-and-rules`).
            let mut cfg = self.tracker().clone();
            if let Some(linear) = cfg.linear.as_mut() {
                linear.rules = rules.to_vec();
            }
            diags.extend(
                cfg.rule_diagnostics(None, None)
                    .into_iter()
                    .filter(|d| d.code == "rules.legacy-and-rules")
                    .map(|d| RuleDiagnostic { level: DiagnosticLevel::Warning, ..d }),
            );
        }
        if let (Some(_), IssueTrackerBackend::Github) = (touched, self.backend) {
            let check = if check_names { Check::Live } else { Check::CacheOnly };
            let names = github_names(&self.project, self.tracker(), rules, check);
            if let Some(reason) = &names.unchecked {
                if check_names && !matching::rule_names(rules).is_empty() {
                    notes.push(format!("couldn't check the names against GitHub ({reason}); saved without checking"));
                }
            }
            diags.extend(check_references(rules, &names.res, self.backend).into_iter().map(|mut d| {
                if d.code == "rules.reference-unknown" {
                    if let Some(s) = names.suggestion(&d.message) {
                        d.message.push_str(&format!(". Did you mean `{s}`?"));
                    }
                }
                d
            }));
        }
        let is_touched = |d: &RuleDiagnostic| {
            touched.is_some_and(|t| d.rule.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(t)))
        };
        let refusals: Vec<&RuleDiagnostic> =
            diags.iter().filter(|d| d.level == DiagnosticLevel::Error && is_touched(d)).collect();
        if !refusals.is_empty() {
            let lines: Vec<String> = refusals.iter().map(|d| format!("  {}", d.message)).collect();
            bail!("not saved:\n{}", lines.join("\n"));
        }
        let path = write_board_rules(&self.project, rules).map_err(|e| anyhow!(e))?;
        say!(out, "{done} in {}.", path.display());
        for d in diags.iter().filter(|d| d.level != DiagnosticLevel::Hint) {
            let level = if d.level == DiagnosticLevel::Error { "error" } else { "warning" };
            say!(out, "  {level}: {}", d.message);
        }
        for n in notes {
            say!(out, "  note: {n}");
        }
        if let Some(line) = self.board_line(rules) {
            say!(out, "{line}");
        }
        Ok(())
    }

    /// "On the board: 12 of 40 open issues (from the last board read)", or
    /// `None` when there is no board read to count from.
    fn board_line(&self, rules: &[BoardRule]) -> Option<String> {
        let rows = cached_rows(&self.project, self.tracker(), rules)?;
        let res = self.resolution(rules, &rows, Check::CacheOnly);
        let issues = preview_issues(&rows);
        let p = preview_rules(rules, &issues.iter().map(PreviewOwned::as_issue).collect::<Vec<_>>(), &res, 0);
        Some(format!(
            "On the board: {} of {} open issues, by the last board read (the board updates on its next refresh).",
            p.on_board, p.scope
        ))
    }

    fn resolution(&self, rules: &[BoardRule], rows: &[ScanRow], check: Check) -> Resolution {
        match self.backend {
            IssueTrackerBackend::Github => github_names_with(&self.project, self.tracker(), rules, rows, check).res,
            _ => Resolution::default(),
        }
    }
}

/// The project's workflow ids (`rules.workflow-unknown`), when they read.
fn workflow_ids(project: &str) -> Option<Vec<String>> {
    shelbi_state::list_workflows(project).ok().map(|ws| ws.into_iter().map(|w| w.name).collect())
}

/// The ids and names of the project's finished statuses
/// (`rules.terminal-status`), when they read.
fn terminal_statuses(project: &str) -> Option<Vec<String>> {
    let statuses = shelbi_state::load_project_statuses(project).ok()?;
    Some(terminal_of(&statuses))
}

fn terminal_of(statuses: &shelbi_core::ProjectStatuses) -> Vec<String> {
    statuses
        .statuses
        .iter()
        .filter(|s| matches!(s.category, StatusCategory::Done | StatusCategory::Archived))
        .flat_map(|s| [s.id.clone(), s.name.clone()])
        .collect()
}

/// How a name check may be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The cached check when it covers the rules and is fresh, else ask
    /// GitHub (and write the answer back).
    Live,
    /// Only the cached check, whatever its age.
    CacheOnly,
}

/// The names rules use, as GitHub knows them.
struct GithubNames {
    res: Resolution,
    /// Why the names couldn't be checked against GitHub now (offline, an
    /// error, `--offline` with no fresh check). The resolution then comes from
    /// an older check, or treats every name as known.
    unchecked: Option<String>,
    /// Names the scan has seen, for "did you mean".
    known: Vec<(Field, String)>,
}

impl GithubNames {
    /// The closest known name to the one an unknown-reference message quotes.
    fn suggestion(&self, message: &str) -> Option<String> {
        let (field, name) = self.known_quoted(message)?;
        let candidates = self.known.iter().filter(|(f, _)| *f == field).map(|(_, n)| n.as_str());
        matching::closest(&name, candidates).filter(|c| !c.eq_ignore_ascii_case(&name)).map(str::to_string)
    }

    /// The field and name in "names label `wontfixx`, which doesn't exist".
    fn known_quoted(&self, message: &str) -> Option<(Field, String)> {
        let after = message.split("names ").nth(1)?;
        let (field, rest) = after.split_once(' ')?;
        let field = Field::from_key(field)?;
        let name = rest.split('`').nth(1)?;
        Some((field, name.to_string()))
    }
}

fn github_names(project: &str, tracker: &IssueTrackerConfig, rules: &[BoardRule], check: Check) -> GithubNames {
    let rows = cached_rows(project, tracker, rules).unwrap_or_default();
    github_names_with(project, tracker, rules, &rows, check)
}

fn github_names_with(
    project: &str,
    tracker: &IssueTrackerConfig,
    rules: &[BoardRule],
    rows: &[ScanRow],
    check: Check,
) -> GithubNames {
    let viewer = shelbi_state::board_index::read_board_index(project).and_then(|i| i.viewer_login);
    let known = known_names(rows);
    let Some(gh) = tracker.github.as_ref() else {
        return GithubNames { res: Resolution::default(), unchecked: Some("no GitHub repository".into()), known };
    };
    let store = shelbi_state::GitHubStore::new(project, gh.repo.clone()).with_rules(rules.to_vec());
    let cached = store.cached_board_rules_check();
    let fresh = |c: &GithubRulesCache| c.is_fresh_for(&gh.repo, rules, chrono::Utc::now()) && c.error.is_none();
    let (used, unchecked): (Option<GithubRulesCache>, Option<String>) = if matching::rule_names(rules).is_empty() {
        (cached, None)
    } else {
        match check {
            Check::Live => match store.board_rules_check() {
                Some(c) if c.error.is_none() => (Some(c), None),
                Some(c) => {
                    let reason = c.error.clone().unwrap_or_default();
                    (cached.filter(|c| c.error.is_none()), Some(short_error(&reason)))
                }
                None => (cached, None),
            },
            Check::CacheOnly => match cached {
                Some(c) if fresh(&c) => (Some(c), None),
                Some(c) if c.error.is_none() => {
                    let age = age_of(&c.checked_at);
                    (Some(c), Some(format!("the last name check is {age} old")))
                }
                _ => (None, Some("no name check yet".into())),
            },
        }
    };
    let res = br::github_resolution(rules, viewer.as_deref(), used.as_ref(), rows);
    GithubNames { res, unchecked, known }
}

/// The first line of an error, without `gh`'s noise.
fn short_error(e: &str) -> String {
    let line = e.lines().next().unwrap_or(e).trim();
    if line.chars().count() > 160 {
        format!("{}…", line.chars().take(160).collect::<String>())
    } else {
        line.to_string()
    }
}

/// "3 hours", from an RFC3339 time to now.
fn age_of(rfc3339: &str) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
        return "an unknown time".into();
    };
    let secs = chrono::Utc::now().signed_duration_since(at).num_seconds().max(0);
    match secs {
        s if s < 120 => format!("{s} seconds"),
        s if s < 7200 => format!("{} minutes", s / 60),
        s if s < 172_800 => format!("{} hours", s / 3600),
        s => format!("{} days", s / 86_400),
    }
}

/// Every name the scanned issues carry, by field.
fn known_names(rows: &[ScanRow]) -> Vec<(Field, String)> {
    let mut out: Vec<(Field, String)> = Vec::new();
    let mut add = |f: Field, n: &str| {
        if !n.starts_with("shelbi:") && !out.iter().any(|(g, m)| *g == f && m.eq_ignore_ascii_case(n)) {
            out.push((f, n.to_string()));
        }
    };
    for r in rows {
        for l in &r.facts.labels {
            add(Field::Label, &l.name);
        }
        for a in &r.facts.assignees {
            add(Field::Assignee, &a.name);
        }
        if let Some(a) = &r.facts.author {
            add(Field::Author, &a.name);
        }
        if let Some(m) = &r.facts.milestone {
            add(Field::Milestone, &m.name);
        }
        if let Some(t) = &r.facts.issue_type {
            add(Field::Type, &t.name);
        }
        for p in &r.facts.projects {
            add(Field::Project, &p.name);
        }
    }
    out
}

/// The open issues of the last board read, when it serves `rules` (GitHub).
fn cached_rows(project: &str, tracker: &IssueTrackerConfig, rules: &[BoardRule]) -> Option<Vec<ScanRow>> {
    let gh = tracker.github.as_ref().filter(|_| tracker.backend == IssueTrackerBackend::Github)?;
    let identity = shelbi_state::board_index::github_board_repo(&gh.repo);
    br::read_tracker_scan(project).filter(|s| s.serves(&identity, br::rules_use_projects(rules))).map(|s| s.issues)
}

/// A scan row as a preview reads it, with its `#number` reference.
struct PreviewOwned<'a> {
    row: &'a ScanRow,
    reference: String,
}

impl PreviewOwned<'_> {
    fn as_issue(&self) -> PreviewIssue<'_> {
        PreviewIssue {
            id: &self.row.issue.task.id,
            title: &self.row.issue.task.title,
            reference: &self.reference,
            facts: &self.row.facts,
        }
    }
}

/// The rows, numbered and in number order (the scan keeps no order).
fn preview_issues(rows: &[ScanRow]) -> Vec<PreviewOwned<'_>> {
    let mut out: Vec<PreviewOwned<'_>> =
        rows.iter().map(|row| PreviewOwned { row, reference: format!("#{}", row.number) }).collect();
    out.sort_by_key(|p| p.row.number);
    out
}

fn list(ctx: &Ctx, format: Format, out: &mut dyn Write) -> Result<()> {
    let rows = cached_rows(&ctx.project, ctx.tracker(), &ctx.rules);
    let res = ctx.resolution(&ctx.rules, rows.as_deref().unwrap_or_default(), Check::CacheOnly);
    let preview = rows.as_ref().map(|rows| {
        let issues = preview_issues(rows);
        preview_rules(&ctx.rules, &issues.iter().map(PreviewOwned::as_issue).collect::<Vec<_>>(), &res, 0)
    });
    let default = match creation_rule(&ctx.rules, &res, ctx.backend) {
        CreationRule::Rule(rule, _) => Some(rule.name.clone()),
        _ => None,
    };
    if format == Format::Json {
        let items: Vec<serde_json::Value> = ctx
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let count = preview.as_ref().map(|p| &p.rules[i]);
                json!({
                    "position": i + 1,
                    "name": r.name,
                    "enabled": r.enabled,
                    "exclude": r.exclude,
                    "match": r.matcher,
                    "summary": describe_condition(&r.matcher),
                    "workflow": r.workflow,
                    "agent_rules": r.agent_rules,
                    "matches": count.map(|c| c.matches),
                    "on_board": count.filter(|_| !r.exclude).map(|c| c.effective),
                    "hides": count.filter(|_| r.exclude).map(|c| c.effective),
                    "new_issues": default.as_deref() == Some(r.name.as_str()),
                })
            })
            .collect();
        let doc = json!({
            "project": ctx.project,
            "tracker": ctx.backend.to_string(),
            "rules": items,
            "open_issues": preview.as_ref().map(|p| p.scope),
            "on_board": preview.as_ref().map(|p| p.on_board),
        });
        say!(out, "{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    if ctx.rules.is_empty() {
        say!(out, 
            "`{}` has no board rules: every open issue in {} is on the board.",
            ctx.project,
            scope_name(ctx.tracker())
        );
        say!(out, "Add one with `shelbi tracker rules add <name> --label <label>`.");
        return Ok(());
    }
    let width = ctx.rules.iter().map(|r| r.name.chars().count()).max().unwrap_or(4).max(4);
    say!(out, "  #  {:width$}  {:<13}  {:>7}  Condition", "Rule", "Kind", "Matches");
    for (i, r) in ctx.rules.iter().enumerate() {
        let count = preview.as_ref().map_or("-".to_string(), |p| p.rules[i].matches.to_string());
        let star = if default.as_deref() == Some(r.name.as_str()) { "★" } else { " " };
        say!(out, 
            "{star}{:>2}  {:width$}  {:<13}  {count:>7}  {}",
            i + 1,
            r.name,
            rule_kind(r),
            describe_condition(&r.matcher)
        );
    }
    if !ctx.rules.iter().any(BoardRule::is_active_include) {
        say!(out, "No include rule is on, so every open issue not excluded is on the board.");
    }
    if let Some(p) = &preview {
        say!(out, 
            "On the board: {} of {} open issues (counts from the last board read).",
            p.on_board, p.scope
        );
    } else {
        say!(out, "(No board read to count from yet.)");
    }
    if default.is_some() {
        say!(out, "★ new issues are created under this rule.");
    }
    Ok(())
}

fn scope_name(tracker: &IssueTrackerConfig) -> String {
    match (&tracker.github, &tracker.linear) {
        (Some(g), _) if tracker.backend == IssueTrackerBackend::Github => g.repo.clone(),
        (_, Some(l)) => format!("team {}", l.team),
        _ => "the tracker".into(),
    }
}

fn show(ctx: &Ctx, name: &str, format: Format, out: &mut dyn Write) -> Result<()> {
    let i = find_rule(&ctx.rules, name).map_err(|e| anyhow!(e))?;
    let rule = &ctx.rules[i];
    let rows = cached_rows(&ctx.project, ctx.tracker(), &ctx.rules).unwrap_or_default();
    let res = ctx.resolution(&ctx.rules, &rows, Check::CacheOnly);
    let creation = derive_creation(rule, &res, ctx.backend);
    let is_default =
        matches!(creation_rule(&ctx.rules, &res, ctx.backend), CreationRule::Rule(r, _) if r.name == rule.name);
    let broken: Vec<String> = matching::broken_references(rule, &res).iter().map(|b| b.describe()).collect();
    if format == Format::Json {
        let doc = json!({
            "position": i + 1,
            "rule": rule,
            "summary": describe_condition(&rule.matcher),
            "attributes": describe_attrs(rule),
            "new_issues": {
                "creatable": creation.is_creatable(),
                "summary": creation.summary(),
                "blockers": creation.blockers.iter().map(|b| b.describe()).collect::<Vec<_>>(),
                "default": is_default,
            },
            "broken": broken,
        });
        say!(out, "{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    say!(out, "Rule `{}`: {}, {}", rule.name, rule_kind(rule), place(i + 1, ctx.rules.len()));
    say!(out);
    let yaml = yaml_serde::to_string(rule).context("writing the rule as YAML")?;
    for line in yaml.lines() {
        say!(out, "    {line}");
    }
    say!(out);
    let verb = if rule.exclude { "Hides" } else { "Shows" };
    say!(out, "{verb}: {}", describe_condition(&rule.matcher));
    if !rule.exclude {
        say!(out, "Gives its issues: {}", describe_attrs(rule).unwrap_or_else(|| "the project's defaults".into()));
        if creation.is_creatable() {
            let what = if creation.is_trivial() { "nothing in particular".to_string() } else { creation.summary() };
            let star = if is_default { " (★ the default for new issues)" } else { "" };
            say!(out, "New issues created under it get: {what}{star}");
        } else {
            let why: Vec<String> = creation.blockers.iter().map(|b| b.describe()).collect();
            say!(out, "New issues can't be created under it: {}", why.join("; "));
        }
    }
    for b in broken {
        say!(out, "Problem: it {b}");
    }
    Ok(())
}

fn edit(ctx: &Ctx, name: &str, from: Option<&Path>, out: &mut dyn Write) -> Result<()> {
    let i = find_rule(&ctx.rules, name).map_err(|e| anyhow!(e))?;
    let current = &ctx.rules[i];
    let original = yaml_serde::to_string(current).context("writing the rule as YAML")?;
    let text = match from {
        Some(path) => read_input(path)?,
        None => edit_in_editor(&current.name, &original)?,
    };
    let rule = parse_rule(&text)?;
    if rule == *current {
        say!(out, "Rule `{}` is unchanged.", current.name);
        return Ok(());
    }
    let new_name = rule.name.trim().to_string();
    let rules = matching::replace_rule(&ctx.rules, name, rule).map_err(|e| anyhow!(e))?;
    ctx.save(out, &rules, Some(&new_name), true, &format!("Saved rule `{new_name}`"))
}

fn edit_in_editor(name: &str, original: &str) -> Result<String> {
    if !super::can_prompt() {
        bail!("no terminal to open an editor in; pass the rule's YAML with `--from FILE` (or `--from -`)");
    }
    let dir = super::temp_dir::TempDir::create("shelbi-rule-").context("creating a temp dir for the editor")?;
    let stem: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' }).collect();
    let path = dir.path().join(format!("{stem}.yaml"));
    let header = "# Edit the rule, save and quit. Lines starting with # are ignored.\n\
                  # Fields: label, assignee, author, project, team, milestone, status, type,\n\
                  # priority, cycle; groups: all: [...] / any: [...]; values: x, [x, y],\n\
                  # { any: [..] }, { all: [..] }, { none: [..] }.\n";
    std::fs::write(&path, format!("{header}{original}")).with_context(|| format!("writing {}", path.display()))?;
    super::launch_editor(&path)?;
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    if parse_rule(&text).is_err() {
        let kept = dir.keep().join(path.file_name().unwrap_or_default());
        let err = parse_rule(&text).unwrap_err();
        bail!("{err:#}\nYour edit is kept in {}", kept.display());
    }
    Ok(text)
}

fn read_input(path: &Path) -> Result<String> {
    if path == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).context("reading the rule from stdin")?;
        Ok(text)
    } else {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    }
}

/// One rule from YAML.
fn parse_rule(text: &str) -> Result<BoardRule> {
    yaml_serde::from_str::<BoardRule>(text).map_err(|e| anyhow!("the rule doesn't read: {e}"))
}

/// A rule list from a draft file: a list of rules, one rule, or a document
/// with `rules:` (at the top, or under `issue_tracker.<tracker>`).
fn parse_rules(text: &str) -> Result<Vec<BoardRule>> {
    let value: yaml_serde::Value =
        yaml_serde::from_str(text).map_err(|e| anyhow!("the file doesn't read as YAML: {e}"))?;
    let read = |v: &yaml_serde::Value| yaml_serde::from_value::<Vec<BoardRule>>(v.clone());
    if value.is_sequence() {
        return read(&value).map_err(|e| anyhow!("the rules don't read: {e}"));
    }
    let nested = ["github", "linear"]
        .iter()
        .find_map(|b| value.get("issue_tracker").and_then(|t| t.get(*b)).and_then(|c| c.get("rules")));
    if let Some(rules) = value.get("rules").or(nested) {
        return read(rules).map_err(|e| anyhow!("the rules don't read: {e}"));
    }
    if value.get("name").is_some() {
        return parse_rule(text).map(|r| vec![r]);
    }
    bail!("expected a list of rules, one rule, or a document with `rules:`")
}

fn test(
    ctx: &Ctx,
    name: Option<&str>,
    file: Option<&Path>,
    limit: usize,
    refresh: bool,
    format: Format,
    out: &mut dyn Write,
) -> Result<()> {
    let (rules, draft) = match file {
        Some(path) => (parse_rules(&read_input(path)?)?, true),
        None => (ctx.rules.clone(), false),
    };
    let gh = match (&ctx.tracker().github, ctx.backend) {
        (Some(gh), IssueTrackerBackend::Github) => gh,
        _ => bail!(
            "previewing board rules reads GitHub issues; this project's tracker is {} \
             (Linear previews come with Linear board rules)",
            ctx.backend
        ),
    };
    let store = shelbi_state::GitHubStore::new(&ctx.project, gh.repo.clone()).with_rules(rules.clone());
    let read = store.rules_preview_rows(refresh).map_err(|e| anyhow!(e))?;
    let check = if draft { Check::CacheOnly } else { Check::Live };
    let names = github_names_with(&ctx.project, ctx.tracker(), &rules, &read.rows, check);
    let mut res = names.res;
    if res.me.is_none() {
        res.me = read.viewer.as_deref().map(br::github_id);
    }
    let source = if read.from_cache { "the last board read" } else { "GitHub, read now" };
    let owned = preview_issues(&read.rows);
    let issues: Vec<PreviewIssue<'_>> = owned.iter().map(PreviewOwned::as_issue).collect();
    let what = if draft { "the draft rules" } else { "the saved rules" };

    if let Some(name) = name {
        let i = find_rule(&rules, name).map_err(|e| anyhow!(e))?;
        let p = preview_rule(&rules, i, &issues, &res, limit);
        if format == Format::Json {
            say!(out, "{}", serde_json::to_string_pretty(&json!({ "source": source, "rule": p }))?);
            return Ok(());
        }
        let kind = rule_kind(&rules[i]);
        say!(out, "Rule `{}` ({kind}) over {} open issues in {} ({source}):", p.name, p.scope, gh.repo);
        let mut line = format!("  matches {}", p.matches);
        if !p.exclude && p.hidden_by_excludes > 0 {
            line.push_str(&format!(", {} of them hidden by exclude rules", p.hidden_by_excludes));
        }
        say!(out, "{line}");
        for b in &p.broken {
            say!(out, "  problem: it {b}");
        }
        print_sample(out, &p.sample, p.matches);
        return Ok(());
    }

    let p = preview_rules(&rules, &issues, &res, limit);
    if format == Format::Json {
        say!(out, "{}", serde_json::to_string_pretty(&json!({ "source": source, "draft": draft, "preview": p }))?);
        return Ok(());
    }
    print_preview(out, &p, &rules, &format!("{what} over {} open issues in {} ({source})", p.scope, gh.repo));
    if let Some(reason) = names.unchecked.filter(|_| !matching::rule_names(&rules).is_empty()) {
        say!(out, "Note: names weren't checked against GitHub ({reason}).");
    }
    Ok(())
}

fn print_preview(out: &mut dyn Write, p: &RulesPreview, rules: &[BoardRule], heading: &str) {
    say!(out, "Previewing {heading}:");
    if rules.is_empty() {
        say!(out, "  no rules: every open issue is on the board");
    }
    let width = rules.iter().map(|r| r.name.chars().count()).max().unwrap_or(4).max(4);
    for (r, c) in rules.iter().zip(&p.rules) {
        let detail = if !r.enabled {
            format!("would match {}", c.matches)
        } else if r.exclude {
            format!("matches {} · hides {}", c.matches, c.effective)
        } else {
            format!("matches {} · {} on the board · {} only through it", c.matches, c.effective, c.only_this)
        };
        say!(out, "  {:width$}  {:<13}  {detail}", r.name, rule_kind(r));
        for b in &c.broken {
            let consequence = if r.exclude && r.enabled { " (ignored until it's fixed)" } else { "" };
            say!(out, "  {:width$}  problem: it {b}{consequence}", "");
        }
    }
    say!(out, 
        "Total: {} of {} on the board · {} in more than one rule (overlap) · {} hidden by exclude rules",
        p.on_board, p.scope, p.overlap, p.hidden
    );
    print_sample(out, &p.sample, p.on_board);
}

fn print_sample(out: &mut dyn Write, sample: &[matching::SampleIssue], of: usize) {
    if sample.is_empty() {
        return;
    }
    let more = of.saturating_sub(sample.len());
    say!(out, "Sample:");
    let width = sample.iter().map(|s| s.reference.len()).max().unwrap_or(2);
    for s in sample {
        let rules = if s.rules.is_empty() { String::new() } else { format!("  [{}]", s.rules.join(", ")) };
        say!(out, "  {:width$}  {}{rules}", s.reference, s.title);
    }
    if more > 0 {
        say!(out, "  … and {more} more (--limit to see more)");
    }
}

/// The board-rule findings `shelbi config lint` reports for `project`: every
/// check that needs nothing from the tracker, then, for a GitHub project whose
/// rules name something, the reference checks against GitHub's name check
/// (fresh when one is, else asked now unless `offline`). When the names can't
/// be checked now, unknown names from an older check are reported as warnings
/// that say so, and with no check at all one warning says the names weren't
/// checked. Hints are left out (lint has errors and warnings only).
pub fn lint_findings(
    project: &str,
    config: &Project,
    workflows: Option<&[String]>,
    statuses: Option<&shelbi_core::ProjectStatuses>,
    offline: bool,
) -> Vec<RuleDiagnostic> {
    let terminal = statuses.map(terminal_of);
    let mut out: Vec<RuleDiagnostic> = config
        .issue_tracker
        .rule_diagnostics(workflows, terminal.as_deref())
        .into_iter()
        .filter(|d| d.level != DiagnosticLevel::Hint)
        .collect();
    out.extend(reference_diagnostics(project, &config.issue_tracker, offline));
    out
}

/// The tracker-backed lint codes for `tracker`'s rules (see [`lint_findings`]).
pub fn reference_diagnostics(project: &str, tracker: &IssueTrackerConfig, offline: bool) -> Vec<RuleDiagnostic> {
    if tracker.backend != IssueTrackerBackend::Github {
        return Vec::new();
    }
    let rules = board_rules(tracker);
    if rules.is_empty() || matching::rule_names(&rules).is_empty() {
        return Vec::new();
    }
    let names = github_names(project, tracker, &rules, if offline { Check::CacheOnly } else { Check::Live });
    let mut out: Vec<RuleDiagnostic> = check_references(&rules, &names.res, IssueTrackerBackend::Github)
        .into_iter()
        .map(|mut d| {
            if d.code == "rules.reference-unknown" {
                if let Some(s) = names.suggestion(&d.message) {
                    d.message.push_str(&format!(". Did you mean `{s}`?"));
                }
                if let Some(reason) = &names.unchecked {
                    d.level = DiagnosticLevel::Warning;
                    d.message.push_str(&format!(" (by an earlier check; couldn't confirm now: {reason})"));
                }
            }
            d
        })
        .collect();
    let unknown_reported = out.iter().any(|d| d.code == "rules.reference-unknown");
    if let (Some(reason), false) = (&names.unchecked, unknown_reported) {
        out.push(RuleDiagnostic {
            code: "rules.reference-unknown",
            level: DiagnosticLevel::Warning,
            rule: None,
            message: format!(
                "couldn't check the labels, users, milestones and projects the board rules name against \
                 GitHub ({reason}); run `shelbi config lint` again when GitHub can be reached"
            ),
        });
    }
    out
}

#[cfg(test)]
#[path = "tracker_rules_tests.rs"]
mod tests;
