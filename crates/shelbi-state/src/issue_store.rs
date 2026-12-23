//! The `IssueStore` seam: the backend-agnostic contract every consumer
//! (CLI, TUI, orchestrator) uses to reach a project's issue board.
//!
//! Three backends implement it: [`FileSystemStore`] (a thin facade over the
//! markdown-on-disk board that already lives in this crate),
//! [`crate::GitHubStore`] (issues in one repository) and [`crate::LinearStore`]
//! (one team's issues, narrowed by the project's filters); Jira is still a
//! stub. No consumer learns which backend is live. Every method speaks the
//! shared domain types ([`Issue`],
//! status [`Column`] ids, issue ids) so the workflow / category layer stays
//! backend-agnostic.
//!
//! ## What routes through the trait vs. what stays in the module
//!
//! The trait captures the *semantic* board operations from the plan (list /
//! get / add / move-status / set-priority / set-fields / cancel / poll-changes
//! / comments). The lower-level filesystem primitives it is built on
//! (`load_task` / `save_task` / `renumber_column`, the per-project task lock,
//! parked-review markers, welcome-card scaffolding) remain module functions:
//! they are the *mechanism* the [`FileSystemStore`] happens to use, not part of
//! the cross-backend contract, and the remote backends satisfy the same trait
//! with entirely different mechanisms. `FileSystemStore` therefore delegates
//! to those functions, which keeps this a behavior-preserving refactor.
//!
//! Comments and `poll_changes` are the two capabilities the plan adds that the
//! filesystem board did not have before; both are implemented natively here
//! (comments as frontmatter files under `<project>/comments/<id>/`, change
//! detection as an `updated_at` watermark) rather than delegated.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{
    Column, Error, Issue, IssueLaunchConfig, IssuePr, IssueTrackerBackend, IssueTrackerConfig,
    IssueZenConfig, Result,
};

use crate::IssueFile;

/// Resolve a project's `issue_tracker` config into a live [`IssueStore`].
///
/// The config is validated first, so a `github` backend with a missing or
/// malformed `repo` surfaces a field-named [`Error::InvalidIssueTracker`]
/// before we ever try to build a store. `file_system` (the markdown board),
/// `github` (issues in `owner/repo`) and `linear` (a team's issues, narrowed
/// by the project's filters) have live backends; `jira` validates but resolves
/// to a typed [`Error::IssueTrackerUnimplemented`] so a caller can tell "not
/// built yet" apart from "you configured it wrong". See
/// `Plans/pluggable-task-stores.md` §2 + D1.
pub fn resolve_issue_store(
    project: &str,
    cfg: &IssueTrackerConfig,
) -> Result<Box<dyn IssueStore>> {
    let store = build_store(project, cfg)?;
    // A remote board is a network round trip per read, and the TUI reads it on
    // render/poll cadences that assume a local file board. Wrap remote backends
    // so reads are served from a process-local snapshot and refreshed off the
    // caller's thread; `file_system` goes straight to disk, where a cache would
    // only add staleness. See [`crate::issue_cache`].
    //
    // A tracker project's board is two stores (`Plans/tracker-per-workflow.md`
    // D6): the cached tracker and the local `tasks/` board beside it, as one.
    if cfg.backend.is_remote() {
        let cached = crate::issue_cache::CachedIssueStore::new(store, project, cfg);
        return Ok(Box::new(crate::SplitStore::new(project, Box::new(cached))));
    }
    Ok(store)
}

/// A tracker project's tracker half behind the process cache, without the
/// local half: for a reader that adds the local issues itself, or one that is
/// about the tracker alone (the poller's tracker-change reconcile).
pub fn cached_tracker_store(
    project: &str,
    cfg: &IssueTrackerConfig,
) -> Result<Box<dyn IssueStore>> {
    let store = build_store(project, cfg)?;
    Ok(Box::new(crate::issue_cache::CachedIssueStore::new(store, project, cfg)))
}

/// The **uncached** store for `cfg` (validated first): a migration's two
/// sides, whose "already there?" check must be a genuine read of each. For a
/// tracker project this is the tracker alone, never its local half: a
/// migration moves the tracker's issues, and the local ones are already local.
pub fn raw_issue_store(project: &str, cfg: &IssueTrackerConfig) -> Result<Box<dyn IssueStore>> {
    build_store(project, cfg)
}

/// Build the raw backend for `cfg`, with no caching layer.
///
/// Split from [`resolve_issue_store`] so the cache's background refresh can
/// construct its own store without recursing back into the cache.
pub(crate) fn build_store(
    project: &str,
    cfg: &IssueTrackerConfig,
) -> Result<Box<dyn IssueStore>> {
    cfg.validate()?;
    match cfg.backend {
        IssueTrackerBackend::FileSystem => Ok(Box::new(FileSystemStore::new(project))),
        IssueTrackerBackend::Github => {
            // `validate()` above guarantees a well-formed `github.repo`, so the
            // unwrap is unreachable — kept as a typed error rather than a panic.
            let gh = cfg.github.as_ref().ok_or_else(|| {
                Error::InvalidIssueTracker("issue_tracker.github.repo is required".into())
            })?;
            // The board rules decide which open issues the board read publishes
            // (`Plans/tracker-matching-rules.md`); none means every open issue.
            Ok(Box::new(crate::GitHubStore::new(project, gh.repo.clone()).with_rules(gh.rules.clone())))
        }
        IssueTrackerBackend::Linear => {
            // `validate()` above guarantees a `linear` block with a team.
            let conn = cfg.linear.clone().ok_or_else(|| {
                Error::InvalidIssueTracker("issue_tracker.linear.team is required".into())
            })?;
            Ok(Box::new(crate::LinearStore::new(project, conn)))
        }
        IssueTrackerBackend::Jira => {
            Err(Error::IssueTrackerUnimplemented(IssueTrackerBackend::Jira.to_string()))
        }
    }
}

/// Resolve the live [`IssueStore`] for `project` from its on-disk YAML — the
/// name-only convenience over [`resolve_issue_store`] for the many call-sites
/// (CLI subcommands, daemon loops) that hold a project name but not a loaded
/// [`shelbi_core::Project`]. Loading the project config is the same read those
/// paths already do elsewhere per operation.
///
/// Call-sites that already hold a `&Project` should call [`resolve_issue_store`]
/// with `&project.issue_tracker` directly instead, to avoid re-reading the YAML.
pub fn issue_store_for(project: &str) -> Result<Box<dyn IssueStore>> {
    let cfg = crate::load_project(project)?.issue_tracker;
    resolve_issue_store(project, &cfg)
}

/// The **uncached** backend store for `project`, resolved from its on-disk
/// YAML — the direct reader the hub daemon's board-index refresh loop uses.
///
/// Unlike [`issue_store_for`] this deliberately skips the process-local
/// [`crate::issue_cache`] layer: the daemon *is* the single reader per hub, so
/// each tick must be a genuine backend read (and publish to `board-index.json`),
/// never a value served from — or deferred to — an in-process snapshot. Every
/// other consumer keeps reading through the cache; this one path owns the live
/// fetch. For a tracker project it is the tracker alone: the index the daemon
/// publishes is the tracker's board, and readers add the local half from disk.
pub fn raw_issue_store_for(project: &str) -> Result<Box<dyn IssueStore>> {
    let cfg = crate::load_project(project)?.issue_tracker;
    build_store(project, &cfg)
}

/// The cached [`IssueStore`] for an **already-loaded** [`shelbi_core::Project`]
/// — the read/render entry point for the many poll and orchestration paths that
/// hold a `&Project`. It routes through the same process cache as
/// [`issue_store_for`] (a remote backend is wrapped in the shared snapshot
/// cache), but reads the backend from the project's in-memory `issue_tracker`
/// rather than re-loading the YAML by name, which both saves a disk read on
/// every tick and keeps the store consistent with the config the caller already
/// resolved. [`resolve_issue_store`] itself stays reserved for constructing a
/// store for a **write** (or a not-yet-registered backend); read/list/render
/// paths that hold a `&Project` use this.
pub fn issue_store_for_project(
    project: &shelbi_core::Project,
) -> Result<Box<dyn IssueStore>> {
    resolve_issue_store(&project.name, &project.issue_tracker)
}

