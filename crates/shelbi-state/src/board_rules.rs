//! Board rules on a tracker board: which of the tracker's open issues the
//! daemon publishes to `board-index.json`, and the caches behind that.
//!
//! See `docs:Plans/tracker-matching-rules.md` §2.2 (the GitHub repo-scan
//! strategy), §3.1 (an issue that stops matching) and the user's decisions U4
//! and U10. The model and evaluator are tracker-neutral
//! ([`shelbi_core::matching`]); this module holds the parts a board read needs
//! around them:
//!
//! - the **scan cache** (`<project_dir>/tracker-scan.json`): every open issue
//!   the last read saw, with the [`IssueFacts`] rules evaluate, so a rules edit
//!   re-evaluates the board with no API call ([`TrackerScan`]);
//! - the **rules fingerprint** stamped on the index, so the daemon notices a
//!   rules edit ([`rules_fingerprint`]);
//! - **membership**: evaluate every scanned issue, hold an issue that stopped
//!   matching once work has started on it, and report what matched, what is
//!   held, what is off the board, and which exclude rules were ignored as
//!   broken ([`apply_rules`]);
//! - **settings**: the workflow and agent rules the rules give each issue
//!   ([`RulesRead::settings`]), which [`crate::issue_rules`] answers from;
//! - GitHub's **name check** cache (`<project_dir>/github-rules.json`): which
//!   names the rules use that the repository doesn't have
//!   ([`GithubRulesCache`]). Evaluation never waits on it: GitHub facts carry
//!   names, so a rule's names resolve locally ([`github_resolution`]); the
//!   check only tells a missing name from one no open issue uses yet, which is
//!   what turns an exclude rule into an ignored, reported one (U10).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use shelbi_core::matching::{
    evaluate, explain, rule_names, BoardRule, BrokenProblem, BrokenRef, Field, HeldBy, IssueFacts,
    IssueWhy, ResolvedAttrs, Resolution, WhyOutcome,
};
use shelbi_core::{Column, Result, StatusCategory};

use crate::IssueFile;

/// Basename of the scan cache under the project's state dir.
pub const TRACKER_SCAN_FILE: &str = "tracker-scan.json";

/// Basename of the GitHub name-check cache under the project's state dir.
pub const GITHUB_RULES_FILE: &str = "github-rules.json";

/// The scan cache's on-disk shape version. A file with another version reads
/// as absent, so the next tick reads the board cold and rewrites it.
///
/// 2: [`IssueFacts::native`] and [`ScanRow::entering`], without which a rule's
/// workflow can't be applied.
///
/// 3: an issue's id is its label's or its number, never only its text's.
pub const TRACKER_SCAN_SCHEMA_VERSION: u32 = 3;

/// The name-check cache's on-disk shape version.
pub const GITHUB_RULES_SCHEMA_VERSION: u32 = 1;

/// The token scope GitHub Projects (v2) conditions need (plan U6).
pub const PROJECT_SCOPE: &str = "read:project";

/// How long a name check stays good before the next cold read re-checks it
/// (a label deleted on GitHub is noticed within this). The check is skipped
/// entirely when no rule names anything, so a rule-less board never pays it.
pub const NAME_CHECK_TTL: chrono::Duration = chrono::Duration::hours(1);

/// One open issue as the last read saw it: the card (before the local
/// assignment overlay is folded on), its tracker number, and the facts rules
/// evaluate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRow {
    pub issue: IssueFile,
    pub number: i64,
    pub facts: IssueFacts,
    /// The issue has no status of its own yet (a GitHub issue with no
    /// `shelbi:status/*` label), so its column is where the project's default
    /// workflow starts. A rule that gives it another workflow moves it to where
    /// that one starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub entering: bool,
}

/// Every open issue in the tracker's scope, as the last board read saw it
/// (`tracker-scan.json`). Written by the daemon's board read beside the index;
/// a rules edit re-evaluates it instead of reading the tracker again.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrackerScan {
    /// [`TRACKER_SCAN_SCHEMA_VERSION`] for anything this build wrote.
    #[serde(default)]
    pub schema_version: u32,
    /// The board identity the scan belongs to (the index's `repo`); a scan of
    /// another repository reads as absent.
    #[serde(default)]
    pub repo: String,
    /// Whether the read selected GitHub Projects membership (only when a rule
    /// uses `project` and the token can read projects). A scan without it
    /// can't answer project conditions, so such rules force a cold read.
    #[serde(default)]
    pub with_projects: bool,
    /// The open issues, in no particular order: every open issue under the
    /// repo scan; under search, what the search returned (plus whatever
    /// deltas folded on since).
    #[serde(default)]
    pub issues: Vec<ScanRow>,
    /// How the last cold read read the board, with what it counted.
    #[serde(default)]
    pub strategy: StrategyRead,
    /// Under search: the queries the cold read ran
    /// ([`crate::github_search::SearchPlan::queries`]). The scan holds only
    /// their results, so it serves rules that compile to exactly these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries: Vec<String>,
}