/// Creation spec handed to [`IssueStore::add`]. Carries the durable issue
/// definition without the fields a store assigns itself (priority within a
/// column, timestamps). For the filesystem backend the `id` is client-chosen;
/// remote backends may ignore it and mint their own, returning the created
/// [`Issue`] with the authoritative id.
#[derive(Debug, Clone)]
pub struct NewIssue {
    pub id: String,
    pub title: String,
    pub column: Column,
    pub body: String,
    pub workflow: Option<String>,
    pub branch: Option<String>,
    pub depends_on: Vec<String>,
    pub prefers_machine: Option<String>,
    pub zen: Option<IssueZenConfig>,
    pub launch: Option<IssueLaunchConfig>,
    /// A pull-request record to carry over (a backend migration).
    pub pr: Option<IssuePr>,
    pub params: BTreeMap<String, yaml_serde::Value>,
    /// Explicit position within the destination column. `None` appends to the
    /// end (priority = current column length), matching `shelbi task add`.
    pub priority: Option<u32>,
    /// Where a project with a tracker creates the issue: `Some(true)` in the
    /// tracker, `Some(false)` on Shelbi's own board (`issue add --tracked` /
    /// `--local`). `None` lets the issue's workflow decide (its `tracked`
    /// setting). Only a [`crate::SplitStore`] reads it: a single store has
    /// one place to put the issue.
    pub tracked: Option<bool>,
    /// A tracker issue planned under the board rules
    /// (`Plans/tracker-matching-rules.md` §3.2, U7): the rule and field values
    /// asked for. The store refuses a create no rule would show. `None` (a
    /// migration, an import) takes the default rule's fields when one can hold
    /// the issue, else the tracker's defaults, and never refuses.
    pub rule_ask: Option<RuleAsk>,
}

/// What a new tracker issue asks of the board rules. See
/// [`shelbi_core::matching::plan_new_issue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleAsk {
    /// The rule to create under; `None` for the default one.
    pub rule: Option<String>,
    /// Field values asked for (`--label bug`).
    pub picks: Vec<shelbi_core::matching::Pick>,
    /// How a refusal says how to fix it (flags, or the dialog's words).
    pub style: shelbi_core::matching::HintStyle,
}

impl RuleAsk {
    /// The default rule, nothing asked for, refusals naming CLI flags.
    pub fn cli() -> Self {
        RuleAsk { rule: None, picks: Vec::new(), style: shelbi_core::matching::HintStyle::Cli }
    }
}

/// A created issue, as [`IssueStore::add_with_assignees`] reports it.
#[derive(Debug, Clone)]
pub struct Added {
    pub issue: Issue,
    /// The tracker assignees the backend recorded on the new issue (empty for
    /// a backend with no assignee concept).
    pub tracker_assignees: Vec<String>,
    /// Lines to show beside the result: the board rule it was created under
    /// and what that rule added.
    pub notes: Vec<String>,
    /// Lines to warn with: the create stands, but something didn't take (the
    /// tracker dropped a label the rule needs, so it isn't on the board).
    pub warnings: Vec<String>,
}

impl Added {
    /// A plain create: no assignees, nothing to say.
    pub fn plain(issue: Issue) -> Self {
        Added { issue, tracker_assignees: Vec::new(), notes: Vec::new(), warnings: Vec::new() }
    }
}

impl NewIssue {
    /// A spec with only the required fields set and everything optional
    /// defaulted (no workflow / branch / deps, appended to its column).
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        column: Column,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            column,
            body: body.into(),
            workflow: None,
            branch: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            pr: None,
            params: BTreeMap::new(),
            priority: None,
            tracked: None,
            rule_ask: None,
        }
    }
}

/// Partial field update for [`IssueStore::set_fields`]. Each field is a nested
/// option: the outer `Some` means "touch this field", the inner value is what
/// to set it to (`None` clears it). An all-`None` `IssueFields` is a no-op.
/// This is the general-purpose sibling of the old single-field `set_branch`.
#[derive(Debug, Clone, Default)]
pub struct IssueFields {
    pub branch: Option<Option<String>>,
    pub depends_on: Option<Vec<String>>,
    pub prefers_machine: Option<Option<String>>,
    pub assigned_to: Option<Option<String>>,
    /// The issue's display title. `Some` replaces it (an empty string is a
    /// legal, if unusual, title — the store does not police that).
    pub title: Option<String>,
    /// The issue's workflow name. Outer `Some` touches it, inner `None` clears
    /// it back to the project default (the `edit --workflow` surface).
    pub workflow: Option<Option<String>>,
    /// The issue's markdown body (the prose under the frontmatter). `Some`
    /// replaces it wholesale — this is the one non-frontmatter field
    /// [`IssueStore::set_fields`] touches, so `shelbi issue edit` can rewrite
    /// the body through the same seam as its frontmatter edits.
    pub body: Option<String>,
    /// The issue's pull-request record. Outer `Some` touches it, inner `None`
    /// clears it. Only the durable half ([`IssuePr::new`]) belongs here: state
    /// and CI live in [`crate::pr_status`].
    pub pr: Option<Option<IssuePr>>,
    /// The issue's Zen Mode overrides. Outer `Some` touches them, inner `None`
    /// clears them.
    pub zen: Option<Option<IssueZenConfig>>,
    /// The issue's launch overrides. Outer `Some` touches them, inner `None`
    /// clears them.
    pub launch: Option<Option<IssueLaunchConfig>>,
    /// Workflow params to change, by name: `Some` sets the param, `None` removes
    /// it. Params not named here are left alone.
    pub params: BTreeMap<String, Option<yaml_serde::Value>>,
}

impl IssueFields {
    /// True when no field is set — [`IssueStore::set_fields`] short-circuits on
    /// this so a caller "updating" nothing never bumps `updated_at`.
    pub fn is_empty(&self) -> bool {
        self.branch.is_none()
            && self.depends_on.is_none()
            && self.prefers_machine.is_none()
            && self.assigned_to.is_none()
            && self.title.is_none()
            && self.workflow.is_none()
            && self.body.is_none()
            && self.pr.is_none()
            && self.zen.is_none()
            && self.launch.is_none()
            && self.params.is_empty()
    }
}

/// Apply a [`IssueFields::params`] change to a stored param map, returning
/// whether anything actually changed.
pub(crate) fn apply_param_edits(
    params: &mut BTreeMap<String, yaml_serde::Value>,
    edits: BTreeMap<String, Option<yaml_serde::Value>>,
) -> bool {
    let mut changed = false;
    for (key, value) in edits {
        changed |= match value {
            Some(value) => params.get(&key) != Some(&value) && {
                params.insert(key, value);
                true
            },
            None => params.remove(&key).is_some(),
        };
    }
    changed
}

/// Relative or absolute priority move within an issue's current column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrioMove {
    /// Priority 0 (top of the column).
    Top,
    /// Last position in the column.
    Bottom,
    /// One position toward the top (no-op at the top).
    Up,
    /// One position toward the bottom (no-op at the bottom).
    Down,
    /// An explicit position, clamped into range (the classic
    /// `set_task_priority` behavior).
    Set(u32),
}

/// The result of a status move that actually changed something: where the
/// issue came from, where it landed, and the workflow it runs under (so the
/// caller can append a move event). Mirrors the `(from, to, workflow)` triple
/// the filesystem move functions have always returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMove {
    pub from: Column,
    pub to: Column,
    pub workflow: String,
}

/// A comment on an issue. For the filesystem backend the `id` is the
/// zero-padded sequence number of the comment file; remote backends carry
/// their native comment id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    pub id: String,
    pub author: Option<String>,
    pub created_at: DateTime<Utc>,
    pub body: String,
}

/// One change surfaced by [`IssueStore::poll_changes`], to be reconciled into
/// the event log by the orchestrator's heartbeat.
///
/// The filesystem backend detects *upserts* (an issue whose `updated_at` moved
/// past the cursor) and *new comments* (a comment file created past the
/// cursor). Detecting *removals* needs a record of the prior id set, which is
/// the reconciliation subtask's job — the enum leaves room for it, but the
/// filesystem backend does not emit it yet.
#[derive(Debug, Clone)]
pub enum IssueChange {
    /// An issue was created or modified since the cursor.
    Upserted(Box<IssueFile>),
    /// A comment was added to an issue since the cursor.
    CommentAdded {
        issue_id: String,
        comment: IssueComment,
    },
}

/// Opaque poll watermark threaded through successive [`IssueStore::poll_changes`]
/// calls. The plan's "lightweight sync cursor, not a content cache": for the
/// filesystem backend it is simply the high-water `updated_at` timestamp seen
/// on the last pass. [`Cursor::start`] begins a fresh watch (reports nothing as
/// changed on the first call, only the current high-water mark).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor {
    watermark: Option<DateTime<Utc>>,
    /// A [`crate::SplitStore`]'s local half's own watermark, so a busy local
    /// board can't advance the tracker's (and hide a tracker edit made in
    /// between). `None` reads as `watermark`. Every other store ignores it.
    local: Option<DateTime<Utc>>,
}

impl Cursor {
    /// The initial cursor for a watcher that has never polled. The first
    /// `poll_changes(&Cursor::start())` returns no changes and a cursor set to
    /// the current board high-water mark, so only genuinely later edits surface.
    pub fn start() -> Self {
        Self { watermark: None, local: None }
    }

    /// Construct a cursor pinned at an explicit watermark (persisted across
    /// process restarts by the caller).
    pub fn at(watermark: DateTime<Utc>) -> Self {
        Self {
            watermark: Some(watermark),
            local: None,
        }
    }

    /// The watermark timestamp, if this cursor has advanced past `start`.
    pub fn watermark(&self) -> Option<DateTime<Utc>> {
        self.watermark
    }

    /// A composite cursor: the tracker half at `tracker`, the local half at
    /// `local` ([`crate::SplitStore`]).
    pub(crate) fn split(tracker: Option<DateTime<Utc>>, local: Option<DateTime<Utc>>) -> Self {
        Self { watermark: tracker, local }
    }

    /// The local half's watermark: its own when set, else the shared one.
    pub(crate) fn local_watermark(&self) -> Option<DateTime<Utc>> {
        self.local.or(self.watermark)
    }

    /// This cursor as one half sees it: its watermark alone.
    pub(crate) fn half(watermark: Option<DateTime<Utc>>) -> Self {
        Self { watermark, local: None }
    }
}

/// The three cold-start states a whole-board read can be in, from
/// [`IssueStore::list_state`]. Lets a render surface tell "the board is empty"
/// apart from "the board hasn't loaded yet" — the distinction a plain
/// `Vec<IssueFile>` can't carry, and the reason a cold render used to either
/// block on the network or lie with a blank board.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardState {
    /// Fresh data: within the cache TTL, or a local `file_system` board (whose
    /// reads are always authoritative). Render it directly.
    Warm(Vec<IssueFile>),
    /// Last-known data served while a background refresh runs. A cold process
    /// that seeded from the on-disk snapshot reports this: paint the rows now,
    /// let the refresh replace them in place.
    Stale(Vec<IssueFile>),
    /// No data at all — a genuine first run with no snapshot yet. The caller
    /// should paint its chrome plus a loading indicator, never an empty board.
    #[default]
    Cold,
}

/// The outcome of a board-index refresh read ([`IssueStore::refresh_board`]):
/// the open board the daemon publishes, plus the token budget the backend
/// reported alongside it when known.
///
/// The budget rides along for free on the GraphQL board path (`rateLimit {
/// remaining resetAt }` is part of every response), so the daemon can stamp it
/// into `board-index.json` without a second call. Backends that don't surface a
/// budget (the filesystem board, the process cache) leave both `None`.
#[derive(Debug, Clone)]
pub struct BoardRead {
    /// The open board, in canonical column-then-priority order.
    pub board: Vec<IssueFile>,
    /// The backend's native issue `number` for each id on `board`, when the
    /// backend has one (GitHub). This is what lets a later `get(id)` resolve the
    /// id to a number through the published index and fetch that one issue in a
    /// single request, instead of an eventually-consistent label search. Empty
    /// for backends with no per-issue number (the filesystem board, the process
    /// cache); the daemon folds it into [`crate::BoardIndex::numbers`].
    pub numbers: Vec<(String, i64)>,
    /// Remaining API budget on the token behind this read, when the backend
    /// reported it (GraphQL `rateLimit.remaining`).
    pub remaining: Option<u64>,
    /// Unix epoch seconds at which that budget resets, when known
    /// (GraphQL `rateLimit.resetAt`).
    pub reset: Option<i64>,
    /// True when this board came from the **REST fallback** rather than the
    /// GraphQL path — a GHES host without `filterBy.since`, a token missing
    /// GraphQL scope, or a transport blip that dropped the reader off GraphQL.
    /// The daemon records it into the published index so `shelbi status` can
    /// report which read path is active (Phase 3 §6). `false` on the GraphQL
    /// path, and on backends with no notion of a fallback (filesystem, cache).
    pub rest_fallback: bool,
    /// Issues observed **open on GitHub while carrying a terminal
    /// `shelbi:status/*` label** during this read, as `(shelbi id, stale
    /// terminal status id)` pairs. Interpretation only: the sync loop emits a
    /// `reopened` event for these and never writes to GitHub (decision 7).
    /// Empty for every backend that cannot see GitHub state (the filesystem
    /// board, the process cache) and on the REST fallback path.
    pub reopened: Vec<(String, String)>,
    /// The login of the account the backend token is authenticated as, when this
    /// read surfaced it — GitHub's GraphQL `viewer { login }`, which rides along
    /// on the board query for free. The daemon stamps it into
    /// [`crate::BoardIndex::viewer_login`] so the Zen ownership gate learns "who
    /// the user is" with no extra request. `None` on the REST fallback (which
    /// carries no `viewer`) and on every backend with no tracker identity (the
    /// filesystem board, the process cache); the daemon then carries the previous
    /// index's login forward rather than clearing it.
    pub viewer_login: Option<String>,
    /// What the project's board rules did to this read (`Plans/tracker-matching-rules.md`):
    /// which rules matched each issue, which issues are held, which open ones
    /// the rules keep off the board, and which exclude rules were ignored as
    /// broken. `None` for a backend that doesn't apply rules here (the
    /// filesystem board, the process cache, Linear's own filters for now).
    pub rules: Option<crate::board_rules::RulesRead>,
}

/// Which tracker issue [`IssueStore::why_subject`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhyTarget<'a> {
    /// The tracker's number (`#123` on GitHub).
    Number(i64),
    /// A Shelbi id.
    Id(&'a str),
}

/// What [`IssueStore::why_subject`] found.
#[derive(Debug, Clone)]
pub enum WhySubject {
    /// An issue: the card, its number and its facts, and whether it is closed.
    Issue {
        row: Box<crate::board_rules::ScanRow>,
        closed: bool,
    },
    /// The number names a pull request.
    PullRequest,
    /// No such issue.
    Missing,
}

/// One lazily-fetched page of the terminal `done`/`canceled` history
/// ([`IssueStore::closed_page`]): the newest-closed slice of issues, a cursor to
/// fetch the next page with (`None` when this is the last page), and the token
/// budget the read observed.
///
/// The done column is history — hundreds of closed issues that only the Issues
/// board ever shows — so it is never on the refresh cadence. It is loaded on
/// demand a page at a time (`Plans/github-issue-caching-and-rate-limits.md` §4):
/// the first page (50, newest-updated first) backs the Kanban's terminal
/// columns, `issue list --status done|canceled`, and the Zen done-history
/// judgment, cached with a long TTL; a "load more" fetches the next page via
/// [`next_cursor`](Self::next_cursor).
#[derive(Debug, Clone, Default)]
pub struct ClosedPage {
    /// The closed issues in this page, newest-closed (by `updatedAt`) first.
    pub issues: Vec<IssueFile>,
    /// Opaque cursor for the next page, or `None` when this is the last page.
    /// Passed back to [`IssueStore::closed_page`] as `after`.
    pub next_cursor: Option<String>,
    /// Remaining API budget on the token behind this read, when the backend
    /// reported it (GraphQL `rateLimit.remaining`).
    pub remaining: Option<u64>,
    /// Unix epoch seconds at which that budget resets, when known.
    pub reset: Option<i64>,
    /// Set when this is a saved page the tracker couldn't be read to replace:
    /// how old it is, and why.
    pub stale: Option<crate::done_history::StaleHistory>,
}

/// True for the terminal columns a closed issue maps to (`done`/`canceled`) —
/// the categories whose history is loaded on demand rather than on the refresh
/// tick. Shared by the closed-page routing in [`crate::issue_cache`] and the
/// default [`IssueStore::closed_page`].
pub fn is_terminal_column(status: &Column) -> bool {
    matches!(
        status.category(),
        shelbi_core::StatusCategory::Done | shelbi_core::StatusCategory::Archived
    )
}

impl BoardState {
    /// The issues to render, empty when [`BoardState::Cold`]. Convenience for
    /// callers that don't distinguish warm from stale (both are renderable) and
    /// treat cold as "nothing to show yet".
    pub fn issues(&self) -> &[IssueFile] {
        match self {
            BoardState::Warm(v) | BoardState::Stale(v) => v,
            BoardState::Cold => &[],
        }
    }

    /// Consume into the issue vec — empty when [`BoardState::Cold`].
    pub fn into_issues(self) -> Vec<IssueFile> {
        match self {
            BoardState::Warm(v) | BoardState::Stale(v) => v,
            BoardState::Cold => Vec::new(),
        }
    }

    /// Whether this is the no-data-yet state that should render as "loading".
    pub fn is_cold(&self) -> bool {
        matches!(self, BoardState::Cold)
    }
}

/// The board seam. Every consumer that reads or mutates a project's issues
/// does so through this trait: [`FileSystemStore`] (the markdown board),
/// [`crate::GitHubStore`] and [`crate::LinearStore`], with Jira to follow
/// behind the same shape.
pub trait IssueStore {
    /// The whole board, in the canonical column-then-priority order.
    ///
    /// Includes the terminal `done`/`canceled` history. On a remote backend
    /// that is the full, expensive sweep, so only paths that genuinely need
    /// every issue (migrate, reconcile, dependency resolution) call this; the
    /// render and poll paths use [`IssueStore::list_open`] instead.
    fn list(&self) -> Result<Vec<IssueFile>>;