/// How a GitHub board is read cold (`Plans/tracker-matching-rules.md` §2.2):
/// page through every open issue, or search for the rules' issues.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// The repo scan (D11): every open issue, rules applied here.
    #[default]
    Scan,
    /// Search pushdown (D12): the rules compiled to `ISSUE_ADVANCED` search,
    /// for a repository past [`crate::github_search::SEARCH_THRESHOLD`] open
    /// issues.
    Search,
}

impl Strategy {
    /// The word on the `board-strategy` event and in `shelbi doctor`.
    pub fn as_str(self) -> &'static str {
        match self {
            Strategy::Scan => "scan",
            Strategy::Search => "search",
        }
    }
}

/// A search that matched more than GitHub returns
/// ([`crate::github_search::SEARCH_CAP`]): the board shows the most recently
/// updated of its matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CappedSearch {
    /// The include rule the search served, when the rule list was split into
    /// one search per rule; `None` for the one combined search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// How many issues it matched (`issueCount`).
    pub matches: u64,
}

/// The read strategy a board was read with, carried from the scan cache onto
/// every publish ([`crate::BoardIndex::read_strategy`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyRead {
    #[serde(default)]
    pub strategy: Strategy,
    /// Open issues in the repository at the last cold read (`totalCount`),
    /// when it counted them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_count: Option<u64>,
    /// Under search: how many searches the cold read ran (more than one when
    /// the rules were split per rule).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub searches: usize,
    /// Searches that hit the result cap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capped: Vec<CappedSearch>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl StrategyRead {
    /// The board banner when a search hit the cap: "Your rules match 1,340
    /// issues; Shelbi shows the 1,000 most recently updated. Narrow the
    /// rules." `None` when nothing was cut.
    pub fn cap_notice(&self) -> Option<String> {
        use crate::github_search::{thousands, SEARCH_CAP};
        let first = self.capped.first()?;
        let shown = thousands(SEARCH_CAP);
        let mut text = match &first.rule {
            None => format!(
                "Your rules match {} issues; Shelbi shows the {shown} most recently updated. Narrow the rules.",
                thousands(first.matches)
            ),
            Some(rule) => format!(
                "Rule `{rule}` matches {} issues; Shelbi shows its {shown} most recently updated. Narrow the rule.",
                thousands(first.matches)
            ),
        };
        if self.capped.len() > 1 {
            let more = self.capped.len() - 1;
            let rules = if more == 1 { "rule is" } else { "rules are" };
            text.push_str(&format!(" ({more} more {rules} cut the same way.)"));
        }
        Some(text)
    }
}

impl TrackerScan {
    /// A scan of `repo` in the current shape.
    pub fn new(repo: impl Into<String>, with_projects: bool, issues: Vec<ScanRow>) -> Self {
        TrackerScan {
            schema_version: TRACKER_SCAN_SCHEMA_VERSION,
            repo: repo.into(),
            with_projects,
            issues,
            strategy: StrategyRead::default(),
            queries: Vec::new(),
        }
    }

    /// This scan, recording the strategy that read it and (under search) the
    /// queries it holds the results of.
    pub fn read_with(mut self, strategy: StrategyRead, queries: Vec<String>) -> Self {
        self.strategy = strategy;
        self.queries = queries;
        self
    }

    /// Whether this scan holds every issue rules compiling to `queries` could
    /// match: always under the repo scan; under search, only when the queries
    /// are the ones it ran (`None`: the rules can't be searched).
    pub fn holds_results_of(&self, queries: Option<&[String]>) -> bool {
        match self.strategy.strategy {
            Strategy::Scan => true,
            Strategy::Search => queries.is_some_and(|q| q == self.queries.as_slice()),
        }
    }