    /// Everything on the board except terminal history — the board the render
    /// and poll paths (pollers, sidebar, `zen scan`, the orchestrator drain,
    /// unfiltered `issue list`) actually need.
    ///
    /// For a remote backend a closed issue is always terminal, so this is the
    /// cheap "open issues only" read rather than [`IssueStore::list`]'s
    /// full-history sweep — the `github` backend overrides it to request
    /// `state=open`. The default is [`IssueStore::list`], correct for the
    /// `file_system` backend (a directory read is already cheap, and the
    /// terminal lanes cost nothing) and for the process-local cache (which
    /// serves its one already-fetched board snapshot); a caller that receives
    /// the extra terminal cards from those backends filters to the active
    /// statuses it cares about anyway, so a superset is safe.
    fn list_open(&self) -> Result<Vec<IssueFile>> {
        self.list()
    }

    /// [`IssueStore::list_open`] read from the backend now, never served from a
    /// cache: for a write that computes from the board (a merged column's
    /// order), where an issue the cache hasn't seen yet makes the result wrong
    /// for good, not just late. The default suits every uncached store.
    fn list_open_live(&self) -> Result<Vec<IssueFile>> {
        self.list_open()
    }

    /// Only the terminal history — the `done`/`canceled` cards the Kanban's
    /// terminal columns and `issue list --status done|canceled` render.
    ///
    /// The counterpart to [`IssueStore::list_open`]: on a remote backend a
    /// closed issue is always terminal, so the `github` backend overrides this
    /// to request `state=closed` in a single sweep and the process cache serves
    /// both terminal columns from it (rather than two per-column sweeps). Kept
    /// off the render/poll hot path — only the Kanban's terminal columns read
    /// it, on a slow cadence behind the cache. The default is
    /// [`IssueStore::list`], correct for the `file_system` backend (its
    /// per-status read is already a cheap directory scan) and for any caller
    /// that filters the returned superset to the terminal columns it wants.
    fn list_closed(&self) -> Result<Vec<IssueFile>> {
        self.list()
    }

    /// One page of the terminal `done`/`canceled` history, newest-closed first
    /// — the on-demand done-column read (`Plans/github-issue-caching-and-rate-
    /// limits.md` §4). `after` is the [`ClosedPage::next_cursor`] from a prior
    /// page, or `None` for the first page.
    ///
    /// The done column is history that only the Issues board renders, so it is
    /// loaded a page at a time and never on the refresh cadence. The `github`
    /// backend overrides this with a single GraphQL query (`states: [CLOSED]`,
    /// first 50, ordered by `updatedAt` desc) that carries the pagination cursor
    /// and the token budget. The default returns every terminal card from
    /// [`list_closed`] as one un-paginated page — correct for the `file_system`
    /// backend (a cheap local read) and for any backend whose `list_closed` is
    /// already the whole terminal history.
    ///
    /// [`list_closed`]: IssueStore::list_closed
    fn closed_page(&self, _after: Option<&str>) -> Result<ClosedPage> {
        let issues = self
            .list_closed()?
            .into_iter()
            .filter(|f| is_terminal_column(&f.task.column))
            .collect();
        Ok(ClosedPage {
            issues,
            ..ClosedPage::default()
        })
    }

    /// [`closed_page`](Self::closed_page)'s first page for a board: a surface
    /// that stays up and reads its history over and over. It's the page saved
    /// on this computer, at once and whatever its age, with an old one
    /// refreshed in the background for a later read to pick up. The read waits
    /// for the tracker only when nothing is saved.
    ///
    /// `retry` is the user asking for a refresh now, after one failed
    /// ([`ClosedPage::stale`]); otherwise a failing tracker is left alone for
    /// the board's refresh cadence. The default is `closed_page`, right for a
    /// backend whose history is already on this computer.
    fn board_history(&self, _retry: bool) -> Result<ClosedPage> {
        self.closed_page(None)
    }

    /// The whole board tagged with its freshness ([`BoardState`]) so a render
    /// surface can paint a cold process instantly — from the on-disk snapshot
    /// when one exists, or a loading indicator when none does — instead of
    /// blocking on a multi-second remote sweep before first paint.
    ///
    /// The default is [`BoardState::Warm`] over [`IssueStore::list`]: correct
    /// for the local `file_system` backend, whose reads are cheap and always
    /// authoritative. Only the remote-backed cache overrides it to serve a
    /// disk snapshot and report `Stale` / `Cold`.
    fn list_state(&self) -> Result<BoardState> {
        Ok(BoardState::Warm(self.list()?))
    }

    /// Read the open board for the daemon's board-index refresh, incrementally
    /// when the backend supports it.
    ///
    /// `since` is the previous index's `fetched_at` watermark, or `None` to force
    /// a cold full read (a first run, or a torn prior index). `previous` is the
    /// last published open board, which an incremental backend merges its delta
    /// onto; it is ignored on a cold read. The returned [`BoardRead`] carries the
    /// new open board plus the token budget the read observed.
    ///
    /// The default ignores incrementality and returns a full [`list_open`] with
    /// no budget — correct for the `file_system` backend (a free local read) and
    /// the process cache (which serves its one snapshot). The `github` backend
    /// overrides it with the incremental GraphQL path: a cold read fetches every
    /// open issue in one query, and a warm tick fetches only issues touched since
    /// `since` (including ones just closed, so terminal transitions leave the
    /// open index) — so a quiet board costs a single GraphQL point.
    ///
    /// [`list_open`]: IssueStore::list_open
    fn refresh_board(
        &self,
        since: Option<DateTime<Utc>>,
        previous: &[IssueFile],
    ) -> Result<BoardRead> {
        let _ = (since, previous);
        Ok(BoardRead {
            board: self.list_open()?,
            numbers: Vec::new(),
            remaining: None,
            reset: None,
            rest_fallback: false,
            // A backend with no view of GitHub state cannot observe a reopen.
            reopened: Vec::new(),
            // No tracker identity to resolve on a non-GitHub backend.
            viewer_login: None,
            rules: None,
        })
    }

    /// The fingerprint of the board rules this store applies
    /// ([`crate::board_rules::rules_fingerprint`]), or `None` when it applies
    /// none. The daemon compares it with the published index's to notice a
    /// rules edit.
    fn rules_fingerprint(&self) -> Option<String> {
        None
    }

    /// Rebuild the board from what the store already holds, with no backend
    /// call: the answer to a rules edit. `previous` is the published board
    /// (an issue that stops matching is held only if it was on it). `None`
    /// when the store holds nothing to rebuild from; the daemon then reads.
    fn republish(&self, previous: &[IssueFile]) -> Result<Option<BoardRead>> {
        let _ = previous;
        Ok(None)
    }

    /// One tracker issue, read fresh, as board rules see it: what
    /// `shelbi issue why` falls back to for an issue that is neither on the
    /// published board nor in the scan cache (a closed one, one that joined
    /// since the last read). One request. `None` when this backend can't
    /// answer it (no rule facts yet: the filesystem board, Linear for now).
    fn why_subject(&self, target: WhyTarget<'_>) -> Result<Option<WhySubject>> {
        let _ = target;
        Ok(None)
    }

    /// Fetch a freshly-read copy of several issues by id in as few backend round
    /// trips as the backend allows — the batch sibling of [`IssueStore::get`].
    ///
    /// Returns the issues that exist, in no guaranteed order; ids with no issue
    /// are simply absent from the result (never an error). The default resolves
    /// each id through [`IssueStore::get`] one at a time — correct for the
    /// `file_system` backend (a cheap local read) and the process cache. The
    /// `github` backend overrides it to resolve every id to a number and pull
    /// them all in **one aliased GraphQL request** (`a: issue(number: …) { … } b:
    /// …`), one point each and a single round trip — the read the orchestrator
    /// drain and `zen scan` use when they need fresh copies of a handful of
    /// specific issues rather than the whole published board index.
    fn fetch_many(&self, ids: &[&str]) -> Result<Vec<IssueFile>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(tf) = self.get(id)? {
                out.push(tf);
            }
        }
        Ok(out)
    }

    /// Like [`fetch_many`](IssueStore::fetch_many), but **isolates per-id
    /// failures**: returns the issues that resolved *and* the ids whose fetch
    /// errored (a transient blip, a rate-limit park, a query GitHub rejected).
    /// An id that resolved to no issue is a miss — absent from both lists, same
    /// as `fetch_many`.
    ///
    /// The distinction matters to a caller that caches results and retries
    /// failures: one failing id must neither discard the others' results nor be
    /// mistaken for a confirmed miss. The caller caches the resolved ids,
    /// negative-caches the misses, and retries only the failed ids under its own
    /// backoff. This is the read the Activity feed's title hydration uses so a
    /// single bad id can't send it into a per-pass retry storm.
    ///
    /// The default resolves each id through [`get`](IssueStore::get) one at a
    /// time, catching its error into the failed list — correct for the
    /// `file_system` backend and the process cache. The `github` backend
    /// overrides it to resolve each id to a number independently (failures
    /// isolated) and pull the resolved numbers in one aliased request.
    fn fetch_many_partial(&self, ids: &[&str]) -> Result<(Vec<IssueFile>, Vec<String>)> {
        let mut out = Vec::with_capacity(ids.len());
        let mut failed = Vec::new();
        for id in ids {
            match self.get(id) {
                Ok(Some(tf)) => out.push(tf),
                Ok(None) => {}
                Err(_) => failed.push((*id).to_string()),
            }
        }
        Ok((out, failed))
    }

    /// Every issue in a single status column, in priority order.
    fn list_in_status(&self, status: &Column) -> Result<Vec<IssueFile>>;

    /// One issue by id, or `None` when no such issue exists.
    fn get(&self, id: &str) -> Result<Option<IssueFile>>;

    /// Create an issue from `spec`, returning it as stored (with its assigned
    /// priority and timestamps). Errors if the id already exists.
    fn add(&self, spec: NewIssue) -> Result<Issue>;

    /// [`IssueStore::add`], also returning the tracker assignees the backend
    /// recorded on the new issue, so a create can warn when it didn't end up
    /// assigned to the user (see [`crate::ownership::creation_warning`]), and
    /// what a create under the board rules has to say ([`Added`]). The
    /// default reports nothing beyond the issue, right for a backend with no
    /// assignee concept.
    fn add_with_assignees(&self, spec: NewIssue) -> Result<Added> {
        Ok(Added::plain(self.add(spec)?))
    }

    /// The authenticated tracker login, for the ownership gate
    /// ([`crate::ownership`]). `None` for a backend with no tracker identity
    /// (the filesystem board), or when it can't be resolved.
    fn viewer_login(&self) -> Option<String> {
        None
    }

    /// Assign issue `id` to the authenticated tracker user (the explicit
    /// `--take` claim), returning its tracker assignees after the write. A
    /// backend with no assignee concept refuses.
    fn claim(&self, id: &str) -> Result<Vec<String>> {
        Err(shelbi_core::Error::Other(format!(
            "issue `{id}` can't be claimed: this issue tracker has no assignees"
        )))
    }

    /// Move an issue to status `to`. Returns `Some(StatusMove)` when the status
    /// actually changed, `None` when the issue was already there. `reason` is
    /// carried for backends that persist it (e.g. a GitHub comment); the
    /// filesystem backend records the move in the event log via the caller.
    fn move_status(&self, id: &str, to: &Column, reason: &str) -> Result<Option<StatusMove>>;

    /// Reposition an issue within its current column.
    fn set_priority(&self, id: &str, pos: PrioMove) -> Result<()>;

    /// Apply a partial field update. A no-op (and no `updated_at` bump) when
    /// `fields` is empty or leaves every value unchanged.
    fn set_fields(&self, id: &str, fields: IssueFields) -> Result<()>;

    /// Cancel an issue: move it to the terminal `canceled` status and drop any
    /// workspace assignment. Returns the move like [`IssueStore::move_status`].
    fn cancel(&self, id: &str, reason: &str) -> Result<Option<StatusMove>>;

    /// Move an issue to status `to` **and** clear its workspace assignment in a
    /// single write. The generalization of [`IssueStore::cancel`] (which is this
    /// with `to = canceled`): an agent-driven transition can land the card in an
    /// *active* status, where a stale `assigned_to` would make the closed
    /// workspace's supervisor relaunch it. Returns `Some(StatusMove)` when the
    /// status changed (the owner is still cleared when it did not).
    fn move_status_and_unassign(
        &self,
        id: &str,
        to: &Column,
        reason: &str,
    ) -> Result<Option<StatusMove>>;

    /// Delete an issue outright. Idempotent — deleting a missing issue is `Ok`.
    /// Callers that keep a column contiguous follow this with
    /// [`IssueStore::renumber`].
    fn delete(&self, id: &str) -> Result<()>;

    /// Renumber a status column so its priorities are the contiguous
    /// `0..len` again — the repair a delete or an out-of-band edit leaves for.
    fn renumber(&self, status: &Column) -> Result<()>;

    /// Unload a review-status issue from its slot at the operator's request:
    /// clear `assigned_to` and set a durable "parked" marker so the review
    /// auto-loader and the stranded-slot resume both leave it alone until it is
    /// explicitly loaded again. Returns the workspace it was unassigned from, if
    /// any. See [`crate::park_review_task`].
    fn park_review(&self, id: &str) -> Result<Option<String>>;

    /// Clear an issue's parked marker if present (idempotent). Called on any
    /// fresh dispatch/assignment so a re-served or reworked issue stops being
    /// skipped by the auto-loader. See [`crate::clear_task_parked`].
    fn clear_parked(&self, id: &str) -> Result<()>;

    /// **Reject** a review-status issue: append the reviewer's `reason` to the
    /// issue body as a dated feedback section and bounce the card back to the
    /// `ready` status, clearing its workspace assignment — all as one atomic
    /// operation, so a crash can't leave the card edited-but-not-moved or
    /// unowned-but-still-in-review. `date` is the pre-formatted rejection date
    /// stamped into the section header (passed in for testability). The caller
    /// resolves `ready` from the issue's workflow (the same way it resolves the
    /// accept target for [`IssueStore::move_status`]), keeping the workflow layer
    /// out of the store. Returns `Some(StatusMove)` when the status changed; the
    /// body edit and owner-clear still land (returning `None`) when the card was
    /// already in `ready`. See [`crate::reject_review_task_to`].
    fn reject_review(
        &self,
        id: &str,
        ready: &Column,
        reason: &str,
        date: &str,
    ) -> Result<Option<StatusMove>>;

    /// Everything that changed since `since`, plus the cursor to pass next time.
    fn poll_changes(&self, since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)>;

    /// The cursor a watcher starts from after reading `board` as its baseline:
    /// the board's high-water `updated_at`, so the next
    /// [`poll_changes`](IssueStore::poll_changes) reports only later edits. A
    /// [`crate::SplitStore`] keeps a watermark per half.
    fn seed_cursor(&self, board: &[IssueFile]) -> Cursor {
        board
            .iter()
            .map(|tf| tf.task.updated_at)
            .max()
            .map(Cursor::at)
            .unwrap_or_else(Cursor::start)
    }

    /// Whether `id` has the shape of the tracker's own fallback ids (a bare
    /// number on GitHub, `<team-key>-<number>` on Linear), which a new local
    /// issue must not take (plan D8): the tracker could mint the same id
    /// later. Always `false` for a store with no tracker.
    fn is_native_id(&self, _id: &str) -> bool {
        false
    }

    /// An issue's comments, oldest first.
    fn list_comments(&self, id: &str) -> Result<Vec<IssueComment>>;

    /// Append a comment to an issue and return it as stored.
    fn add_comment(&self, id: &str, body: &str) -> Result<IssueComment>;
}

/// The markdown-on-disk board backend: today's `~/.shelbi/projects/<name>/tasks/`
/// files, behind the [`IssueStore`] trait. A cheap handle — it holds only the
/// project name and resolves paths per call, so it is fine to construct one per
/// operation.
#[derive(Debug, Clone)]
pub struct FileSystemStore {
    project: String,
    /// Whether [`IssueStore::add`] checks `depends_on` against this board.
    /// Off for the local half of a [`crate::SplitStore`], which checks the
    /// union of both halves itself (a local issue may depend on a tracker one).
    check_deps: bool,
}

impl FileSystemStore {
    /// A store bound to `project` (the registry alias / on-disk directory name).
    pub fn new(project: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            check_deps: true,
        }
    }

    /// The local half of a [`crate::SplitStore`]: dependencies are checked
    /// by the split store, over both halves. Also the store for a reader that
    /// wants a tracker project's local issues alone (their frontmatter owners).
    pub fn local_half(project: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            check_deps: false,
        }
    }

    /// The project name this store is bound to.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// `<project_dir>/comments/<id>/` — where an issue's comment files live.
    /// A sibling of `tasks/`, so the `*.md` task scan never sees comments.
    fn comments_dir(&self, id: &str) -> Result<PathBuf> {
        shelbi_core::validate_task_id(id)?;
        Ok(crate::project_dir(&self.project)?
            .join("comments")
            .join(id))
    }
}

impl IssueStore for FileSystemStore {
    fn list(&self) -> Result<Vec<IssueFile>> {
        crate::list_tasks(&self.project)
    }

    fn list_in_status(&self, status: &Column) -> Result<Vec<IssueFile>> {
        crate::list_column(&self.project, status.clone())
    }

    fn get(&self, id: &str) -> Result<Option<IssueFile>> {
        // Missing file -> None; a genuine parse / id-mismatch error propagates.
        if !crate::task_path(&self.project, id)?.exists() {
            return Ok(None);
        }
        Ok(Some(crate::load_task(&self.project, id)?))
    }