    /// Whether this scan can serve a board read for `repo` (and, when
    /// `need_projects`, project conditions).
    pub fn serves(&self, repo: &str, need_projects: bool) -> bool {
        self.schema_version == TRACKER_SCAN_SCHEMA_VERSION
            && self.repo == repo
            && (self.with_projects || !need_projects)
    }
}

/// The open issues a rules preview evaluates, and the login `me` is.
#[derive(Debug, Clone, Default)]
pub struct PreviewRows {
    pub rows: Vec<ScanRow>,
    pub viewer: Option<String>,
    /// Read from the scan cache (the last board read), not from the tracker.
    pub from_cache: bool,
}

/// The scan cache path for `project`.
pub fn tracker_scan_path(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(TRACKER_SCAN_FILE))
}

/// Read `project`'s scan cache; a missing or torn file is `None`.
pub fn read_tracker_scan(project: &str) -> Option<TrackerScan> {
    let bytes = std::fs::read(tracker_scan_path(project).ok()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Atomically write `project`'s scan cache.
pub fn write_tracker_scan(project: &str, scan: &TrackerScan) -> Result<()> {
    let bytes = serde_json::to_vec(scan)
        .map_err(|e| shelbi_core::Error::Other(format!("serializing the tracker scan: {e}")))?;
    crate::atomic_write(&tracker_scan_path(project)?, &bytes)
}

/// A stable fingerprint of a rule list, stamped on the board index so the
/// daemon can tell the rules changed since the last publish. FNV-1a over the
/// rules' JSON: stable across processes and builds (unlike `DefaultHasher`).
/// An empty list has a fingerprint too, so removing every rule is a change.
///
/// `r2` boards carry each issue's settings ([`RulesRead::settings`]); one an
/// older build published reads as another rule list and is published again.
/// `r3` boards apply a rule's workflow to every issue without an id label.
pub fn rules_fingerprint(rules: &[BoardRule]) -> String {
    let json = serde_json::to_string(rules).unwrap_or_default();
    format!("r3:{:016x}", fnv1a(json.as_bytes()))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Whether any rule (enabled or not) has a `project` condition.
pub fn rules_use_projects(rules: &[BoardRule]) -> bool {
    rules
        .iter()
        .flat_map(|r| r.matcher.field_conditions())
        .any(|fc| fc.field == Field::Project)
}

/// A rule the board couldn't apply as written, and why: shown in Settings,
/// `config lint`, and as a non-blocking board notice (U10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleNotice {
    pub rule: String,
    /// What is wrong, from [`BrokenRef::describe`] ("names label `x`, which
    /// doesn't exist").
    pub reason: String,
    /// An exclude rule skipped as a whole (U10). Otherwise an include rule
    /// whose broken condition matches nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
}

impl RuleNotice {
    /// One line: "Rule `Private` is ignored: it names label `private`, which
    /// doesn't exist", or "Rule `Roadmap` can't match: it names project
    /// `Roadmap`, which Shelbi can't read without the `read:project` scope".
    pub fn describe(&self) -> String {
        let what = if self.ignored { "is ignored" } else { "can't match" };
        format!("Rule `{}` {what}: it {}", self.rule, self.reason)
    }
}

/// What the rules did to one board read: carried on
/// [`crate::issue_store::BoardRead::rules`] and stamped on the index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulesRead {
    /// [`rules_fingerprint`] of the rules this read applied.
    pub fingerprint: String,
    /// Whether any rule is configured. With none, the board is every open
    /// issue and no join/leave events are worth writing.
    pub active: bool,
    /// For each issue on the board through an include rule, the rules that
    /// matched it, in list order. Empty when there are no include rules.
    pub matched: BTreeMap<String, Vec<String>>,
    /// Issues kept on the board although they no longer match, because work
    /// has started on them (U4).
    pub held: BTreeSet<String>,
    /// Open issues in scope that the rules keep off the board.
    pub unmatched: BTreeSet<String>,
    /// Enabled rules with a broken reference, with the reason: exclude rules
    /// skipped as a whole (U10), include rules whose broken condition matches
    /// nothing.
    pub ignored: Vec<RuleNotice>,
    /// The rules this read applied, and the resolution it evaluated them
    /// with: with [`facts`](Self::facts), what explains a board issue with no
    /// API call (`shelbi issue why`, the issue pane's trace).
    pub rules: Vec<BoardRule>,
    pub resolution: Resolution,
    /// The facts of every issue on the board (matched or held).
    pub facts: BTreeMap<String, IssueFacts>,
    /// The workflow and agent rules the rules give each issue on the board
    /// (plan D6, D8), for the issues they give any. A held issue keeps the ones
    /// it had when it last matched.
    pub settings: BTreeMap<String, ResolvedAttrs>,
    /// How the board was read (repo scan or search), for the index; `None`
    /// from a backend with one way to read.
    pub strategy: Option<StrategyRead>,
    /// Ids that more than one open issue has, with those issues' numbers. None
    /// of them is on the board ([`shared_ids`]).
    pub shared_ids: BTreeMap<String, Vec<i64>>,
}

/// The ids that more than one of `issues` (id, tracker number) has, with the
/// numbers in order.
pub(crate) fn shared_ids<'a>(issues: impl Iterator<Item = (&'a str, i64)>) -> BTreeMap<String, Vec<i64>> {
    let mut by_id: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    for (id, number) in issues {
        by_id.entry(id).or_default().insert(number);
    }
    by_id
        .into_iter()
        .filter(|(_, numbers)| numbers.len() > 1)
        .map(|(id, numbers)| (id.to_string(), numbers.into_iter().collect()))
        .collect()
}

/// What the board rules made of a published board
/// ([`crate::BoardIndex::membership`]): the rules and resolution it was
/// evaluated with, who matched what, who is held, and each board issue's
/// facts. Enough to explain any issue on the board with no API call: the
/// issue pane's line and trace in both clients, and `shelbi issue why` for a
/// board issue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMembership {
    pub rules: Vec<BoardRule>,
    #[serde(default)]
    pub resolution: Resolution,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matched: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub held: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, IssueFacts>,
    /// See [`RulesRead::settings`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, ResolvedAttrs>,
}

impl BoardMembership {
    /// Why `tf`, an issue on this board, is on it, with every rule's trace.
    /// `status_name` names its status, for a held issue with no workspace.
    /// A local issue is on the board without rules. `None` for a tracker
    /// issue the board has no facts for (it joined after this publish).
    pub fn why(&self, tf: &IssueFile, status_name: &str) -> Option<IssueWhy> {
        let id = &tf.task.id;
        let mut why = if tf.home.is_local() {
            IssueWhy::new(id.clone(), WhyOutcome::Local)
        } else {
            let facts = self.facts.get(id)?;
            let mut trace = explain(&self.rules, facts, &self.resolution);
            let held = self.held.contains(id).then(|| held_by(tf, status_name));
            if held.is_some() {
                // It matches nothing now: say what it is being worked under.
                trace.attrs = self.settings.get(id).cloned().unwrap_or_default();
            }
            trace.keep_own_workflow(&self.rules, facts, own_workflow(tf));
            IssueWhy::evaluated(id.clone(), trace, held)
        };
        why.id = Some(id.clone());
        why.tracker_ref = tf.home.identifier().map(str::to_string);
        why.title = Some(tf.task.title.clone());
        Some(why)
    }
}

/// The workflow `tf` has whatever the rules say, for the explanation of an
/// issue that keeps its own.
pub(crate) fn own_workflow(tf: &IssueFile) -> &str {
    tf.task.workflow.as_deref().unwrap_or("project default")
}

/// What keeps a held issue on the board: the workspace working on it, else
/// its status (`status_name`, as the workflow names it).
pub fn held_by(tf: &IssueFile, status_name: &str) -> HeldBy {
    match tf.task.assigned_to.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        Some(ws) => HeldBy::Workspace(ws.to_string()),
        None => HeldBy::Status(status_name.to_string()),
    }
}

/// The published board a rule pass produced.
#[derive(Debug, Clone, Default)]
pub struct RulesBoard {
    /// The issues on the board (matched or held), assignment overlay folded.
    pub board: Vec<IssueFile>,
    /// The tracker number of every issue on the board.
    pub numbers: Vec<(String, i64)>,
    pub rules: RulesRead,
}