    fn add(&self, spec: NewIssue) -> Result<Issue> {
        let now = Utc::now();
        // Append to the destination column unless an explicit slot was given —
        // the same rule `shelbi task add` has always used.
        let priority = match spec.priority {
            Some(p) => p,
            None => crate::list_column(&self.project, spec.column.clone())?.len() as u32,
        };
        let issue = Issue {
            id: spec.id,
            title: spec.title,
            column: spec.column,
            priority,
            assigned_to: None,
            workflow: spec.workflow,
            branch: spec.branch,
            pr: spec.pr,
            depends_on: spec.depends_on,
            prefers_machine: spec.prefers_machine,
            zen: spec.zen,
            launch: spec.launch,
            created_at: now,
            updated_at: now,
            params: spec.params,
        };
        // Reject self-references, unknown dep ids, and cycles before the card
        // lands — the same guard `shelbi task add` ran, now the store's job so
        // every `add` caller (and every backend) enforces it.
        if self.check_deps && !issue.depends_on.is_empty() {
            let existing = crate::list_tasks(&self.project)?;
            crate::validate_depends_on(&issue, &existing)?;
        }
        crate::create_task(&self.project, &issue, &spec.body)?;
        Ok(issue)
    }

    fn move_status(&self, id: &str, to: &Column, _reason: &str) -> Result<Option<StatusMove>> {
        Ok(crate::move_task(&self.project, id, to.clone())?.map(Into::into))
    }

    fn set_priority(&self, id: &str, pos: PrioMove) -> Result<()> {
        let target = match pos {
            PrioMove::Set(n) => n,
            _ => {
                // Top/Bottom/Up/Down resolve against the issue's current index
                // in its column. Reads outside the write lock are fine: the
                // absolute `set_task_priority` re-derives the index under the
                // lock and clamps, so a concurrent reorder can only cost this
                // move a slot, never corrupt the column.
                let issue = crate::load_task(&self.project, id)?;
                let col = crate::list_column(&self.project, issue.task.column)?;
                let idx = col
                    .iter()
                    .position(|tf| tf.task.id == id)
                    .ok_or_else(|| Error::Other(format!("issue `{id}` not in its own column?")))?;
                let last = col.len().saturating_sub(1);
                match pos {
                    PrioMove::Top => 0,
                    PrioMove::Bottom => last as u32,
                    PrioMove::Up => idx.saturating_sub(1) as u32,
                    PrioMove::Down => (idx + 1).min(last) as u32,
                    PrioMove::Set(_) => unreachable!(),
                }
            }
        };
        crate::set_task_priority(&self.project, id, target)
    }

    fn set_fields(&self, id: &str, fields: IssueFields) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        // Load -> mutate -> save under the per-project task lock, so a
        // concurrent writer touching a *different* field on the same card
        // can't be clobbered by a stale whole-issue write (the same guarantee
        // the single-field `set_task_branch` provides). Skip the write and the
        // `updated_at` bump when nothing actually changed.
        let _lock = crate::lock_tasks(&self.project)?;
        let mut tf = crate::load_task(&self.project, id)?;
        let mut changed = false;
        if let Some(branch) = fields.branch {
            if tf.task.branch != branch {
                tf.task.branch = branch;
                changed = true;
            }
        }
        if let Some(depends_on) = fields.depends_on {
            if tf.task.depends_on != depends_on {
                tf.task.depends_on = depends_on;
                changed = true;
            }
        }
        if let Some(prefers_machine) = fields.prefers_machine {
            if tf.task.prefers_machine != prefers_machine {
                tf.task.prefers_machine = prefers_machine;
                changed = true;
            }
        }
        if let Some(assigned_to) = fields.assigned_to {
            if tf.task.assigned_to != assigned_to {
                tf.task.assigned_to = assigned_to;
                changed = true;
            }
        }
        if let Some(title) = fields.title {
            if tf.task.title != title {
                tf.task.title = title;
                changed = true;
            }
        }
        if let Some(workflow) = fields.workflow {
            if tf.task.workflow != workflow {
                tf.task.workflow = workflow;
                changed = true;
            }
        }
        // The body is not frontmatter, so it is compared and swapped on `tf`
        // directly rather than on `tf.task`.
        if let Some(body) = fields.body {
            if tf.body != body {
                tf.body = body;
                changed = true;
            }
        }
        if let Some(pr) = fields.pr {
            if tf.task.pr != pr {
                tf.task.pr = pr;
                changed = true;
            }
        }
        if let Some(zen) = fields.zen {
            if tf.task.zen != zen {
                tf.task.zen = zen;
                changed = true;
            }
        }
        if let Some(launch) = fields.launch {
            if tf.task.launch != launch {
                tf.task.launch = launch;
                changed = true;
            }
        }
        changed |= apply_param_edits(&mut tf.task.params, fields.params);
        if !changed {
            return Ok(());
        }
        tf.task.updated_at = Utc::now();
        crate::save_task_unlocked(&self.project, &tf.task, &tf.body)
    }

    fn cancel(&self, id: &str, reason: &str) -> Result<Option<StatusMove>> {
        // Cancel is move-and-unassign to the terminal `canceled` status: drop
        // any owner so the pane supervisor doesn't relaunch a canceled card on
        // its old workspace (same reasoning as the release-to-todo path).
        self.move_status_and_unassign(id, &Column::canceled(), reason)
    }

    fn move_status_and_unassign(
        &self,
        id: &str,
        to: &Column,
        _reason: &str,
    ) -> Result<Option<StatusMove>> {
        Ok(crate::move_task_and_unassign(&self.project, id, to.clone())?.map(Into::into))
    }

    fn delete(&self, id: &str) -> Result<()> {
        crate::delete_task(&self.project, id)
    }

    fn renumber(&self, status: &Column) -> Result<()> {
        crate::renumber_column(&self.project, status.clone())
    }

    fn park_review(&self, id: &str) -> Result<Option<String>> {
        crate::park_review_task(&self.project, id)
    }

    fn clear_parked(&self, id: &str) -> Result<()> {
        crate::clear_task_parked(&self.project, id)
    }

    fn reject_review(
        &self,
        id: &str,
        ready: &Column,
        reason: &str,
        date: &str,
    ) -> Result<Option<StatusMove>> {
        Ok(crate::reject_review_task_to(&self.project, id, ready, reason, date)?.map(Into::into))
    }

    fn poll_changes(&self, since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)> {
        let issues = crate::list_tasks(&self.project)?;
        let mut changes = Vec::new();
        let mut high = since.watermark();

        for tf in issues {
            let updated = tf.task.updated_at;
            high = Some(high.map_or(updated, |h| h.max(updated)));
            // Only surface changes once the cursor has advanced past `start`;
            // the first poll just establishes the high-water mark.
            if since.watermark().is_some_and(|w| updated > w) {
                changes.push(IssueChange::Upserted(Box::new(tf)));
            }
        }

        // New comments across all issues (created strictly after the cursor).
        // Only meaningful once the cursor has advanced past `start`.
        if let Some(w) = since.watermark() {
            for (issue_id, comment) in self.all_comments()? {
                if comment.created_at > w {
                    high = Some(high.map_or(comment.created_at, |h| h.max(comment.created_at)));
                    changes.push(IssueChange::CommentAdded { issue_id, comment });
                }
            }
        }

        Ok((changes, Cursor::half(high)))
    }

    fn list_comments(&self, id: &str) -> Result<Vec<IssueComment>> {
        let dir = self.comments_dir(id)?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let text = crate::read_to_string_at(&path)?;
            let (front, body) = crate::split_frontmatter(&text)
                .ok_or_else(|| Error::Other(format!("comment {} missing frontmatter", path.display())))?;
            let meta: CommentMeta = yaml_serde::from_str(front)?;
            out.push(IssueComment {
                id: stem,
                author: meta.author,
                created_at: meta.created_at,
                // The frontmatter format guarantees exactly one trailing
                // newline on the body; strip it so a comment round-trips to
                // the text that was passed to `add_comment`.
                body: strip_one_trailing_newline(body),
            });
        }
        // Sequence-numbered filenames sort lexically into creation order
        // because they are zero-padded.
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn add_comment(&self, id: &str, body: &str) -> Result<IssueComment> {
        // The issue must exist — a comment on a missing card would be
        // orphaned and never surfaced. `get` also validates the id.
        if self.get(id)?.is_none() {
            return Err(Error::Other(format!("issue `{id}` not found")));
        }
        let dir = self.comments_dir(id)?;
        crate::ensure_dir(&dir)?;
        // Next sequence number = one past the current max. Bounded fan-out
        // (comment counts are small) and no separate counter file to keep in
        // sync. Comments are single-writer in practice (the orchestrator), so
        // the read-then-write is not locked; if that changes, wrap it in the
        // task lock like the column mutations.
        let next = self
            .list_comments(id)?
            .iter()
            .filter_map(|c| c.id.parse::<u64>().ok())
            .max()
            .map_or(1, |m| m + 1);
        let seq = format!("{next:04}");
        let created_at = Utc::now();
        let meta = CommentMeta {
            author: None,
            created_at,
        };
        let path = dir.join(format!("{seq}.md"));
        crate::write_frontmatter_file(&path, &meta, body)?;
        Ok(IssueComment {
            id: seq,
            author: None,
            created_at,
            // Match what `list_comments` will read back for this comment.
            body: strip_one_trailing_newline(body),
        })
    }
}

/// Drop a single trailing `\n` — the one the frontmatter file format appends
/// — so a stored body round-trips to the text a caller passed in.
fn strip_one_trailing_newline(s: &str) -> String {
    s.strip_suffix('\n').unwrap_or(s).to_string()
}