/// Evaluate every scanned issue against `rules` and build the board (plan D2,
/// D14 as decided in U4).
///
/// `rows` are the scan rows with the assignment overlay already folded onto
/// each card. `previous` is the board as last published: an issue that stops
/// matching is **held** (kept, listed in [`RulesRead::held`]) when it was on
/// that board and work has started on it: a workspace is assigned to it, or
/// its status is in the active or handoff category (in progress, review, a
/// later gate). One still in backlog or ready leaves at once. An issue that
/// never was on the board isn't pulled on just because it is in progress.
///
/// Each kept issue is settled on the way ([`settle`]): what the rules set for
/// it goes into [`RulesRead::settings`], and a rule's workflow onto the card. A
/// **held** issue keeps the settings it had when it last matched, from the
/// index still on disk: work under way doesn't change workflow or ownership
/// rules because a label did.
pub fn apply_rules(
    project: &str,
    rules: &[BoardRule],
    res: &Resolution,
    rows: Vec<ScanRow>,
    previous: &[IssueFile],
) -> RulesBoard {
    let was_on: BTreeSet<&str> = previous.iter().map(|f| f.task.id.as_str()).collect();
    let mut started = WorkStarted::new(project);
    let mut published = None;
    let mut out = RulesBoard {
        rules: RulesRead {
            fingerprint: rules_fingerprint(rules),
            active: !rules.is_empty(),
            rules: rules.to_vec(),
            resolution: res.clone(),
            ..RulesRead::default()
        },
        ..RulesBoard::default()
    };
    for mut row in rows {
        let id = row.issue.task.id.clone();
        let result = evaluate(rules, &row.facts, res);
        let mut attrs = result.attrs;
        if !result.on_board && was_on.contains(id.as_str()) {
            let published = published.get_or_insert_with(|| crate::issue_rules::published_any(project));
            attrs = published.as_ref().and_then(|p| p.settings.get(&id)).cloned().unwrap_or_default();
            if !row.facts.native {
                attrs.workflow = None;
            }
        }
        if out.rules.active {
            settle(project, &mut row, &attrs);
        }
        let keep = if result.on_board {
            if !result.included_by.is_empty() {
                out.rules.matched.insert(id.clone(), result.included_by);
            }
            true
        } else if was_on.contains(id.as_str()) && started.has_started(&row.issue) {
            out.rules.held.insert(id.clone());
            true
        } else {
            out.rules.unmatched.insert(id.clone());
            false
        };
        if keep {
            if out.rules.active {
                out.rules.facts.insert(id.clone(), row.facts);
                if !attrs.is_empty() {
                    out.rules.settings.insert(id.clone(), attrs);
                }
            }
            out.numbers.push((id, row.number));
            out.board.push(row.issue);
        }
    }
    out.rules.ignored = rule_notices(rules, res);
    out
}

/// Put what the rules give an issue onto its card: the workflow, for an issue
/// that has no Shelbi metadata of its own (plan D6), and with it the status
/// that workflow starts at when the issue has none yet. Always assigns, so a
/// card settled under earlier rules doesn't keep their workflow.
pub(crate) fn settle(project: &str, row: &mut ScanRow, attrs: &ResolvedAttrs) {
    if !row.facts.native {
        return;
    }
    row.issue.task.workflow = attrs.workflow.as_ref().map(|w| w.value.clone());
    if let (true, Some(workflow)) = (row.entering, &row.issue.task.workflow) {
        row.issue.task.column = initial_status(project, workflow);
    }
}

/// Where an issue on `workflow` starts. A workflow that can't be read falls
/// back to the built-in default, so a config gap never starts one in a ready
/// status.
pub(crate) fn initial_status(project: &str, workflow: &str) -> Column {
    crate::load_workflow(project, workflow)
        .unwrap_or_else(|_| shelbi_core::default_workflow())
        .resolved_initial_status()
        .map(Column::from_status_id)
        .unwrap_or_else(Column::backlog)
}

/// The ids in `issues` that work has started on (a workspace is assigned, or
/// the status is active or later): the issues a board holds when they stop
/// matching (U4).
pub fn work_started_ids(project: &str, issues: &[IssueFile]) -> BTreeSet<String> {
    let mut started = WorkStarted::new(project);
    issues.iter().filter(|tf| started.has_started(tf)).map(|tf| tf.task.id.clone()).collect()
}

/// "Has work started on this issue?", resolving each status's category
/// through its workflow the way occupancy does, with the workflows loaded at
/// most once per pass and only when an issue actually needs the answer.
struct WorkStarted<'a> {
    project_name: &'a str,
    project: Option<Option<shelbi_core::Project>>,
    workflows: HashMap<String, Option<shelbi_core::Workflow>>,
}

impl<'a> WorkStarted<'a> {
    fn new(project_name: &'a str) -> Self {
        WorkStarted { project_name, project: None, workflows: HashMap::new() }
    }

    fn has_started(&mut self, tf: &IssueFile) -> bool {
        if tf.task.assigned_to.as_deref().is_some_and(|w| !w.trim().is_empty()) {
            return true;
        }
        let name = self.project_name;
        let project = self.project.get_or_insert_with(|| crate::load_project(name).ok());
        let category = match project {
            Some(project) => crate::occupancy::status_category(project, &tf.task, &mut self.workflows),
            None => tf.task.column.category(),
        };
        matches!(category, StatusCategory::Active | StatusCategory::Handoff)
    }
}

/// The values Settings' rule builder lists for a GitHub board
/// ([`crate::GitHubStore::rule_choices`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubChoices {
    /// Label names and colors (`rrggbb`), Shelbi's own `shelbi:*` left out.
    pub labels: Vec<(String, String)>,
    /// Assignable users' logins and names.
    pub users: Vec<(String, String)>,
    /// Open milestones' titles.
    pub milestones: Vec<String>,
    /// Issue types' names (organization repositories).
    pub types: Vec<String>,
    /// Projects (v2) titles, when asked for and readable.
    pub projects: Vec<String>,
    /// The token lacks `read:project` (the projects read failed for it).
    pub projects_scope_missing: bool,
}

/// What a name check found missing, recorded in [`GithubRulesCache`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingName {
    pub field: Field,
    /// The name as the rules write it, lowercased.
    pub name: String,
}

/// GitHub's name check for the rules (`github-rules.json`): which names the
/// rules use that the repository doesn't have, GitHub Projects found by title,
/// and whether the token can read projects at all. It covers any rule list
/// whose names it checked, so an edit that adds no name (a rule turned off,
/// removed, reordered or renamed) keeps it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GithubRulesCache {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub repo: String,
    /// The names this check covered ([`checked_names`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// When the check last ran (RFC3339).
    #[serde(default)]
    pub checked_at: String,
    /// Names the repository doesn't have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<MissingName>,
    /// Projects (v2) the repository can see: lowercased title and
    /// `owner/number` to the project's `owner/number` id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, Vec<String>>,
    /// The token lacks [`PROJECT_SCOPE`], so project conditions can't be read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projects_scope_missing: bool,
    /// The last check failed with this error (it is retried after the TTL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl GithubRulesCache {
    /// Whether this check covers `rules` on `repo` and is younger than
    /// [`NAME_CHECK_TTL`] at `now`.
    pub fn is_fresh_for(&self, repo: &str, rules: &[BoardRule], now: chrono::DateTime<chrono::Utc>) -> bool {
        self.covers(repo, rules)
            && chrono::DateTime::parse_from_rfc3339(&self.checked_at)
                .is_ok_and(|at| now.signed_duration_since(at.with_timezone(&chrono::Utc)) < NAME_CHECK_TTL)
    }

    /// Whether this check covered every name `rules` use on `repo`.
    pub fn covers(&self, repo: &str, rules: &[BoardRule]) -> bool {
        self.schema_version == GITHUB_RULES_SCHEMA_VERSION
            && self.repo == repo
            && checked_names(rules).iter().all(|n| self.names.contains(n))
    }

    fn is_missing(&self, field: Field, name: &str) -> bool {
        let name = name.trim().to_lowercase();
        self.missing.iter().any(|m| m.field == field && m.name == name)
    }
}

/// The names a rule list uses, as a name check records them
/// (`<field>:<lowercased name>`, sorted), plus `+projects` when a rule has a
/// `project` condition (the check then also lists projects and tests the
/// scope).
pub fn checked_names(rules: &[BoardRule]) -> Vec<String> {
    let mut names: Vec<String> = rule_names(rules)
        .into_iter()
        .map(|(field, name)| format!("{}:{}", field.key(), name.to_lowercase()))
        .collect();
    if rules_use_projects(rules) {
        names.push("+projects".into());
    }
    names.sort();
    names.dedup();
    names
}

/// The name-check cache path for `project`.
pub fn github_rules_path(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(GITHUB_RULES_FILE))
}