impl FileSystemStore {
    /// Flatten every issue's comments into `(issue_id, comment)` pairs — the
    /// scan `poll_changes` walks to spot newly added comments.
    fn all_comments(&self) -> Result<Vec<(String, IssueComment)>> {
        let base = crate::project_dir(&self.project)?.join("comments");
        if !base.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&base)? {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            let Some(issue_id) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            for comment in self.list_comments(issue_id)? {
                out.push((issue_id.to_string(), comment));
            }
        }
        Ok(out)
    }
}

impl From<(Column, Column, String)> for StatusMove {
    fn from((from, to, workflow): (Column, Column, String)) -> Self {
        StatusMove { from, to, workflow }
    }
}

/// Frontmatter of a stored comment file. The body is the comment prose.
#[derive(Debug, Serialize, Deserialize)]
struct CommentMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK as TEST_LOCK;
    use std::path::PathBuf;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-issue-store-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn spec(id: &str, column: Column) -> NewIssue {
        NewIssue::new(id, id.replace('-', " "), column, "body\n")
    }

    #[test]
    fn add_get_list_round_trip() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        let issue = store.add(spec("a", Column::todo())).unwrap();
        assert_eq!(issue.id, "a");
        assert_eq!(issue.priority, 0); // appended to an empty column

        let got = store.get("a").unwrap().expect("issue exists");
        assert_eq!(got.task.id, "a");
        assert_eq!(got.body, "body\n");
        assert!(store.get("missing").unwrap().is_none());

        // A second add appends after the first.
        let b = store.add(spec("b", Column::todo())).unwrap();
        assert_eq!(b.priority, 1);
        assert_eq!(store.list().unwrap().len(), 2);
        assert_eq!(store.list_in_status(&Column::todo()).unwrap().len(), 2);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn every_read_path_says_a_file_system_issue_is_local() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");
        store.add(spec("a", Column::todo())).unwrap();
        store.add(spec("b", Column::done())).unwrap();

        let reads: Vec<(&str, Vec<IssueFile>)> = vec![
            ("list", store.list().unwrap()),
            ("list_open", store.list_open().unwrap()),
            ("list_closed", store.list_closed().unwrap()),
            ("list_in_status", store.list_in_status(&Column::todo()).unwrap()),
            ("list_state", store.list_state().unwrap().into_issues()),
            ("get", store.get("a").unwrap().into_iter().collect()),
            ("fetch_many", store.fetch_many(&["a", "b"]).unwrap()),
            ("fetch_many_partial", store.fetch_many_partial(&["a"]).unwrap().0),
            ("closed_page", store.closed_page(None).unwrap().issues),
        ];
        for (path, read) in reads {
            assert!(!read.is_empty(), "{path}");
            for tf in read {
                assert_eq!(tf.home, crate::IssueHome::Local, "{path}: {}", tf.task.id);
            }
        }
        let long_ago = Cursor::at(chrono::Utc::now() - chrono::Duration::hours(1));
        let (changes, _) = store.poll_changes(&long_ago).unwrap();
        let upserted: Vec<IssueFile> = changes
            .into_iter()
            .filter_map(|c| match c {
                IssueChange::Upserted(tf) => Some(*tf),
                _ => None,
            })
            .collect();
        assert_eq!(upserted.len(), 2, "poll_changes reports both");
        assert!(upserted.iter().all(|tf| tf.home.is_local()), "poll_changes");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn add_rejects_duplicate_id() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();
        assert!(store.add(spec("a", Column::todo())).is_err());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn add_validates_depends_on() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        let with_ghost_dep = || {
            let mut s = spec("a", Column::todo());
            s.depends_on = vec!["ghost".into()];
            s
        };
        // A dependency on an id that doesn't exist is rejected.
        assert!(store.add(with_ghost_dep()).is_err());

        // With the dependency present, the add succeeds.
        store.add(spec("ghost", Column::todo())).unwrap();
        assert!(store.add(with_ghost_dep()).is_ok());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_status_reports_move_then_none_when_already_there() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();
        let mv = store
            .move_status("a", &Column::in_progress(), "start")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.from, Column::todo());
        assert_eq!(mv.to, Column::in_progress());

        assert!(store
            .move_status("a", &Column::in_progress(), "again")
            .unwrap()
            .is_none());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_priority_top_bottom_and_set() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        for id in ["a", "b", "c"] {
            store.add(spec(id, Column::todo())).unwrap();
        }
        // c starts last; send it to the top.
        store.set_priority("c", PrioMove::Top).unwrap();
        let ids: Vec<_> = store
            .list_in_status(&Column::todo())
            .unwrap()
            .into_iter()
            .map(|tf| tf.task.id)
            .collect();
        assert_eq!(ids, vec!["c", "a", "b"]);

        // Now push c back to the bottom via an absolute Set past the end.
        store.set_priority("c", PrioMove::Set(99)).unwrap();
        let ids: Vec<_> = store
            .list_in_status(&Column::todo())
            .unwrap()
            .into_iter()
            .map(|tf| tf.task.id)
            .collect();
        assert_eq!(ids, vec!["a", "b", "c"]);

        // Up moves one slot toward the top.
        store.set_priority("c", PrioMove::Up).unwrap();
        let ids: Vec<_> = store
            .list_in_status(&Column::todo())
            .unwrap()
            .into_iter()
            .map(|tf| tf.task.id)
            .collect();
        assert_eq!(ids, vec!["a", "c", "b"]);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_fields_updates_and_is_noop_when_unchanged() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::in_progress())).unwrap();
        let before = store.get("a").unwrap().unwrap().task.updated_at;

        store
            .set_fields(
                "a",
                IssueFields {
                    branch: Some(Some("jlong/a".into())),
                    assigned_to: Some(Some("alpha".into())),
                    depends_on: Some(vec!["b".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.branch.as_deref(), Some("jlong/a"));
        assert_eq!(after.assigned_to.as_deref(), Some("alpha"));
        assert_eq!(after.depends_on, vec!["b".to_string()]);
        assert!(after.updated_at >= before);

        // Setting the identical values again is a no-op: updated_at unchanged.
        let stamp = after.updated_at;
        store
            .set_fields(
                "a",
                IssueFields {
                    branch: Some(Some("jlong/a".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.updated_at, stamp);

        // Empty update: also a no-op.
        store.set_fields("a", IssueFields::default()).unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.updated_at, stamp);

        // Clearing a field.
        store
            .set_fields(
                "a",
                IssueFields {
                    assigned_to: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_fields_changes_params_by_key_and_zen_and_launch() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");
        let mut new = spec("a", Column::todo());
        new.params.insert("keep".into(), yaml_serde::Value::from(3));
        store.add(new).unwrap();

        let param = |key: &str, value: Option<&str>| IssueFields {
            params: BTreeMap::from([(key.to_string(), value.map(yaml_serde::Value::from))]),
            ..Default::default()
        };
        store.set_fields("a", param("task", Some("parent"))).unwrap();
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.param_str("task"), Some("parent"));
        assert_eq!(after.params.get("keep"), Some(&yaml_serde::Value::from(3)));

        // Re-setting the same value and clearing an unset key change nothing.
        let stamp = after.updated_at;
        store.set_fields("a", param("task", Some("parent"))).unwrap();
        store.set_fields("a", param("gone", None)).unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.updated_at, stamp);

        store.set_fields("a", param("task", None)).unwrap();
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.param_str("task"), None);
        assert_eq!(after.params.len(), 1);

        let zen = IssueZenConfig {
            checks_only: vec!["lint".into()],
            ..Default::default()
        };
        let launch = IssueLaunchConfig {
            model: Some("opus".into()),
            ..Default::default()
        };
        store
            .set_fields(
                "a",
                IssueFields {
                    zen: Some(Some(zen.clone())),
                    launch: Some(Some(launch.clone())),
                    ..Default::default()
                },
            )
            .unwrap();
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.zen, Some(zen));
        assert_eq!(after.launch, Some(launch));

        store
            .set_fields(
                "a",
                IssueFields {
                    zen: Some(None),
                    launch: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!((after.zen, after.launch), (None, None));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn cancel_moves_to_canceled_and_clears_owner() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::in_progress())).unwrap();
        store
            .set_fields(
                "a",
                IssueFields {
                    assigned_to: Some(Some("alpha".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        let mv = store.cancel("a", "obsolete").unwrap().expect("moved");
        assert_eq!(mv.to, Column::canceled());
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.column, Column::canceled());
        assert_eq!(after.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_fields_edits_title_workflow_and_body() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();
        store
            .set_fields(
                "a",
                IssueFields {
                    title: Some("New title".into()),
                    workflow: Some(Some("app".into())),
                    body: Some("# Rewritten\n\ncontent\n".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let after = store.get("a").unwrap().unwrap();
        assert_eq!(after.task.title, "New title");
        assert_eq!(after.task.workflow.as_deref(), Some("app"));
        assert_eq!(after.body, "# Rewritten\n\ncontent\n");

        // Clearing the workflow back to the project default.
        store
            .set_fields(
                "a",
                IssueFields {
                    workflow: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.workflow, None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn delete_then_renumber_keeps_column_contiguous() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();
        store.add(spec("b", Column::todo())).unwrap();
        store.add(spec("c", Column::todo())).unwrap();

        store.delete("b").unwrap();
        assert!(store.get("b").unwrap().is_none());
        store.renumber(&Column::todo()).unwrap();

        let col = store.list_in_status(&Column::todo()).unwrap();
        let ids: Vec<_> = col.iter().map(|tf| tf.task.id.clone()).collect();
        let prios: Vec<_> = col.iter().map(|tf| tf.task.priority).collect();
        assert_eq!(ids, vec!["a", "c"]);
        assert_eq!(prios, vec![0, 1]);

        // Delete is idempotent.
        store.delete("b").unwrap();

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_status_and_unassign_clears_owner() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::review())).unwrap();
        store
            .set_fields(
                "a",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        let mv = store
            .move_status_and_unassign("a", &Column::todo(), "workspace:stop")
            .unwrap()
            .expect("moved");
        assert_eq!(mv.to, Column::todo());
        let after = store.get("a").unwrap().unwrap().task;
        assert_eq!(after.column, Column::todo());
        assert_eq!(after.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn park_review_sets_marker_and_clear_parked_removes_it() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::review())).unwrap();
        store
            .set_fields(
                "a",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        let was = store.park_review("a").unwrap();
        assert_eq!(was.as_deref(), Some("review-1"));
        assert!(crate::is_task_parked("p", "a").unwrap());
        // Parking clears the assignment.
        assert_eq!(store.get("a").unwrap().unwrap().task.assigned_to, None);

        store.clear_parked("a").unwrap();
        assert!(!crate::is_task_parked("p", "a").unwrap());
        // Clearing again is idempotent.
        store.clear_parked("a").unwrap();

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn reject_review_appends_feedback_moves_to_ready_and_unassigns() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::review())).unwrap();
        store
            .set_fields(
                "a",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        let mv = store
            .reject_review("a", &Column::todo(), "restore the handler", "2026-09-03")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.from, Column::review());
        assert_eq!(mv.to, Column::todo());

        let after = store.get("a").unwrap().unwrap();
        assert_eq!(after.task.column, Column::todo());
        assert_eq!(after.task.assigned_to, None);
        assert!(after.body.contains("Review feedback (rejected 2026-09-03)"));
        assert!(after.body.contains("restore the handler"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn comments_round_trip_and_order() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();
        assert!(store.list_comments("a").unwrap().is_empty());

        let c1 = store.add_comment("a", "first").unwrap();
        let c2 = store.add_comment("a", "second").unwrap();
        assert_eq!(c1.id, "0001");
        assert_eq!(c2.id, "0002");

        let comments = store.list_comments("a").unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].body, "first");
        assert_eq!(comments[1].body, "second");

        // A comment on a missing issue is refused.
        assert!(store.add_comment("missing", "x").is_err());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn resolve_file_system_returns_a_working_store() {
        use shelbi_core::{GithubConnection, IssueTrackerConfig};

        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Default (and explicit file_system) resolves to a live store.
        let store = resolve_issue_store("p", &IssueTrackerConfig::default()).unwrap();
        store.add(spec("a", Column::todo())).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);

        // A staged github block alongside file_system does not block resolution.
        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::FileSystem,
            github: Some(GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        assert!(resolve_issue_store("p", &cfg).is_ok());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn resolve_github_returns_a_live_store() {
        use shelbi_core::{GithubConnection, IssueTrackerConfig};

        // Resolution touches per-project state paths, so mount a throwaway home
        // rather than reading the developer's live `~/.shelbi`.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A valid github config now resolves to a live [`GitHubStore`] (the
        // write path landed) rather than a typed "unimplemented" error.
        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        // No network / gh call happens at construction — the store is a cheap
        // handle that resolves auth lazily per API call.
        assert!(resolve_issue_store("p", &cfg).is_ok());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn resolve_jira_is_unimplemented_but_valid_config_is_typed() {
        use shelbi_core::{IssueTrackerConfig, JiraConnection};

        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::Jira,
            jira: Some(JiraConnection {
                project: "PROJ".into(),
            }),
            ..Default::default()
        };
        match resolve_issue_store("p", &cfg) {
            Err(Error::IssueTrackerUnimplemented(b)) => assert_eq!(b, "jira"),
            Err(other) => panic!("expected IssueTrackerUnimplemented, got {other:?}"),
            Ok(_) => panic!("expected an error, got a live store"),
        }
    }

    #[test]
    fn resolve_linear_returns_a_cached_live_store() {
        use shelbi_core::{IssueTrackerConfig, LinearConnection};

        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(LinearConnection::for_team("ENG")),
            ..Default::default()
        };
        // The cache layer touches per-project state paths: a throwaway home.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Building the store reads nothing remote: the key and filters
        // resolve per call.
        assert!(build_store("p", &cfg).is_ok());
        assert!(resolve_issue_store("p", &cfg).is_ok());
        // A config error (no team) is still a typed config error.
        let cfg = IssueTrackerConfig { backend: IssueTrackerBackend::Linear, ..Default::default() };
        assert!(matches!(resolve_issue_store("p", &cfg), Err(Error::InvalidIssueTracker(_))));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn resolve_github_missing_repo_is_a_config_error_not_unimplemented() {
        use shelbi_core::IssueTrackerConfig;

        // Validation runs before the unimplemented check, so a malformed
        // github backend surfaces the field-named config error.
        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            ..Default::default()
        };
        match resolve_issue_store("p", &cfg) {
            Err(Error::InvalidIssueTracker(msg)) => {
                assert!(msg.contains("issue_tracker.github.repo"), "msg: {msg}")
            }
            Err(other) => panic!("expected InvalidIssueTracker, got {other:?}"),
            Ok(_) => panic!("expected an error, got a live store"),
        }
    }

    #[test]
    fn set_fields_records_a_pr_in_the_frontmatter_and_it_round_trips() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");
        store.add(spec("a", Column::review())).unwrap();

        let record = IssuePr::new(2137, Some("https://github.com/o/r/pull/2137".into()));
        store
            .set_fields("a", IssueFields { pr: Some(Some(record.clone())), ..Default::default() })
            .unwrap();
        let tf = store.get("a").unwrap().unwrap();
        assert_eq!(tf.task.pr.as_ref(), Some(&record));

        let raw = std::fs::read_to_string(crate::task_path("p", "a").unwrap()).unwrap();
        assert!(raw.contains("pr:\n  number: 2137\n  url: https://github.com/o/r/pull/2137\n"), "{raw}");

        // The same record again writes nothing.
        let stamp = tf.task.updated_at;
        store
            .set_fields("a", IssueFields { pr: Some(Some(record)), ..Default::default() })
            .unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().task.updated_at, stamp);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_task_with_an_unreadable_pr_still_loads() {
        // A hand-edited `pr:` must never drop the card from the board.
        for (value, want) in [
            ("2137", Some(2137)),
            ("https://github.com/o/r/pull/9", Some(9)),
            ("[1, 2]", None),
            ("nope", None),
            ("0", None),
        ] {
            let text = format!(
                "---\nid: a\ntitle: A\ncolumn: review\npriority: 0\npr: {value}\n\
                 created_at: 2026-10-01T10:00:00Z\nupdated_at: 2026-10-01T10:00:00Z\n---\nbody\n"
            );
            let tf = crate::parse_task_file(&text).unwrap_or_else(|e| panic!("`{value}`: {e}"));
            assert_eq!(tf.task.pr.map(|p| p.number), want, "`{value}`");
        }
    }

    #[test]
    fn poll_changes_watermark_surfaces_later_edits_and_comments() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let store = FileSystemStore::new("p");

        store.add(spec("a", Column::todo())).unwrap();

        // First poll from `start` establishes the high-water mark and reports
        // nothing as changed.
        let (changes, cursor) = store.poll_changes(&Cursor::start()).unwrap();
        assert!(changes.is_empty());
        assert!(cursor.watermark().is_some());

        // A later field edit surfaces as an upsert.
        std::thread::sleep(std::time::Duration::from_millis(5));
        store
            .set_fields(
                "a",
                IssueFields {
                    branch: Some(Some("jlong/a".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        let (changes, cursor) = store.poll_changes(&cursor).unwrap();
        assert_eq!(changes.len(), 1);
        assert!(matches!(changes[0], IssueChange::Upserted(_)));

        // A later comment surfaces as CommentAdded.
        std::thread::sleep(std::time::Duration::from_millis(5));
        store.add_comment("a", "hello").unwrap();
        let (changes, _cursor) = store.poll_changes(&cursor).unwrap();
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            IssueChange::CommentAdded { issue_id, comment } => {
                assert_eq!(issue_id, "a");
                assert_eq!(comment.body, "hello");
            }
            other => panic!("expected CommentAdded, got {other:?}"),
        }

        std::env::remove_var("SHELBI_HOME");
    }
}