/// Read `project`'s name-check cache; a missing or torn file is `None`.
pub fn read_github_rules_cache(project: &str) -> Option<GithubRulesCache> {
    let bytes = std::fs::read(github_rules_path(project).ok()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Atomically write `project`'s name-check cache.
pub fn write_github_rules_cache(project: &str, cache: &GithubRulesCache) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(cache)
        .map_err(|e| shelbi_core::Error::Other(format!("serializing github-rules.json: {e}")))?;
    crate::atomic_write(&github_rules_path(project)?, &bytes)
}

/// The id a GitHub fact or rule name compares by: GitHub's label names,
/// logins, milestone titles and issue type names are unique per repository
/// case-insensitively, so the lowercased name is the id. Projects use
/// `owner/number`.
pub fn github_id(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The [`Resolution`] a GitHub board evaluates with, built without an API
/// call: every name resolves to its own lowercased form ([`github_id`]),
/// except names the last name check found missing (left unresolved, so an
/// exclude rule naming one is ignored and reported, U10). `me` is the token's
/// login. A project resolves by `owner/number`, or by title through the name
/// check's project list and the projects the scan has seen; when the token
/// can't read projects, every project name needs the scope.
pub fn github_resolution(
    rules: &[BoardRule],
    viewer_login: Option<&str>,
    check: Option<&GithubRulesCache>,
    scan: &[ScanRow],
) -> Resolution {
    let mut res = Resolution { me: viewer_login.map(github_id), ..Resolution::default() };
    for (field, name) in rule_names(rules) {
        if check.is_some_and(|c| c.is_missing(field, &name)) {
            continue;
        }
        match field {
            Field::Label | Field::Assignee | Field::Author | Field::Milestone | Field::Type => {
                res.insert(field, &name, [github_id(&name)]);
            }
            Field::Status => {
                let id = github_id(&name);
                let slug = id.replace(' ', "-");
                if slug == id {
                    res.insert(field, &name, [id]);
                } else {
                    res.insert(field, &name, [id, slug]);
                }
            }
            Field::Project => {
                if check.is_some_and(|c| c.projects_scope_missing) {
                    res.insert_needs_scope(field, &name, PROJECT_SCOPE);
                    continue;
                }
                let key = github_id(&name);
                let mut ids: BTreeSet<String> = check
                    .and_then(|c| c.projects.get(&key))
                    .map(|ids| ids.iter().cloned().collect())
                    .unwrap_or_default();
                for row in scan {
                    for project in &row.facts.projects {
                        if project.id == key || github_id(&project.name) == key {
                            ids.insert(project.id.clone());
                        }
                    }
                }
                if ids.is_empty() && key.contains('/') {
                    ids.insert(key);
                }
                if ids.len() > 1 {
                    res.insert_ambiguous(field, &name, ids);
                } else {
                    res.insert(field, &name, ids);
                }
            }
            // Not GitHub fields (a lint error): left unresolved, so they match
            // nothing rather than guessing.
            Field::Team | Field::Priority | Field::Cycle => {}
        }
    }
    res
}

/// The broken references of every enabled rule under `res`, as notices:
/// what Settings, lint and the board notice show. An exclude rule with one is
/// ignored by the board (U10); an include rule's broken condition matches
/// nothing.
pub fn rule_notices(rules: &[BoardRule], res: &Resolution) -> Vec<RuleNotice> {
    let mut out: Vec<RuleNotice> = Vec::new();
    for rule in rules.iter().filter(|r| r.enabled) {
        for broken in shelbi_core::matching::broken_references(rule, res) {
            let notice = RuleNotice { rule: rule.name.clone(), reason: broken.describe(), ignored: rule.exclude };
            if !out.contains(&notice) {
                out.push(notice);
            }
        }
    }
    out
}

/// Whether a broken reference is the projects scope (it needs the user to
/// grant access, not to fix a name).
pub fn needs_scope(broken: &BrokenRef) -> bool {
    matches!(broken.problem, BrokenProblem::NeedsScope(_))
}

/// What the New task dialog offers for a new tracker issue in `project`
/// under its board rules ([`shelbi_core::matching::new_issue_options`]), read
/// without an API call: on GitHub the viewer from the board index, names from
/// the last name check and projects from the last scan; on Linear the rules'
/// last resolution (`linear.json`). `None` when there are no rules to meet
/// (no tracker, a tracker without rules, no rules, or a Linear board not yet
/// resolved).
pub fn new_issue_options(
    project: &str,
    tracker: &shelbi_core::IssueTrackerConfig,
) -> Option<shelbi_core::matching::NewIssueOptions> {
    if tracker.backend == shelbi_core::IssueTrackerBackend::Linear {
        let conn = tracker.linear.as_ref()?;
        let board = crate::linear_client::cached_board_rules(project, conn)?;
        if board.rules.is_empty() {
            return None;
        }
        return Some(shelbi_core::matching::new_issue_options(
            &board.rules,
            &board.resolution,
            shelbi_core::IssueTrackerBackend::Linear,
        ));
    }
    if tracker.backend != shelbi_core::IssueTrackerBackend::Github {
        return None;
    }
    let gh = tracker.github.as_ref()?;
    if gh.rules.is_empty() {
        return None;
    }
    let identity = crate::board_index::github_board_repo(&gh.repo);
    let viewer = crate::board_index::read_board_index(project).and_then(|i| i.viewer_login);
    let check = read_github_rules_cache(project)
        .filter(|c| c.schema_version == GITHUB_RULES_SCHEMA_VERSION && c.repo == gh.repo);
    let scan = read_tracker_scan(project).filter(|s| s.serves(&identity, false)).map(|s| s.issues).unwrap_or_default();
    let res = github_resolution(&gh.rules, viewer.as_deref(), check.as_ref(), &scan);
    Some(shelbi_core::matching::new_issue_options(
        &gh.rules,
        &res,
        shelbi_core::IssueTrackerBackend::Github,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::matching::{Condition, FactRef, FieldCondition, Value};

    fn label_rule(name: &str, label: &str) -> BoardRule {
        BoardRule::include(name, Condition::field(FieldCondition::any_of(Field::Label, [Value::name(label)])))
    }

    #[test]
    fn fingerprint_is_stable_and_changes_with_the_rules() {
        let a = vec![label_rule("Bugs", "bug")];
        assert_eq!(rules_fingerprint(&a), rules_fingerprint(&a.clone()));
        assert_ne!(rules_fingerprint(&a), rules_fingerprint(&[]));
        let mut off = a.clone();
        off[0].enabled = false;
        assert_ne!(rules_fingerprint(&a), rules_fingerprint(&off));
    }

    #[test]
    fn a_name_check_covers_edits_that_add_no_name() {
        let a = vec![label_rule("Bugs", "bug"), label_rule("Nope", "wontfix")];
        let check = GithubRulesCache {
            schema_version: GITHUB_RULES_SCHEMA_VERSION,
            repo: "o/r".into(),
            names: checked_names(&a),
            ..GithubRulesCache::default()
        };
        let mut b = a.clone();
        b[0].name = "Renamed".into();
        b[0].enabled = false;
        assert!(check.covers("o/r", &b), "renamed and turned off");
        assert!(check.covers("o/r", &a[..1]), "a rule removed");
        assert!(!check.covers("o/r", &[label_rule("x", "triage")]), "a new name");
        assert!(!check.covers("other/r", &a), "another repo");
    }

    #[test]
    fn github_resolution_leaves_checked_missing_names_unresolved() {
        let rules = vec![label_rule("Bugs", "Bug"), label_rule("Gone", "private")];
        let check = GithubRulesCache {
            missing: vec![MissingName { field: Field::Label, name: "private".into() }],
            ..GithubRulesCache::default()
        };
        let res = github_resolution(&rules, Some("Ada"), Some(&check), &[]);
        assert_eq!(res.me.as_deref(), Some("ada"));
        assert_eq!(res.ids(Field::Label, "bug"), Some(&["bug".to_string()][..]));
        assert!(res.lookup(Field::Label, "private").is_none());
    }

    #[test]
    fn github_resolution_finds_projects_by_title_in_the_scan() {
        let rules = vec![BoardRule::include(
            "Roadmap",
            Condition::field(FieldCondition::any_of(Field::Project, [Value::name("Roadmap")])),
        )];
        let row = ScanRow {
            issue: crate::test_support::issue_file("a", "todo"),
            number: 1,
            facts: IssueFacts { projects: vec![FactRef::new("owner/3", "Roadmap")], ..IssueFacts::default() },
            entering: false,
        };
        let res = github_resolution(&rules, None, None, &[row]);
        assert_eq!(res.ids(Field::Project, "roadmap"), Some(&["owner/3".to_string()][..]));
        let scoped = GithubRulesCache { projects_scope_missing: true, ..GithubRulesCache::default() };
        let res = github_resolution(&rules, None, Some(&scoped), &[]);
        assert!(matches!(
            res.lookup(Field::Project, "Roadmap"),
            Some(shelbi_core::matching::Lookup::NeedsScope(_))
        ));
    }
}
