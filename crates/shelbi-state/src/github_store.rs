//! The GitHub issues backend for the [`IssueStore`] seam.
//!
//! A project whose `issue_tracker.backend` is `github` keeps its board *as*
//! GitHub issues in a single repo (`owner/repo`). This module implements the
//! full contract — the read half (`list` / `list_in_status` / `get` /
//! `list_comments`, plus the `poll_changes` watermark) and the write half
//! (`add` / `move_status` / `set_priority` / `set_fields` / `cancel` /
//! `add_comment`) — by driving the GitHub REST API live through the `gh` CLI.
//!
//! ## Writing a shelbi mutation back onto a GitHub issue (plan §3/§5)
//!
//! The write path is the inverse of the read mapping:
//!
//! * **`add`** creates an issue carrying a `shelbi:id/<slug>` label, a
//!   `shelbi:status/<column>` label, and the fenced `<!-- shelbi:begin -->`
//!   metadata block (workflow / branch / depends_on / prefers_machine /
//!   priority / zen / launch / params). Creating into a terminal status closes
//!   the issue.
//! * **`move_status`** swaps the single `shelbi:status/*` label (keeping every
//!   other label) and opens / closes the issue when the target status is
//!   terminal — `done` closes as `completed`, `canceled` as `not_planned`, so
//!   the read path recovers which terminal even from GitHub state alone.
//! * **`set_fields` / `set_priority`** rewrite only the fenced metadata block in
//!   the issue body, never the human prose around it (the round-trip-safety
//!   contract). Priority is a plain integer in that block, renumbered
//!   client-side across a column exactly like the filesystem board.
//! * **`add_comment`** posts a native issue comment.
//!
//! Workspace assignment (`assigned_to`) is deliberately *not* written to GitHub
//! (plan §3): it is ephemeral local routing, not board state a github.com viewer
//! should see. Instead it is persisted to the **local assignment overlay**
//! (`crate::set_task_assignment` / `crate::get_task_assignment`, marker files
//! under `<project_dir>/assignments/`). [`GitHubStore::set_fields`] writes the
//! overlay for that one field; every read ([`GitHubStore::get`] /
//! [`GitHubStore::list`]) folds the overlay back onto the reconstructed issue,
//! so the active-workspace, conflict, and supervision scans still recover which
//! workspace owns a card even though the tracker stores no assignment. The
//! unassigning transitions ([`GitHubStore::move_status_and_unassign`] /
//! [`GitHubStore::cancel`] / [`GitHubStore::park_review`]) clear the overlay.
//!
//! ## Label hygiene — auto-create on first use (plan §6)
//!
//! Every write that applies a `shelbi:status/*` (or `shelbi:id/*`) label first
//! ensures the label exists in the repo, creating any that are missing. The
//! creation is idempotent: a label that already exists is left untouched
//! (GitHub's "already_exists" is swallowed), so first-use bootstrap and steady
//! state both work without a separate provisioning step.
//!
//! ## No content cache — live reads only (plan D3)
//!
//! Deliberately, nothing is mirrored to disk. Every read hits the API through
//! `gh`; when the tracker is unreachable the call surfaces a clear
//! [`Error::Command`] rather than rendering stale data. The only cross-call
//! state is the [`Cursor`] watermark threaded through [`poll_changes`] for
//! change detection — a last-seen `updated_at`, not a copy of any issue's
//! content. The caller (the orchestrator heartbeat) owns and persists that
//! cursor; the store holds no board state of its own.
//!
//! ## Mapping a GitHub issue onto an [`Issue`] (plan §3)
//!
//! One shelbi issue ⇔ one GitHub issue:
//!
//! * **id** — the `shelbi:id/<slug>` label (the round-trip anchor). GitHub
//!   caps a label at 50 chars, so an id whose label would overflow is anchored
//!   under a truncated `shelbi:id/<slug>-<hash8>` label and carries its full id
//!   in the metadata block. The label decides: the block's id counts only when
//!   it shortens to a label the issue has, and an issue without a matching label
//!   goes by its number, whatever its text says. Because the label stays a
//!   deterministic function of the id, `get(id)` still resolves with a single
//!   server-side `labels=` query. When two open issues have one id, neither is
//!   on the board: the index names both and every lookup of the id is refused.
//! * **status** — the `shelbi:status/<id>` label. GitHub's `state` and the
//!   label must agree on terminality, in both directions. A *closed* issue
//!   always maps to a terminal status (`done`, or `canceled` when GitHub's
//!   `state_reason` is `not_planned`), so closing an issue on github.com reads
//!   as a terminal card regardless of a stale non-terminal label. Symmetrically
//!   an *open* issue never maps to a terminal status: an open issue carrying a
//!   stale `shelbi:status/done`/`canceled` label (the shape a human makes by
//!   reopening a done issue on github.com to comment) reads as `backlog` for
//!   re-triage, not `done`. The stale label is repaired by the next
//!   Shelbi-initiated status move.
//! * **shelbi-only fields** (`workflow` / `branch` / `depends_on` /
//!   `prefers_machine` / `priority` / `zen` / `launch`) — parsed from the fenced
//!   `<!-- shelbi:begin -->` … `<!-- shelbi:end -->` YAML block in the issue
//!   body. The block is stripped from [`IssueFile::body`] so the human prose and
//!   the shelbi metadata never clobber each other. It counts only on an issue
//!   with an id label, so the first write of settings to an issue made on GitHub
//!   labels it `shelbi:id/<number>` in the same request.
//! * **assignment** (`assigned_to`) — never read from GitHub. The raw mapping
//!   ([`GhIssue::into_issue_file`]) always yields `None`; the [`IssueStore`]
//!   read methods then fold in the local assignment overlay (see above), so a
//!   consumer sees the owning workspace without the tracker storing it.
//!
//! ## Testability
//!
//! The `gh` invocation is a single injectable closure ([`GhRunner`]). The
//! production constructor ([`GitHubStore::new`]) builds a runner that resolves
//! auth via [`crate::resolve_github_token`] and shells out to `gh api`; unit
//! tests inject a closure that returns canned JSON, so every mapping rule is
//! exercised without a network or a real repo.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{
    Column, Error, IssueLaunchConfig, IssuePr, IssueZenConfig, Result, DEFAULT_WORKFLOW_NAME,
};

use crate::issue_store::{BoardRead, Cursor, IssueChange, IssueComment, IssueFields, IssueStore, NewIssue, PrioMove, StatusMove};
use shelbi_core::matching::Field;
use crate::{resolve_github_token_by_name, IssueFile, SecretToken};
use shelbi_core::Issue;

/// Label prefix carrying an issue's stable shelbi id (`shelbi:id/<slug>`).
const ID_LABEL_PREFIX: &str = "shelbi:id/";
/// Label prefix carrying an issue's shelbi status (`shelbi:status/<id>`).
const STATUS_LABEL_PREFIX: &str = "shelbi:status/";
/// GitHub's hard cap on a label name (`name is too long (maximum is 50
/// characters)`, HTTP 422). The id anchor label must fit inside this.
const GITHUB_LABEL_MAX: usize = 50;

/// How many pages of 100 labels Settings' rule builder reads at most (a
/// repository with Shelbi's per-issue `shelbi:id/*` labels has thousands).
pub const CHOICE_LABEL_PAGES: usize = 25;
/// Byte budget for the truncated slug in a long id's anchor label:
/// `50 - 10 (prefix) - 1 (separator) - 8 (hash) = 31`.
const ID_SLUG_BUDGET: usize = GITHUB_LABEL_MAX - ID_LABEL_PREFIX.len() - 1 - 8;
/// The GitHub REST API version shelbi pins on every REST `gh api` call via
/// `-H X-GitHub-Api-Version: …`, so a server-side default bump is never bundled
/// into shelbi's behavior silently — evaluating a newer version is a separate,
/// deliberate change. GitHub's GraphQL endpoint is unversioned, so the four
/// `gh api graphql` sites deliberately omit this.
const GH_REST_API_VERSION_HEADER: &str = "X-GitHub-Api-Version: 2022-11-28";

/// Opening marker of the fenced shelbi-metadata block in an issue body.
const META_BEGIN: &str = "<!-- shelbi:begin -->";
/// Closing marker of the fenced shelbi-metadata block in an issue body.
const META_END: &str = "<!-- shelbi:end -->";
/// What the opening marker becomes when a block that was not in use is kept as
/// text ([`retire_meta_blocks`]).
const META_RETIRED: &str = "<!-- shelbi:unused -->";
/// Prefix of the hidden per-comment marker shelbi appends to a comment it posts
/// (`<!-- shelbi:comment/<16 hex> -->`), following the same `<!-- shelbi:... -->`
/// convention as [`META_BEGIN`] / [`META_END`]. It lets a lost-response create
/// retry recognize its own already-posted comment on reconcile so it never
/// duplicates it, and is stripped on every read-back ([`GhComment::into_comment`])
/// so it never reaches the UI or a `CommentAdded` event.
const COMMENT_MARKER_PREFIX: &str = "<!-- shelbi:comment/";

/// A `gh` invocation: given the args that follow `gh`, yield stdout on success
/// or a typed [`Error`] on failure. Boxed so the production runner (real `gh`
/// with resolved auth) and a test runner (canned JSON) are interchangeable.
type GhRunner = Arc<dyn Fn(&[&str]) -> Result<String> + Send + Sync>;

// --- test-support: injectable `gh` runner ------------------------------------
//
// A consumer crate (the CLI) needs to exercise its command paths — which resolve
// a store from project config via `resolve_issue_store` and can't be handed a
// store directly — against a GitHub backend without a network. An override lets
// a test install a canned `gh` runner that every `GitHubStore::new` picks up,
// returning canned JSON instead of shelling out.
//
// It is **process-global** (not thread-local): a cached remote board refreshes
// on a background thread that builds its *own* store via
// [`crate::issue_store::build_store`] (see [`crate::issue_cache`]), so a
// thread-local override the refresh thread can't see would let that thread make
// a real `gh` call — the live-call-under-test bug this guards against. Every
// test that installs a runner already serializes on the shared test lock, so a
// process-global cell doesn't let parallel tests clobber each other. Gated to
// test builds so it never ships.

#[cfg(any(test, feature = "test-support"))]
static GH_RUNNER_OVERRIDE: std::sync::RwLock<Option<GhRunner>> =
    std::sync::RwLock::new(None);

#[cfg(any(test, feature = "test-support"))]
fn test_gh_runner_override() -> Option<GhRunner> {
    GH_RUNNER_OVERRIDE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Install a fake `gh` runner process-wide: every [`GitHubStore`] built after
/// this — including those resolved from project config through
/// [`crate::resolve_issue_store`] and the ones the cache's background refresh
/// thread builds — routes its `gh api` calls to `runner`, which returns canned
/// JSON. Test-only. Pair with [`clear_test_gh_runner`] so the override doesn't
/// leak into a later test.
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_gh_runner<F>(runner: F)
where
    F: Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
{
    *GH_RUNNER_OVERRIDE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(runner));
}

/// Remove any `gh` runner installed by [`set_test_gh_runner`].
#[cfg(any(test, feature = "test-support"))]
pub fn clear_test_gh_runner() {
    *GH_RUNNER_OVERRIDE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

// --- test-support: the read-path rate-limit park is inert under test ----------
//
// [`park_aware_read`] reacts to a live `gh` 403 by (a) probing `/rate_limit`
// (another live call), (b) parking the token in `gh-budget/`, and (c) appending
// a `board rate-limited` line to `events.log`. Those writes are keyed off the
// *current* process-wide `SHELBI_HOME`, so a background board-refresh thread
// that raced a real 403 from a rate-limited developer token would scribble into
// whichever test's home was mounted at that instant, poisoning an unrelated
// test's `events.log` assertions (the 44-failure cascade this fixes). In a test
// build those side effects are therefore suppressed by default; a test that
// deliberately exercises the park opts in with `set_test_park_side_effects`.

#[cfg(any(test, feature = "test-support"))]
static TEST_PARK_SIDE_EFFECTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether the read-path park may run its `/rate_limit` probe and write its
/// shared state (`gh-budget/` + the `board rate-limited` events.log line).
/// Always true in a shipped build; in a test build it is gated on the
/// [`set_test_park_side_effects`] opt-in so a raced background refresh can't
/// poison a sibling test's home.
fn read_park_side_effects_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_PARK_SIDE_EFFECTS.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        true
    }
}

/// Opt a test into the read-path park's shared-state writes, which are
/// otherwise inert under test (see [`read_park_side_effects_enabled`]). Pair the
/// `true` call with a `false` reset so the opt-in doesn't leak into a later test.
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_park_side_effects(on: bool) {
    TEST_PARK_SIDE_EFFECTS.store(on, std::sync::atomic::Ordering::Relaxed);
}

// --- test-support: an injectable clock for the read-path park -----------------
//
// The circuit breaker's escalating window is a function of "now", so a
// deterministic test of the escalation (and of the "< 10 requests in 60s"
// reproduction) needs to advance time without waiting. Production always reads
// the real clock; a test sets an absolute epoch here and steps it forward.

#[cfg(any(test, feature = "test-support"))]
static TEST_NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// The epoch the read-path park treats as "now" — the real clock in a shipped
/// build, or the value pinned by [`set_test_now`] under test (0 = use the real
/// clock, so an un-pinned test still behaves normally).
fn read_now() -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    {
        let t = TEST_NOW.load(std::sync::atomic::Ordering::Relaxed);
        if t != 0 {
            return t;
        }
    }
    Utc::now().timestamp()
}

/// Pin the read-path park's clock to `epoch` (0 restores the real clock). Test
/// seam for the circuit-breaker escalation; pair with a `0` reset so it doesn't
/// leak into a later test.
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_now(epoch: i64) {
    TEST_NOW.store(epoch, std::sync::atomic::Ordering::Relaxed);
}

/// The GitHub issues backend. A cheap handle: it holds the `owner/repo`
/// selector and the `gh` runner closure, and resolves everything else per call.
#[derive(Clone)]
pub struct GitHubStore {
    /// The project *name* (registry alias / on-disk dir). GitHub is the source
    /// of truth for board state, but the review-slot parked markers are local
    /// daemon state under `<project_dir>/parked-review/`, so park/clear still
    /// need the project name to reach them.
    project: String,
    repo: String,
    gh: GhRunner,
    /// The runner for GraphQL reads (the board index). It shares `gh`'s token
    /// resolution but deliberately **not** its read-park governor: GraphQL is a
    /// separate points budget from the REST hourly limit, so a board read must
    /// survive REST exhaustion — the whole reason the board index moved to
    /// GraphQL. See [`GitHubStore::new`].
    graphql: GhRunner,
    /// The board rules (`issue_tracker.github.rules`): which open issues the
    /// board read publishes. Empty means every open issue, as before rules.
    rules: Vec<shelbi_core::matching::BoardRule>,
}

impl std::fmt::Debug for GitHubStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubStore")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl GitHubStore {
    /// A store bound to `repo` (`owner/repo`) for the project named `project`,
    /// using the real `gh` CLI. Auth is resolved lazily per call via
    /// [`crate::resolve_github_token_by_name`] and handed to the `gh` subprocess
    /// as `GH_TOKEN`, so all three token sources (env / keychain / out-of-repo
    /// `tokens.yml`) funnel through one place. The project *name* is enough to
    /// locate the out-of-repo `tokens.yml`, so the store never has to hold (or
    /// re-load) a full `Project`. Nothing secret is written down.
    pub fn new(project: impl Into<String>, repo: impl Into<String>) -> Self {
        let project = project.into();
        let repo = repo.into();
        // Test builds may install a thread-local `gh` runner override so a
        // consumer crate can drive its command paths through a GitHub-configured
        // store (resolved via `resolve_issue_store`) against canned JSON instead
        // of a real repo. Absent an override — always, in a normal build — this
        // is the real `gh` CLI with resolved auth.
        #[cfg(any(test, feature = "test-support"))]
        if let Some(runner) = test_gh_runner_override() {
            // A test builds a fresh store per command; start it with clean
            // process-global caches so a number/issue one test cached can't be
            // served to another (both statics outlive a single test).
            clear_issue_caches_for_test();
            return Self {
                project,
                repo,
                gh: runner.clone(),
                graphql: runner,
                rules: Vec::new(),
            };
        }
        let project_for_write = project.clone();
        let base: GhRunner = Arc::new(move |args: &[&str]| run_gh(&project_for_write, args));
        // Three retry policies, chosen per call by HTTP method *and* replay
        // safety:
        //
        // * A replay-unsafe create (`POST .../issues` or `POST .../comments`) gets
        //   the create policy: a rate limit still waits out the generous ceiling
        //   (it is returned before the write is applied), but a connection drop or
        //   a post-send 5xx is NOT replayed — GitHub may already have committed
        //   it, and a blind retry would duplicate the issue or comment — so the
        //   policy surfaces a typed unknown-outcome error the caller reconciles.
        // * Every other mutating call (the desired-state `PATCH`/`PUT`, and the
        //   idempotent `POST .../labels` that treats `422 already_exists` as
        //   success) gets the long production policy: a rate limit (esp. the
        //   secondary content-creation limit a bulk migration trips) or a
        //   transient blip is waited out with backoff, honoring any `Retry-After`.
        // * Read calls (`GET`) get the fail-fast read policy: when the *primary*
        //   hourly limit is exhausted `gh` reports `API rate limit exceeded` with
        //   no `Retry-After`, and blocking every board read for minutes behind
        //   backoff would stall dialog detection, marker handling and dispatch —
        //   so a hintless rate limit fails immediately there.
        //
        // See [`crate::gh_retry`].
        let read_policy = crate::gh_retry::RetryPolicy::reads();
        let write_policy = crate::gh_retry::RetryPolicy::production();
        let create_policy = crate::gh_retry::RetryPolicy::creates();
        let project_for_read = project.clone();
        // Own clone for the mutating branch's once-per-operation token resolve:
        // `base` (used by the replay-unsafe create path) already moved
        // `project_for_write` into its own closure.
        let project_for_write_token = project.clone();
        let gh: GhRunner = Arc::new(move |args: &[&str]| {
            if is_replay_unsafe_create(args) {
                return create_policy.run(|| base(args));
            }
            if is_mutating_gh(args) {
                // Resolve the credential once per write operation and reuse it
                // across every retry attempt, instead of re-resolving (and
                // re-probing the keychain) on each attempt as a per-attempt
                // `run_gh` would. `GH_TOKEN` still reaches every child through
                // `run_gh_with_token`, and a 401 anywhere in the retry sequence
                // still drops the cached token via `invalidate_token_on_401`.
                let token = resolve_github_token_by_name(&project_for_write_token)?;
                return invalidate_token_on_401(
                    &project_for_write_token,
                    write_policy.run(|| run_gh_with_token(&token, args)),
                );
            }
            // Read path. The primary REST budget is per token and shared across
            // every shelbi process on the hub; when it is exhausted, retrying
            // per-caller-per-tick (six pollers, the sidebar, the daemon drain)
            // just re-issues thousands of 403s an hour and drives destructive
            // decisions off failed reads. So the first read-path 403/429 *parks*
            // this token until its reset (plan Phase 0, item 3): after that a
            // read short-circuits before spawning `gh`, returning the same typed
            // rate-limit error the live call would — the cache keeps serving its
            // last snapshot, marked stale, and no further request is made.
            park_aware_read(&project_for_read, &read_policy, args)
        });
        // GraphQL board reads share the REST token resolution
        // (`resolve_github_token_by_name`: env → keychain → out-of-repo
        // `tokens.yml`) and the fail-fast read retry
        // policy, but skip the REST read-park: GitHub prices GraphQL points on a
        // separate 5,000/hour budget, so a board read stays available even when
        // the REST hourly limit is exhausted. The Phase 3 governor adds a
        // GraphQL-budget reserve of its own.
        let graphql_project = project.clone();
        let graphql_read_policy = crate::gh_retry::RetryPolicy::reads();
        let graphql: GhRunner = Arc::new(move |args: &[&str]| {
            graphql_governed_read(&graphql_project, &graphql_read_policy, args)
        });
        Self {
            project,
            repo,
            gh,
            graphql,
            rules: Vec::new(),
        }
    }

    /// This store with the project's board rules applied to its board reads.
    pub fn with_rules(mut self, rules: Vec<shelbi_core::matching::BoardRule>) -> Self {
        self.rules = rules;
        self
    }

    /// Construct a store over an arbitrary `gh` runner. The production seam for
    /// tests: inject a closure returning canned JSON instead of shelling out.
    /// `pub(crate)` under `cfg(test)` so the `issue_cache` tests can wrap a
    /// recording store in a [`crate::issue_cache::CachedIssueStore`] and assert
    /// the exact `-f state=…` each cached read path sends through to `gh`.
    #[cfg(test)]
    pub(crate) fn with_runner(
        repo: impl Into<String>,
        runner: impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
    ) -> Self {
        // Clean process-global caches so one test's cached number/issue can't
        // be served to the next (see [`clear_issue_caches_for_test`]).
        clear_issue_caches_for_test();
        let gh: GhRunner = Arc::new(runner);
        Self {
            project: "test-project".to_string(),
            repo: repo.into(),
            graphql: Arc::clone(&gh),
            gh,
            rules: Vec::new(),
        }
    }

    /// Like [`GitHubStore::with_runner`] but routes the injected runner through
    /// `policy`, so a test can drive the retry/backoff seam (e.g. a simulated
    /// 429) against canned responses without a network or a real wait.
    #[cfg(test)]
    fn with_runner_and_policy(
        repo: impl Into<String>,
        policy: crate::gh_retry::RetryPolicy,
        runner: impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
    ) -> Self {
        // Clean process-global caches so a prior test's cached number/issue can't
        // be served here (matches [`with_runner`]; `get_raw` now reads the cache).
        clear_issue_caches_for_test();
        let base: GhRunner = Arc::new(runner);
        let gh: GhRunner = Arc::new(move |args: &[&str]| policy.run(|| base(args)));
        Self {
            project: "test-project".to_string(),
            repo: repo.into(),
            graphql: Arc::clone(&gh),
            gh,
            rules: Vec::new(),
        }
    }

    /// Like [`GitHubStore::with_runner_and_policy`] but selects between a read, a
    /// write, and a create policy per call by HTTP method and replay safety,
    /// exactly as [`GitHubStore::new`] does — so a test can assert that the `GET`
    /// path fails fast, a desired-state write still retries, and a replay-unsafe
    /// create is handled by the create policy. The routing predicate is shared
    /// with `new()` ([`is_replay_unsafe_create`] / [`is_mutating_gh`]) so these
    /// tests exercise the same disposition production does.
    #[cfg(test)]
    fn with_runner_and_policies(
        repo: impl Into<String>,
        read_policy: crate::gh_retry::RetryPolicy,
        write_policy: crate::gh_retry::RetryPolicy,
        create_policy: crate::gh_retry::RetryPolicy,
        runner: impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
    ) -> Self {
        // Clean process-global caches so a prior test's cached number/issue can't
        // be served here (matches [`with_runner`]; `get_raw` now reads the cache).
        clear_issue_caches_for_test();
        let base: GhRunner = Arc::new(runner);
        let gh: GhRunner = Arc::new(move |args: &[&str]| {
            let policy = if is_replay_unsafe_create(args) {
                &create_policy
            } else if is_mutating_gh(args) {
                &write_policy
            } else {
                &read_policy
            };
            policy.run(|| base(args))
        });
        Self {
            project: "test-project".to_string(),
            repo: repo.into(),
            graphql: Arc::clone(&gh),
            gh,
            rules: Vec::new(),
        }
    }

    /// Like [`GitHubStore::with_runner`] but routes the injected runner through
    /// the production [`governed_read`] core (both the REST and GraphQL wrappers),
    /// keyed off `token_secret` — so a test can drive the whole park lifecycle
    /// (the rate-limit park, the connection circuit breaker, the request-log
    /// outcome recording) through the public store API (`get` / `fetch_many`)
    /// without a real token or `gh`. The caller must set `SHELBI_HOME`, hold the
    /// test lock, and opt into park side effects, exactly as the wrapper-level
    /// park tests do.
    #[cfg(test)]
    fn with_governed_runner(
        repo: impl Into<String>,
        token_secret: &str,
        runner: impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
    ) -> Self {
        clear_issue_caches_for_test();
        let project = "test-project".to_string();
        let key = crate::gh_budget::token_key(token_secret);
        let base: GhRunner = Arc::new(runner);
        // A single-attempt, no-sleep read policy: the park behavior is what's
        // under test, not the retry backoff, so a live failure parks after one
        // attempt without the ~1s real-time wait the production policy would take.
        let policy = crate::gh_retry::RetryPolicy::for_test_reads(
            1,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );

        let rest_project = project.clone();
        let rest_key = key.clone();
        let rest_base = Arc::clone(&base);
        let rest_policy = policy.clone();
        let gh: GhRunner = Arc::new(move |args: &[&str]| {
            // The issue search reads its own tier, as in `park_aware_read`.
            let budget = if is_issue_search(args) {
                crate::gh_budget::Budget::Search
            } else {
                crate::gh_budget::Budget::Rest
            };
            governed_read(
                &rest_project,
                &rest_key,
                &rest_policy,
                budget,
                args,
                &|a| rest_base(a),
                None,
                rest_read_caller(args),
            )
        });

        let gql_project = project.clone();
        let gql_key = key.clone();
        let gql_base = Arc::clone(&base);
        let gql_policy = policy;
        let graphql: GhRunner = Arc::new(move |args: &[&str]| {
            governed_read(
                &gql_project,
                &gql_key,
                &gql_policy,
                crate::gh_budget::Budget::Graphql,
                args,
                &|a| gql_base(a),
                None,
                Some(graphql_caller(args)),
            )
        });

        Self {
            project,
            repo: repo.into(),
            gh,
            graphql,
            rules: Vec::new(),
        }
    }

    /// The `owner/repo` this store reads.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// Run `gh api` for a REST endpoint under this repo, streaming each element
    /// of the returned JSON array as one object per line (`--jq '.[]'`, with
    /// `--paginate` following `Link` headers). Returns the parsed issue objects.
    /// `extra` carries additional `-f key=value` query params (e.g. a label
    /// filter or a `since=` watermark).
    fn api_issues(&self, path: &str, extra: &[&str]) -> Result<Vec<GhIssue>> {
        // `--include` prepends each page's HTTP status line + headers so the REST
        // rate-limit budget can be recorded and the outcome classified from the
        // status; the header blocks are split back off before parsing (see
        // [`split_include_pages`]). The API version is pinned so a server default
        // bump never rides along silently.
        let mut args: Vec<&str> = vec![
            "api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET", path, "--paginate",
        ];
        args.extend_from_slice(extra);
        // One JSON object per line, so paginated arrays never concatenate into
        // invalid JSON — parse line by line.
        args.extend_from_slice(&["--jq", ".[]"]);
        let out = (self.gh)(&args)?;
        parse_jsonl(&out)
    }

    /// List the repo's issues at a single GitHub `state` (`open` / `closed` /
    /// `all`), mapped onto `IssueFile`s with the local assignment overlay folded
    /// in and the board sorted into canonical order. The shared core of
    /// [`GitHubStore::list`], [`GitHubStore::list_open`] and
    /// [`GitHubStore::list_in_status`], which differ only in the `-f state=` they
    /// send — the whole point of the split is that a render/poll read pulls one
    /// page of open issues, not the six-page `state=all` history.
    fn list_with_state(&self, state: &str) -> Result<Vec<IssueFile>> {
        let path = format!("repos/{}/issues", self.repo);
        let state_arg = format!("state={state}");
        let issues = self.api_issues(&path, &["-f", &state_arg, "-f", "per_page=100"])?;
        // Fold the local assignment overlay onto every issue in one read, rather
        // than statting a marker file per card.
        let assignments = crate::task_assignments(&self.project)?;
        let mut rows: Vec<(i64, IssueFile)> = issues
            .into_iter()
            .filter(|gh| !gh.is_pull_request())
            .map(|gh| {
                let number = gh.number;
                let mut tf = self.to_issue_file(gh);
                tf.task.assigned_to = assignments.get(&tf.task.id).cloned();
                (number, tf)
            })
            .collect();
        if state == "open" {
            // As on the published board: an id two open issues have names
            // neither, so neither is a card to reorder or start.
            let shared = crate::board_rules::shared_ids(rows.iter().map(|(n, tf)| (tf.task.id.as_str(), *n)));
            rows.retain(|(_, tf)| !shared.contains_key(&tf.task.id));
        }
        let mut out: Vec<IssueFile> = rows.into_iter().map(|(_, tf)| tf).collect();
        sort_board(&mut out);
        Ok(out)
    }

    /// One page (1-based) of the board's issue search: GitHub's REST issue
    /// search (`GET search/issues`, `q=repo:<repo> is:issue <query>`, open and
    /// closed), mapped onto `IssueFile`s exactly as a list read maps them (the
    /// `shelbi:status/*` label and open/closed state pick the column) with the
    /// local assignment overlay folded in, in GitHub's best-match order.
    ///
    /// Read on the separate **search** budget ([`is_issue_search`]), so it never
    /// spends or parks the core REST hour or the GraphQL points; a parked search
    /// tier (or the shared unreachable breaker) fails fast without spawning `gh`.
    pub fn search_issues(&self, query: &str, page: u32) -> Result<IssueSearchPage> {
        let q = format!("q={}", issue_search_query(&self.repo, query));
        let per_page = format!("per_page={ISSUE_SEARCH_PAGE_SIZE}");
        let page = format!("page={}", page.max(1));
        let args = [
            "api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET",
            SEARCH_ISSUES_PATH, "-f", &q, "-f", &per_page, "-f", &page,
        ];
        let out = (self.gh)(&args)?;
        let resp: GhSearchResponse = parse_json_object(http_response_body(&out))?;
        let assignments = crate::task_assignments(&self.project)?;
        let issues = resp
            .items
            .into_iter()
            .filter(|gh| !gh.is_pull_request())
            .map(|gh| {
                let mut tf = self.to_issue_file(gh);
                tf.task.assigned_to = assignments.get(&tf.task.id).cloned();
                tf
            })
            .collect();
        Ok(IssueSearchPage {
            issues,
            total_count: resp.total_count,
            incomplete: resp.incomplete_results,
        })
    }
}

/// The REST issue-search endpoint the board's search reads.
const SEARCH_ISSUES_PATH: &str = "search/issues";

/// The page size the board's issue search asks for: GitHub's own default
/// `per_page` for search.
pub const ISSUE_SEARCH_PAGE_SIZE: u32 = 30;

/// GitHub's ceiling on how many results one search can page through.
pub const ISSUE_SEARCH_MAX_RESULTS: u64 = 1_000;

/// One page of the board's issue search.
#[derive(Debug, Clone)]
pub struct IssueSearchPage {
    /// This page's matching issues, in GitHub's best-match order.
    pub issues: Vec<IssueFile>,
    /// How many issues match in all, as GitHub reports it.
    pub total_count: u64,
    /// GitHub's `incomplete_results`: the search timed out and the matches may
    /// be partial.
    pub incomplete: bool,
}

/// Why the board's issue search couldn't run, so the caller can fall back to
/// filtering the board it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueSearchError {
    /// The project's tracker has no remote search (the local board): filter
    /// the board it has.
    Unsupported,
    /// The search quota (or a secondary limit) is spent, or parked until reset.
    RateLimited,
    /// The tracker's API can't be reached (or the unreachable breaker is parked).
    Unreachable,
    /// Anything else (auth, a malformed query, an unparseable response).
    Failed(String),
}

impl std::fmt::Display for IssueSearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IssueSearchError::Unsupported => {
                f.write_str("the issue tracker has no remote search")
            }
            IssueSearchError::RateLimited => f.write_str("issue search is rate-limited"),
            IssueSearchError::Unreachable => f.write_str("the issue tracker is unreachable"),
            IssueSearchError::Failed(e) => f.write_str(e),
        }
    }
}

/// Search `project`'s issues for `query`, page `page` (1-based): the board
/// search's live read. GitHub runs its REST issue search
/// ([`GitHubStore::search_issues`]) on the search budget; Linear runs
/// `searchIssues` scoped by the project's filters
/// ([`crate::LinearStore::search_issues`]). Never touches the process board
/// cache; [`IssueSearchError::Unsupported`] for a tracker with no remote search.
///
/// The issues a tracker project keeps on Shelbi's own board are matched in
/// process ([`crate::issue_matches_search`]) and lead the first page, counted
/// in its total; a tracker copy of a local id is dropped (plan D8).
pub fn search_issues(
    project: &str,
    query: &str,
    page: u32,
) -> std::result::Result<IssueSearchPage, IssueSearchError> {
    let mut found = search_tracker(project, query, page)?;
    if page <= 1 {
        let local = crate::split_store::search_local_issues(project, query)
            .map_err(|e| IssueSearchError::Failed(e.to_string()))?;
        if !local.is_empty() {
            let ids: std::collections::HashSet<&str> =
                local.iter().map(|tf| tf.task.id.as_str()).collect();
            let before = found.issues.len();
            found.issues.retain(|tf| !ids.contains(tf.task.id.as_str()));
            let dropped = (before - found.issues.len()) as u64;
            found.total_count = found.total_count.saturating_sub(dropped) + local.len() as u64;
            found.issues.splice(0..0, local);
        }
    }
    Ok(found)
}

/// The tracker half of [`search_issues`].
fn search_tracker(
    project: &str,
    query: &str,
    page: u32,
) -> std::result::Result<IssueSearchPage, IssueSearchError> {
    let cfg = crate::load_project(project)
        .map_err(|e| IssueSearchError::Failed(e.to_string()))?
        .issue_tracker;
    match cfg.backend {
        shelbi_core::IssueTrackerBackend::Github => {
            let repo = cfg
                .github
                .map(|g| g.repo)
                .ok_or(IssueSearchError::Unsupported)?;
            GitHubStore::new(project, repo)
                .search_issues(query, page)
                .map_err(|e| classify_search_error(&e))
        }
        shelbi_core::IssueTrackerBackend::Linear => {
            let conn = cfg.linear.ok_or(IssueSearchError::Unsupported)?;
            crate::LinearStore::new(project, conn).search_issues(query, page)
        }
        _ => Err(IssueSearchError::Unsupported),
    }
}

/// Sort a search failure into what the board does about it.
fn classify_search_error(e: &Error) -> IssueSearchError {
    if crate::gh_retry::is_rate_limit_error(e) {
        IssueSearchError::RateLimited
    } else if crate::gh_retry::is_connection_error(e) {
        IssueSearchError::Unreachable
    } else {
        IssueSearchError::Failed(e.to_string())
    }
}

/// The search `q` for `query` scoped to `repo`'s issues: `repo:<repo> is:issue`
/// then the user's words, minus any qualifier that would widen the scope past
/// this repo's issues (`repo:`, `org:`, `user:`, `is:pr`, `type:pr`).
fn issue_search_query(repo: &str, query: &str) -> String {
    let words: Vec<&str> = query
        .split_whitespace()
        .filter(|w| {
            let w = w.to_ascii_lowercase();
            !["repo:", "org:", "user:"].iter().any(|q| w.starts_with(q))
                && w != "is:pr"
                && w != "type:pr"
        })
        .collect();
    let mut q = format!("repo:{repo} is:issue");
    for w in words {
        q.push(' ');
        q.push_str(w);
    }
    q
}

/// The `GET search/issues` envelope: the total, whether GitHub cut the search
/// short, and the page's items (each the REST issue shape).
#[derive(Debug, Deserialize)]
struct GhSearchResponse {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    incomplete_results: bool,
    #[serde(default)]
    items: Vec<GhIssue>,
}

impl IssueStore for GitHubStore {
    fn list(&self) -> Result<Vec<IssueFile>> {
        // Full history — `state=all`, a ~six-page sweep on a large board. Kept
        // for the migrate / reconcile / dependency-resolution paths that
        // genuinely need every issue, closed ones included; no render or poll
        // path calls this. Those read [`GitHubStore::list_open`] (or a
        // [`GitHubStore::list_in_status`] scoped by state), which request only
        // the open (or only the closed) issues they need.
        self.list_with_state("all")
    }

    fn list_open(&self) -> Result<Vec<IssueFile>> {
        // Everything on the board except history. A closed GitHub issue always
        // maps to a terminal `done`/`canceled` status (see the module doc), so
        // `state=open` is exactly the non-terminal board the pollers, sidebar,
        // `zen scan`, orchestrator drain and unfiltered `issue list` render and
        // route from — one page for a board under 100 open issues, versus the
        // six-page `state=all` sweep every one of them used to pay.
        self.list_with_state("open")
    }

    fn list_closed(&self) -> Result<Vec<IssueFile>> {
        // The terminal history in a single `state=closed` sweep — a closed
        // GitHub issue always maps to `done`/`canceled` (see the module doc),
        // so this is exactly the two terminal lanes. The process cache serves
        // both of them by filtering this one read, instead of paying a
        // per-column closed sweep for each.
        self.list_with_state("closed")
    }

    fn refresh_board(
        &self,
        since: Option<DateTime<Utc>>,
        previous: &[IssueFile],
    ) -> Result<BoardRead> {
        // The daemon's board-index read, on the separate GraphQL points budget.
        // A cold read fetches every open issue; an incremental tick fetches only
        // issues touched since `since` (including just-closed ones, so terminal
        // transitions leave the open board) and folds them onto the scan cache
        // (`tracker-scan.json`), the open set as the last read saw it. The board
        // rules then decide which scanned issues are published
        // (`Plans/tracker-matching-rules.md` §2.2); with no rules, every open
        // issue is, exactly as before rules. The local assignment overlay is
        // folded onto the whole board every tick: `assigned_to` is local routing
        // that never bumps a GitHub issue's `updatedAt`, so it can't ride in a
        // delta. A non-rate-limit GraphQL failure (a GHES host without
        // `filterBy.since`, a token missing GraphQL scope, a transport blip)
        // falls back to the REST open list as a full board; a rate limit
        // propagates so the daemon leaves the index untouched and the governor
        // sees it. Which path is active is logged once per repo, not per tick.
        self.rules_board_read(since, previous)
    }

    fn rules_fingerprint(&self) -> Option<String> {
        Some(crate::board_rules::rules_fingerprint(&self.rules))
    }

    fn why_subject(&self, target: crate::issue_store::WhyTarget<'_>) -> Result<Option<crate::issue_store::WhySubject>> {
        use crate::issue_store::{WhySubject, WhyTarget};
        // One GraphQL point: `issueOrPullRequest` tells a pull request apart
        // (the issue reads answer null for one), with the same node fields a
        // board read selects, so the facts are the ones the board evaluates.
        let number = match target {
            WhyTarget::Number(n) => n,
            WhyTarget::Id(id) => match self.resolve_number(id)? {
                Some(n) => n,
                None => return Ok(Some(WhySubject::Missing)),
            },
        };
        let with_projects = self.select_projects(self.rules_check().as_ref());
        let (owner, name) = self.owner_and_name()?;
        let query_arg = format!("query={}", issue_why_query(with_projects));
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        let number_arg = format!("number={number}");
        let args: Vec<&str> =
            vec!["api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg, "-F", &number_arg];
        let out = (self.graphql)(&args)?;
        Ok(Some(match parse_issue_why_response(&out)? {
            IssueOrPr::Missing => WhySubject::Missing,
            IssueOrPr::PullRequest => WhySubject::PullRequest,
            IssueOrPr::Issue(node) => {
                let gh = self.gh_issue_hydrating_labels(*node)?;
                let closed = gh.is_closed();
                let mut row = self.scan_row(gh);
                row.issue.task.assigned_to = crate::get_task_assignment(&self.project, &row.issue.task.id)?;
                WhySubject::Issue { row: Box::new(row), closed }
            }
        }))
    }

    fn republish(&self, previous: &[IssueFile]) -> Result<Option<BoardRead>> {
        // A rules edit: re-evaluate the scan cache, no request. A scan that
        // can't serve the new rules (none yet, another repo, or project
        // conditions it didn't read) leaves the answer to the next read.
        // Under search the scan holds only what the last search returned, so
        // it serves only rules that compile to the same searches (a rename, a
        // workflow or agent-rule change); any other edit reads cold.
        let check = self.rules_check();
        let prior = crate::board_rules::read_tracker_scan(&self.project);
        let queries = self.search_plan(check.as_ref(), prior.as_ref()).ok().map(|p| p.queries());
        let Some(scan) = prior.filter(|s| {
            s.serves(&self.scan_identity(), self.select_projects(check.as_ref()))
                && s.holds_results_of(queries.as_deref())
        }) else {
            return Ok(None);
        };
        let viewer = self.index_viewer_login();
        let strategy = scan.strategy.clone();
        let mut read = self.evaluate_scan(scan.issues, viewer.as_deref(), check.as_ref(), previous)?;
        if let Some(rules) = read.rules.as_mut() {
            rules.strategy = Some(strategy);
        }
        Ok(Some(read))
    }

    fn list_in_status(&self, status: &Column) -> Result<Vec<IssueFile>> {
        // A closed issue is always terminal (`done`/`canceled`); an open issue
        // never is. So a terminal-status query needs only the closed issues and
        // any other status needs only the open ones — never the whole
        // `state=all` history. Request exactly that state, then filter in
        // memory: the status lives in a label we already parse, so this keeps a
        // single mapping path (no second query shape to keep in sync), and the
        // read has already applied the assignment overlay so the
        // conflict/active-workspace scans see the owner.
        let state = if is_terminal(status) { "closed" } else { "open" };
        Ok(self
            .list_with_state(state)?
            .into_iter()
            .filter(|tf| tf.task.column == *status)
            .collect())
    }

    fn closed_page(&self, after: Option<&str>) -> Result<crate::issue_store::ClosedPage> {
        // The done/canceled history on demand (plan §4): one GraphQL page of 50
        // closed issues, newest-updated first, never the six-page `state=closed`
        // REST sweep. Falls back to the REST closed list on any non-rate-limit
        // failure (a GHES gap, a token scope, a transport blip), matching
        // `refresh_board`; a rate limit propagates so the caller leaves the
        // cached page untouched. Which path is active is logged once per repo.
        //
        // With board rules, history is the matched set's history: each page is
        // filtered by the rules, and a narrow rule keeps paging until it has a
        // full page of matches or has read [`RULED_CLOSED_PAGES`] pages
        // (`Plans/tracker-matching-rules.md` §2.2), then offers the cursor as
        // "load more".
        let ruled = !self.rules.is_empty();
        let check = if ruled { self.rules_check() } else { None };
        let with_projects = ruled && self.select_projects(check.as_ref());
        let viewer = if ruled { self.index_viewer_login() } else { None };
        let mut cursor: Option<String> = after.map(str::to_string);
        let mut kept: Vec<IssueFile> = Vec::new();
        let mut pages = 0;
        let assignments = crate::task_assignments(&self.project)?;
        loop {
            let page = match self.graphql_closed_page(cursor.as_deref(), with_projects) {
                Ok(page) => {
                    self.note_graphql_recovered();
                    page
                }
                Err(e) if crate::gh_retry::is_rate_limit_error(&e) => return Err(e),
                Err(e) => {
                    self.note_graphql_fallback(&e);
                    // REST fallback: the full closed sweep as one page (no
                    // cursor), ordered newest-closed first so the degraded path
                    // still reads like the GraphQL one.
                    let mut rows = self.rest_scan_rows("closed")?;
                    if ruled {
                        rows = self.matching_rows(rows, viewer.as_deref(), check.as_ref());
                    }
                    let mut issues: Vec<IssueFile> =
                        rows.into_iter().map(|r| fold_assignment(r.issue, &assignments)).collect();
                    issues.sort_by_key(|f| std::cmp::Reverse(f.task.updated_at));
                    return Ok(crate::issue_store::ClosedPage {
                        issues,
                        next_cursor: None,
                        remaining: None,
                        reset: None,
                        stale: None,
                    });
                }
            };
            pages += 1;
            let rows: Vec<crate::board_rules::ScanRow> =
                page.issues.into_iter().map(|gh| self.scan_row(gh)).collect();
            let rows = if ruled { self.matching_rows(rows, viewer.as_deref(), check.as_ref()) } else { rows };
            kept.extend(rows.into_iter().map(|r| fold_assignment(r.issue, &assignments)));
            let done = !ruled
                || page.next_cursor.is_none()
                || kept.len() >= CLOSED_PAGE_SIZE
                || pages >= RULED_CLOSED_PAGES;
            cursor = page.next_cursor;
            if done {
                return Ok(crate::issue_store::ClosedPage {
                    issues: kept,
                    next_cursor: cursor,
                    remaining: page.remaining,
                    reset: page.reset,
                    stale: None,
                });
            }
        }
    }

    fn get(&self, id: &str) -> Result<Option<IssueFile>> {
        shelbi_core::validate_task_id(id)?;
        self.refuse_shared_id(id)?;
        // The fresh single-issue path (`Plans/github-issue-caching-and-rate-limits.md`
        // §3). Resolve the id to a GitHub `number` — from the process-local cache,
        // then the published index's id→number map — and fetch that one issue
        // through GraphQL (one point), instead of the old eventually-consistent
        // label-filtered REST list. Every action path (`issue show`/`start`/
        // `resume`/`move`/`edit`/`prio`, review-slot load, `zen probe`, the
        // ready-marker handoff, the review→done transition) reads through here, so
        // each acts on the latest body and status, never a stale index copy.
        //
        // Fast path: a number the index or a prior read already resolved. It is
        // verified against the fetched issue's id, so a (practically impossible)
        // stale mapping can never return the wrong issue — it just falls through
        // to the authoritative search.
        if let Some(number) = self.cached_number(id).or_else(|| self.index_number(id)) {
            if let Some(tf) = self.fetch(number)? {
                if tf.task.id == id {
                    self.remember_number(id, number);
                    self.refresh_index_entry(&tf, number);
                    return Ok(Some(tf));
                }
            }
            // The cached/index number no longer names this id — re-resolve.
            self.forget_number(id);
        }
        // Search fallback: an id the open index does not carry — a done/canceled
        // task, or one added since the last daemon tick. One GraphQL point, and
        // (unlike REST label search) the number it returns is fetched directly,
        // so the eventual-consistency window only ever delays *resolution*, never
        // returns a stale body.
        let Some(number) = self.search_number(id)? else {
            return Ok(None);
        };
        let Some(tf) = self.fetch(number)? else {
            return Ok(None);
        };
        if tf.task.id != id {
            return Ok(None);
        }
        self.remember_number(id, number);
        self.refresh_index_entry(&tf, number);
        Ok(Some(tf))
    }

    fn fetch_many(&self, ids: &[&str]) -> Result<Vec<IssueFile>> {
        // Resolve every id to a number (cache / index / search), then pull them
        // all in one aliased GraphQL request — the batch read the orchestrator
        // drain and `zen scan` use when they need fresh copies of a handful of
        // specific issues rather than the whole published board. Ids that don't
        // resolve are simply absent from the result, matching the default's
        // "present issues only, never an error" contract.
        let mut numbers: Vec<i64> = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(n) = self.resolve_number(id)? {
                numbers.push(n);
            }
        }
        numbers.sort_unstable();
        numbers.dedup();
        let fetched = self.fetch_many_numbers(&numbers)?;
        // Warm the per-number cache and the id→number map from the batch, but
        // leave the published index to the daemon: a bulk fresh read is a
        // decision input, not a sidebar update, and rewriting the index file
        // once per issue would be needless write amplification.
        for (tf, number) in &fetched {
            self.cache_issue(*number, tf);
            self.remember_number(&tf.task.id, *number);
        }
        Ok(fetched.into_iter().map(|(tf, _)| tf).collect())
    }

    fn fetch_many_partial(&self, ids: &[&str]) -> Result<(Vec<IssueFile>, Vec<String>)> {
        // Resolve each id to a number **independently** so one failing id-search
        // can't abort the batch (the retry-storm the Activity feed hit): a failed
        // resolve lands in `failed` (the caller retries it under backoff), an id
        // that resolves to nothing is a miss (absent from both lists), and the
        // numbers that did resolve are pulled in one aliased request.
        let mut numbers: Vec<i64> = Vec::with_capacity(ids.len());
        let mut num_to_id: BTreeMap<i64, String> = BTreeMap::new();
        let mut failed: Vec<String> = Vec::new();
        for id in ids {
            match self.resolve_number(id) {
                Ok(Some(n)) => {
                    numbers.push(n);
                    num_to_id.entry(n).or_insert_with(|| (*id).to_string());
                }
                Ok(None) => {}
                Err(_) => failed.push((*id).to_string()),
            }
        }
        numbers.sort_unstable();
        numbers.dedup();
        let fetched = match self.fetch_many_numbers(&numbers) {
            Ok(f) => f,
            Err(_) => {
                // The ids resolved to numbers but the aliased body read failed as
                // a whole: those ids didn't come back, so they're failures to
                // retry under backoff, never misses to freeze. Report them failed
                // and resolve nothing this call.
                failed.extend(num_to_id.into_values());
                return Ok((Vec::new(), failed));
            }
        };
        for (tf, number) in &fetched {
            self.cache_issue(*number, tf);
            self.remember_number(&tf.task.id, *number);
        }
        Ok((fetched.into_iter().map(|(tf, _)| tf).collect(), failed))
    }

    fn add(&self, spec: NewIssue) -> Result<Issue> {
        Ok(self.add_with_assignees(spec)?.issue)
    }

    fn add_with_assignees(&self, mut spec: NewIssue) -> Result<crate::Added> {
        shelbi_core::validate_task_id(&spec.id)?;
        // Under board rules, plan the issue before anything is written: a
        // create no rule would show is refused here, with what's missing
        // (`Plans/tracker-matching-rules.md` §3.2, U7).
        let viewer = self.resolve_viewer_login();
        // A create that asks nothing (a migration onto GitHub) gets the
        // default rule's fields when one can hold it, so a moved issue is on
        // the board; otherwise it is created as before, with a warning.
        let mut warnings = Vec::new();
        let planned = match spec.rule_ask.take() {
            Some(ask) => Some(self.plan_create(&ask, &spec.column, viewer.as_deref())?),
            None if self.rules.is_empty() => None,
            None => match self.plan_create(&crate::RuleAsk::cli(), &spec.column, viewer.as_deref()) {
                Ok(plan) => Some(plan),
                Err(e) => {
                    warnings.push(format!("`{}` was created outside the board rules: {e}", spec.id));
                    None
                }
            },
        };
        let milestone = match planned.as_ref().and_then(|(p, _)| p.names(Field::Milestone).into_iter().next()) {
            Some(title) => Some(self.milestone_number(&title)?),
            None => None,
        };
        // A card that already exists (same shelbi id) must not be silently
        // duplicated into a second issue — `add` is create-exclusive, matching
        // the filesystem backend's no-overwrite guarantee.
        if self.get_raw(&spec.id)?.is_some() {
            return Err(Error::Other(format!(
                "issue `{}` already exists in {}",
                spec.id, self.repo
            )));
        }
        // Priority: an explicit slot wins; otherwise append to the destination
        // status (priority = current count), the same rule the filesystem
        // backend uses. Priority is a plain int in the metadata block.
        let priority = match spec.priority {
            Some(p) => p,
            None => self.list_in_status(&spec.column)?.len() as u32,
        };

        let id_anchor = id_label(&spec.id);
        let status_label = status_label_name(&spec.column);
        // Auto-create every label this write applies (id + the status set) so a
        // fresh repo bootstraps without a separate provisioning step.
        self.ensure_labels(&self.bootstrap_labels(&[id_anchor.clone(), status_label.clone()]))?;

        let mut meta = meta_from_new(&spec, priority);
        // When the anchor label had to be truncated to fit GitHub's 50-char cap
        // it no longer carries the full id, so stamp the authoritative id into
        // the body block for a lossless read-back. A short id round-trips
        // through its verbatim label alone, so its body stays unchanged.
        if id_is_truncated(&spec.id) {
            meta.id = Some(spec.id.clone());
        }
        let body = build_body(&spec.body, &meta);

        // Assign the new issue to the authenticated user so the work Shelbi files
        // stays Zen-eligible (the scan only auto-promotes issues assigned to the
        // user). GitHub's native `assignees` is the source of truth — this is not
        // written into the fenced metadata block. If the login can't be resolved
        // (an unauthenticated token, offline), create it unassigned with a warning
        // rather than failing the create; it simply won't be Zen-eligible.
        let assignee = match &planned {
            Some((plan, _)) if !plan.assigns_me() => None,
            _ => viewer,
        };
        if assignee.is_none() && planned.as_ref().is_none_or(|(p, _)| p.assigns_me()) {
            tracing::warn!(
                repo = %self.repo,
                id = %spec.id,
                "could not resolve the authenticated GitHub login; creating the issue \
                 unassigned (it will not be Zen-eligible until assigned)"
            );
        }

        let mut fields = vec![
            ("title", spec.title.clone()),
            ("body", body),
            ("labels[]", id_anchor),
            ("labels[]", status_label),
        ];
        if let Some(login) = &assignee {
            fields.push(("assignees[]", login.clone()));
        }
        if let Some((plan, _)) = &planned {
            for label in plan.names(Field::Label) {
                fields.push(("labels[]", label));
            }
            for login in plan.names(Field::Assignee) {
                if assignee.as_ref().is_none_or(|me| !me.eq_ignore_ascii_case(&login)) {
                    fields.push(("assignees[]", login));
                }
            }
            if let Some(kind) = plan.names(Field::Type).into_iter().next() {
                fields.push(("type", kind));
            }
        }
        if let Some(number) = milestone {
            fields.push(("milestone", number.to_string()));
        }
        let created: GhIssue = match self.api_send(
            "POST",
            &format!("repos/{}/issues", self.repo),
            &fields,
        ) {
            Ok(out) => parse_json_object(&out)?,
            // The create's outcome is unknown: the request went out but no usable
            // response came back (a connection drop or a post-send 5xx), so it was
            // not retried. The POST stamps the `shelbi:id/<id>` anchor label
            // (`get_raw` resolves by exactly that label), so a single reconcile
            // read settles whether GitHub applied it. If it landed, continue as if
            // the POST had returned; if it did not — or the reconcile read itself
            // fails — surface a typed unknown-outcome error naming the exact
            // recovery command. (A later *manual* retry is also safe: the
            // create-exclusive pre-check above returns "already exists" rather than
            // creating a second issue.)
            Err(e) if e.is_unknown_write_outcome() => match self.get_raw(&spec.id) {
                Ok(Some(gh)) => gh,
                _ => {
                    return Err(Error::UnknownWriteOutcome(format!(
                        "creating issue `{id}` in {repo}: the request reached GitHub \
                         but no usable response came back, so the issue may or may \
                         not have been created; it was not retried to avoid a \
                         duplicate. Run `shelbi issue show {id}` to check, then retry \
                         only if it is absent.",
                        id = spec.id,
                        repo = self.repo,
                    )))
                }
            },
            Err(e) => return Err(e),
        };

        // Record the number the create returned so an immediate `get(id)` after
        // `add` resolves it directly (plan open question: "`add` followed by an
        // immediate `get` should use the number the create returned, not the
        // search", which is eventually consistent). A non-terminal card also
        // seeds the published index's id→number map for other processes before
        // the next daemon tick; a terminal card stays off the open index.
        self.remember_number(&spec.id, created.number);
        let column_name = spec.column.to_string();
        let created_facts = created.rule_facts(&self.repo);
        if !is_terminal(&spec.column) {
            let _ = crate::board_index::record_board_index_number(
                &self.project,
                &spec.id,
                created.number,
            );
        }

        // Creating straight into a terminal status closes the issue, so the
        // board and GitHub agree the moment the card exists.
        if is_terminal(&spec.column) {
            self.set_state(created.number, "closed", terminal_reason(&spec.column))?;
        }

        let issue = Issue {
            id: spec.id,
            title: spec.title,
            column: spec.column,
            priority,
            // Assignment is ephemeral local routing, never stored on GitHub.
            assigned_to: None,
            workflow: spec.workflow,
            branch: spec.branch,
            pr: spec.pr,
            depends_on: spec.depends_on,
            prefers_machine: spec.prefers_machine,
            zen: spec.zen,
            launch: spec.launch,
            created_at: created.created_at,
            updated_at: created.updated_at,
            params: spec.params,
        };

        // Publish the canonical post-write copy into the render-path caches from
        // the `Issue` we just built (it carries `spec.column`, the true
        // destination), never `created.into_issue_file()`: a terminal create is a
        // POST that returns the issue still open, followed by a separate close,
        // so the create response would publish the wrong lane.
        let mut tf = IssueFile {
            task: issue.clone(),
            body: spec.body,
            // The tracker assignees GitHub actually recorded on the create (the
            // authenticated user, when the assignee was sent and accepted), read
            // straight off the POST response so the published card is Zen-eligible
            // immediately rather than waiting for the next board refresh.
            tracker_assignees: created.assignees.iter().map(|u| u.login.clone()).collect(),
            home: github_home(&self.repo, created.number),
        };
        // GitHub silently drops an assignee the account may not assign (no push
        // access), so the create lands unassigned: say so rather than leaving the
        // user to wonder why the orchestrator never starts it.
        if let Some(login) = &assignee {
            if !tf.tracker_assignees.iter().any(|a| a.eq_ignore_ascii_case(login)) {
                tracing::warn!(
                    repo = %self.repo,
                    id = %tf.task.id,
                    login = %login,
                    "GitHub did not record the authenticated user as the new issue's \
                     assignee; it was created unassigned"
                );
            }
        }
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        self.publish_write(&tf, created.number);

        let mut added = crate::Added {
            issue,
            tracker_assignees: tf.tracker_assignees,
            notes: Vec::new(),
            warnings,
        };
        if let Some((plan, res)) = planned {
            self.check_created(&plan, &res, created_facts, &column_name, created.number, created.node_id.as_deref(), &mut added);
        }
        Ok(added)
    }

    fn viewer_login(&self) -> Option<String> {
        self.resolve_viewer_login()
    }

    fn is_native_id(&self, id: &str) -> bool {
        // An issue with no matching `shelbi:id/*` label reads as its bare
        // number.
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
    }

    fn claim(&self, id: &str) -> Result<Vec<String>> {
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        let login = self.resolve_viewer_login().ok_or_else(|| {
            Error::Other("could not resolve the authenticated GitHub login".to_string())
        })?;
        // Adds the login beside any existing assignees (GitHub's add-assignees
        // endpoint never removes one), and answers with the whole updated issue.
        let out = self.api_send(
            "POST",
            &format!("repos/{}/issues/{}/assignees", self.repo, gh.number),
            &[("assignees[]", login)],
        )?;
        let after: GhIssue = parse_json_object(&out)?;
        let mut tf = self.to_issue_file(after);
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        self.publish_write(&tf, gh.number);
        Ok(tf.tracker_assignees)
    }

    fn move_status(&self, id: &str, to: &Column, _reason: &str) -> Result<Option<StatusMove>> {
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        // The interpreted column *before* the write, through the same state+label
        // mapping the read path uses. A half-applied move (an issue left open on
        // GitHub carrying a terminal label) reads as `backlog` here, so the
        // recorded edge matches the lane the card was actually rendering in.
        let from = gh.column(|| self.initial_status_column(&gh));
        let workflow = self.move_workflow_name(&gh);

        let to_label = status_label_name(to);
        // A terminal target closes the issue; a non-terminal one opens it.
        let desired_state = if is_terminal(to) { "closed" } else { "open" };
        // `Some("completed")` for `done`, `Some("not_planned")` for `canceled`,
        // `None` otherwise. GitHub applies it only when `state` transitions.
        let desired_reason = terminal_reason(to);

        // Skip with zero requests only when GitHub already agrees on *both*
        // axes: the current status label maps to the destination column, and
        // the state already matches. The label alone is not enough — a
        // half-applied move whose label landed but whose close did not still
        // needs the closing PATCH, and comparing only the interpreted column
        // (as the old `from == *to` check did) let that retry return early
        // forever. Compare through `from_status_id` so an aliased label (`wip`,
        // `in_progress`) that already maps to `to` isn't rewritten just to
        // canonicalise it.
        let current = gh.status_label().map(Column::from_status_id);
        if current.as_ref() == Some(to) && gh.state == desired_state {
            // Already there on both axes — no request, no event. Mirrors the
            // filesystem backend returning `None` for a no-op move.
            return Ok(None);
        }

        // Ensure the destination status label exists before applying it.
        self.ensure_labels(std::slice::from_ref(&to_label))?;

        // One verified PATCH replaces the whole label set (keeping the id anchor
        // and any human labels, replacing the single `shelbi:status/*` one) and
        // sets the state and close reason together. `PATCH /issues/{n}` replaces
        // the entire label set exactly as `PUT .../labels` did, so this never
        // leaves the issue open carrying a terminal label the way the old
        // label-then-state pair could when the second write failed.
        let mut labels = gh.non_status_labels();
        labels.push(to_label.clone());
        let mut fields: Vec<(&str, String)> =
            labels.iter().map(|l| ("labels[]", l.clone())).collect();
        fields.push(("state", desired_state.to_string()));
        if let Some(r) = desired_reason {
            fields.push(("state_reason", r.to_string()));
        }
        // Whether the PATCH actually transitions the open/closed state. GitHub
        // applies `state_reason` only on a real transition, so a
        // terminal-to-terminal move (`done` → `canceled`, decision 8) keeps the
        // issue closed and returns the *old* reason. That is a single PATCH with
        // the status label as the authority — never a reopen-then-close pair,
        // which would open a transient window with a terminal label. So
        // `state_reason` is verified only when the state moved; skipping the
        // check on an unchanged state never turns a good move into an error.
        let state_changed = gh.state != desired_state;

        let out = self.api_send(
            "PATCH",
            &format!("repos/{}/issues/{}", self.repo, gh.number),
            &fields,
        )?;
        // Parse and verify GitHub applied what was requested — a token that
        // silently dropped a field (no label permission, say) must be an error,
        // not a success. Bound to a named local: a later task feeds this parsed
        // issue into the per-issue cache.
        let after: GhIssue = parse_json_object(&out)?;

        // Exactly one `shelbi:status/*` label, mapping to the destination.
        let status_ids: Vec<&str> = after
            .labels
            .iter()
            .filter_map(|l| l.name.strip_prefix(STATUS_LABEL_PREFIX))
            .collect();
        if status_ids.len() != 1 {
            return Err(Error::Other(format!(
                "issue `{id}` in {}: move did not apply — expected exactly one \
                 shelbi:status/* label, found {} ({:?})",
                self.repo,
                status_ids.len(),
                status_ids
            )));
        }
        let applied = Column::from_status_id(status_ids[0]);
        if applied != *to {
            return Err(Error::Other(format!(
                "issue `{id}` in {}: move did not apply — status label is `{}`, expected `{}`",
                self.repo,
                applied.as_str(),
                to.as_str()
            )));
        }
        if after.state != desired_state {
            return Err(Error::Other(format!(
                "issue `{id}` in {}: move did not apply — state is `{}`, expected `{}`",
                self.repo, after.state, desired_state
            )));
        }
        if state_changed && !reason_applied(desired_reason, after.state_reason.as_deref()) {
            return Err(Error::Other(format!(
                "issue `{id}` in {}: move did not apply — state_reason is `{:?}`, expected `{:?}`",
                self.repo, after.state_reason, desired_reason
            )));
        }

        // The verified PATCH response *is* the canonical post-write issue, so
        // publish it into the render-path caches straight from here — never a
        // follow-up `get`, which could serve a stale index copy and undo the
        // move. Publish whether this call goes on to report a column change
        // (`Some`) or a label-only repair (`Ok(None)`): the index entry changed
        // either way. Only the zero-request early return above (already there on
        // both axes) publishes nothing.
        let mut tf = self.to_issue_file(after);
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        self.publish_write(&tf, gh.number);

        // `Some` only on an actual column change (the `IssueStore` contract the
        // poller and CLI rely on for events and transition actions). A write
        // that only repaired a stale label without changing the interpreted
        // column reports nothing moved — no event, no self-edge.
        Ok(if from == *to {
            None
        } else {
            Some(StatusMove {
                from,
                to: to.clone(),
                workflow,
            })
        })
    }

    fn set_priority(&self, id: &str, pos: PrioMove) -> Result<()> {
        let Some(target) = self.get(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        // Reorder within the issue's current status, then renumber the column to
        // contiguous 0..N — the same client-side ordering the read path sorts
        // by and the filesystem backend maintains on disk.
        let mut column = self.list_in_status(&target.task.column)?;
        // The REST list is eventually consistent, but `get` reads the issue by
        // number. Right after a create (`issue add --top`, the New task dialog's
        // "Top of queue") the list can still lack the new issue, so splice the
        // fresh copy in at its priority slot rather than refusing the reorder.
        let idx = match column.iter().position(|tf| tf.task.id == id) {
            Some(idx) => idx,
            None => {
                let key = |tf: &IssueFile| (tf.task.priority, tf.task.id.clone());
                let target_key = key(&target);
                let at = column.partition_point(|tf| key(tf) < target_key);
                column.insert(at, target);
                at
            }
        };
        let last = column.len().saturating_sub(1);
        let dest = match pos {
            PrioMove::Top => 0,
            PrioMove::Bottom => last,
            PrioMove::Up => idx.saturating_sub(1),
            PrioMove::Down => (idx + 1).min(last),
            PrioMove::Set(n) => (n as usize).min(last),
        };
        if dest == idx {
            return Ok(());
        }
        let moved = column.remove(idx);
        column.insert(dest, moved);
        // Only rewrite the issues whose integer priority actually changed.
        for (new_prio, tf) in column.iter().enumerate() {
            if tf.task.priority != new_prio as u32 {
                self.rewrite_priority(&tf.task.id, new_prio as u32)?;
            }
        }
        Ok(())
    }

    fn set_fields(&self, id: &str, fields: IssueFields) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        // `assigned_to` is ephemeral local routing (plan §3) — never stored on
        // GitHub. It is persisted to the local assignment overlay instead, so an
        // assign/start/resume through this seam is recoverable by the daemon's
        // ownership scans. Apply it first so an `assigned_to`-only update still
        // lands (it just touches nothing on the remote).
        if let Some(assigned_to) = &fields.assigned_to {
            if assigned_to.is_some() {
                self.refuse_shared_id(id)?;
            }
            crate::set_task_assignment(&self.project, id, assigned_to.as_deref())?;
        }
        if fields.branch.is_none()
            && fields.depends_on.is_none()
            && fields.prefers_machine.is_none()
            && fields.title.is_none()
            && fields.workflow.is_none()
            && fields.body.is_none()
            && fields.pr.is_none()
            && fields.zen.is_none()
            && fields.launch.is_none()
            && fields.params.is_empty()
        {
            // `assigned_to` was the only field — the overlay write above is the
            // whole operation; nothing to PATCH on the remote. But the published
            // index folds the overlay onto every entry, so patch the new owner
            // into this id's existing entry in place (no backend read) so
            // `shelbi issue start` shows it before the next daemon tick.
            self.publish_assignment_overlay(id)?;
            return Ok(());
        }
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        let (mut prose, mut meta) = gh.text_for_write(id)?;
        // The GitHub issue title and the shelbi body prose are stored natively;
        // branch / depends_on / prefers_machine / workflow live in the meta
        // block folded into the issue body. Accumulate a single PATCH.
        let mut params: Vec<(&str, String)> = Vec::new();
        let mut body_changed = false;
        if let Some(branch) = fields.branch {
            if meta.branch != branch {
                meta.branch = branch;
                body_changed = true;
            }
        }
        if let Some(depends_on) = fields.depends_on {
            if meta.depends_on != depends_on {
                meta.depends_on = depends_on;
                body_changed = true;
            }
        }
        if let Some(prefers_machine) = fields.prefers_machine {
            if meta.prefers_machine != prefers_machine {
                meta.prefers_machine = prefers_machine;
                body_changed = true;
            }
        }
        let sets_workflow = fields.workflow.is_some();
        if let Some(workflow) = fields.workflow {
            if meta.workflow != workflow {
                meta.workflow = workflow;
                body_changed = true;
            }
        }
        if let Some(pr) = fields.pr {
            if meta.pr != pr {
                meta.pr = pr;
                body_changed = true;
            }
        }
        if let Some(zen) = fields.zen {
            if meta.zen != zen {
                meta.zen = zen;
                body_changed = true;
            }
        }
        if let Some(launch) = fields.launch {
            if meta.launch != launch {
                meta.launch = launch;
                body_changed = true;
            }
        }
        body_changed |= crate::issue_store::apply_param_edits(&mut meta.params, fields.params);
        if let Some(new_prose) = fields.body {
            if prose != new_prose {
                prose = new_prose;
                body_changed = true;
            }
        }
        if let Some(title) = fields.title {
            if gh.title != title {
                params.push(("title", title));
            }
        }
        if body_changed {
            if !sets_workflow {
                self.keep_rule_workflow(&gh, &mut meta);
            }
            params.extend(self.text_fields(id, &gh, &prose, &meta)?);
        }
        if params.is_empty() {
            return Ok(());
        }
        // The PATCH response is the full updated issue — publish it into the
        // render-path caches so the new title/body/fields show before the next
        // daemon tick, sourced from the mutation's own response, not a re-read.
        let after = self.patch_text(id, &gh, &params)?;
        let mut tf = self.to_issue_file(after);
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        self.publish_write(&tf, gh.number);
        Ok(())
    }

    fn cancel(&self, id: &str, reason: &str) -> Result<Option<StatusMove>> {
        // Cancel = move-and-unassign to the terminal `canceled` status (closes
        // the issue as `not_planned`), clearing the local assignment overlay so a
        // canceled card isn't relaunched on its old workspace — the same
        // reasoning as the filesystem backend.
        self.move_status_and_unassign(id, &Column::canceled(), reason)
    }

    fn move_status_and_unassign(
        &self,
        id: &str,
        to: &Column,
        reason: &str,
    ) -> Result<Option<StatusMove>> {
        let mv = self.move_status(id, to, reason)?;
        // Drop the local assignment overlay regardless of whether the status
        // actually changed (matching the filesystem backend's move-and-unassign,
        // which clears the owner even on a no-op move).
        crate::set_task_assignment(&self.project, id, None)?;
        Ok(mv)
    }

    fn delete(&self, id: &str) -> Result<()> {
        // GitHub's REST API cannot hard-delete an issue, so `rm` maps to the
        // nearest durable effect: close it as `not_planned` (the same terminal
        // state a cancel reaches). Idempotent — a missing/closed issue is a
        // no-op. GraphQL `deleteIssue` exists but needs elevated repo scope, so
        // the REST close is the portable choice for the experimental backend.
        let Some(gh) = self.get_raw(id)? else {
            // Still drop any stale local assignment for a card GitHub no longer
            // knows about, so the overlay doesn't leak owners.
            crate::set_task_assignment(&self.project, id, None)?;
            return Ok(());
        };
        if gh.state != "closed" {
            self.set_state(gh.number, "closed", Some("not_planned"))?;
        }
        // A deleted card has no owner — clear the overlay.
        crate::set_task_assignment(&self.project, id, None)?;
        Ok(())
    }

    fn renumber(&self, status: &Column) -> Result<()> {
        // Rewrite the column's stored priorities to contiguous 0..N — the same
        // repair the filesystem backend does, expressed as the client-side
        // reorder GitHub priorities are maintained by.
        let column = self.list_in_status(status)?;
        for (idx, tf) in column.iter().enumerate() {
            if tf.task.priority != idx as u32 {
                self.rewrite_priority(&tf.task.id, idx as u32)?;
            }
        }
        Ok(())
    }

    fn park_review(&self, id: &str) -> Result<Option<String>> {
        // Parked markers are local daemon state for the review-slot auto-loader.
        // The prior owner lives in the local assignment overlay (GitHub stores
        // none), so report and clear it, then set the parked marker — mirroring
        // the filesystem backend's park (clear owner + mark parked in one step).
        let was = crate::get_task_assignment(&self.project, id)?;
        crate::set_task_assignment(&self.project, id, None)?;
        crate::set_task_parked(&self.project, id)?;
        Ok(was)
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
        // The github expression of the atomic reject: append the reviewer's
        // feedback to the human prose (preserving the fenced metadata block),
        // then bounce the card back to `ready` and drop the local assignment
        // overlay. GitHub has no cross-request transaction, so the body edit and
        // the label swap are two calls; ordering the edit first means a failure
        // between them leaves the feedback recorded rather than a moved-but-
        // unedited card the next worker would pick up with no context.
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!(
                "issue `{id}` not found in {}",
                self.repo
            )));
        };
        let (prose, mut meta) = gh.text_for_write(id)?;
        self.keep_rule_workflow(&gh, &mut meta);
        let feedback = crate::format_review_feedback_section(reason, date);
        let new_prose = format!("{}{}", prose, feedback);
        self.patch_text(id, &gh, &self.text_fields(id, &gh, &new_prose, &meta)?)?;
        // Move to `ready` and clear the owner overlay in one step — the same
        // move-and-unassign the filesystem reject performs. Returns `None` when
        // the card was already in `ready` (the body edit + unassign still land),
        // matching the filesystem backend.
        self.move_status_and_unassign(id, ready, "user:review-reject")
    }

    fn poll_changes(&self, since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)> {
        // Live read + watermark, no content cache (plan D3). The first poll
        // from `Cursor::start()` just establishes the high-water `updated_at`
        // and reports nothing; later edits (issue `updated_at` moved past the
        // cursor) surface as upserts, and comments on those same freshly-touched
        // issues (created past the cursor) surface as CommentAdded.
        let path = format!("repos/{}/issues", self.repo);
        // On a warm cursor, scope the list to issues touched at/after the
        // watermark (`since=`, plan D3 — "GitHub supports this cheaply"). On a
        // quiescent board this transfers next to nothing, so the pass stays well
        // inside the `gh` rate budget instead of re-listing the whole repo every
        // tick. The cold first poll has no watermark and lists the board once to
        // seed the high-water mark. `since=` is *inclusive* (updated_at >= w),
        // but the strictly-greater filter below drops an issue sitting exactly at
        // the watermark, so a change is never surfaced twice across polls.
        let since_param = since.watermark().map(|w| format!("since={}", w.to_rfc3339()));
        let mut extra: Vec<&str> = vec!["-f", "state=all", "-f", "per_page=100"];
        if let Some(param) = since_param.as_deref() {
            extra.push("-f");
            extra.push(param);
        }
        let issues = self.api_issues(&path, &extra)?;

        let mut changes = Vec::new();
        let mut high = since.watermark();
        let mut touched: Vec<(String, i64)> = Vec::new();

        for gh in issues {
            if gh.is_pull_request() {
                continue;
            }
            let updated = gh.updated_at;
            high = Some(high.map_or(updated, |h| h.max(updated)));
            if since.watermark().is_some_and(|w| updated > w) {
                let number = gh.number;
                let tf = self.to_issue_file(gh);
                touched.push((tf.task.id.clone(), number));
                changes.push(IssueChange::Upserted(Box::new(tf)));
            }
        }

        // Comment detection is scoped to issues whose `updated_at` advanced —
        // adding a comment bumps the issue's `updated_at`, so a new comment can
        // only be on one of those. Only meaningful once past `start`.
        if let Some(w) = since.watermark() {
            for (issue_id, number) in touched {
                // Scope the per-issue comment fetch with the same `since=`
                // watermark so we only pull comments GitHub touched since the
                // last poll (plan D3 "comments `since=`"), then keep only the
                // ones genuinely *created* past the cursor — an edit to a
                // pre-cursor comment is returned by `since=` but is not a new
                // comment, so the `created_at > w` filter drops it.
                for comment in self.comments_for_number_since(number, Some(w))? {
                    if comment.created_at > w {
                        high = Some(high.map_or(comment.created_at, |h| h.max(comment.created_at)));
                        changes.push(IssueChange::CommentAdded {
                            issue_id: issue_id.clone(),
                            comment,
                        });
                    }
                }
            }
        }

        Ok((changes, high.map_or_else(Cursor::start, Cursor::at)))
    }

    fn list_comments(&self, id: &str) -> Result<Vec<IssueComment>> {
        // Resolve the shelbi id to an issue number, then read its comments live.
        let Some(gh) = self.get_raw(id)? else {
            return Ok(Vec::new());
        };
        self.comments_for_number(gh.number)
    }

    fn add_comment(&self, id: &str, body: &str) -> Result<IssueComment> {
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        // Append a hidden per-call marker so a lost-response retry can recognize
        // its own already-posted comment on reconcile and never post a duplicate.
        // Two identical `("body", body)` comments are otherwise indistinguishable.
        // The marker is stripped on every read-back (`GhComment::into_comment`),
        // so it never reaches `list_comments`, the review pane, or a
        // `CommentAdded` event.
        let marker = comment_marker();
        let posted = format!("{body}\n\n{marker}");
        match self.api_send(
            "POST",
            &format!("repos/{}/issues/{}/comments", self.repo, gh.number),
            &[("body", posted)],
        ) {
            Ok(out) => {
                let created: GhComment = parse_json_object(&out)?;
                Ok(created.into_comment())
            }
            // Unknown outcome: the comment may or may not have posted. A single
            // reconcile read of this issue's comments looks for the marker on the
            // raw bodies; if it is there the comment landed, otherwise (or if the
            // reconcile read fails) surface a typed unknown-outcome error. No CLI
            // command lists comments today, so the honest recovery is the issue's
            // github.com page.
            Err(e) if e.is_unknown_write_outcome() => {
                match self.find_raw_comment_with_marker(gh.number, &marker) {
                    Ok(Some(raw)) => Ok(raw.into_comment()),
                    _ => Err(Error::UnknownWriteOutcome(format!(
                        "commenting on issue `{id}` in {repo}: the request reached \
                         GitHub but no usable response came back, so the comment may \
                         or may not have been posted; it was not retried to avoid a \
                         duplicate. Check https://github.com/{repo}/issues/{number} \
                         to see whether it is there before retrying.",
                        repo = self.repo,
                        number = gh.number,
                    ))),
                }
            }
            Err(e) => Err(e),
        }
    }
}

impl GitHubStore {
    /// The workflow name a [`StatusMove`] (and the move event it feeds) should
    /// record for `gh`: its explicit `workflow:` when the metadata block sets
    /// one, else the one a board rule gives it
    /// ([`GitHubStore::rule_workflow`]), otherwise the project's configured
    /// `default_workflow:`, falling back to the canonical [`DEFAULT_WORKFLOW_NAME`] only when the project config is
    /// unavailable or names no default.
    ///
    /// Mirrors the filesystem backend's `resolved_task_workflow_name_for_project`
    /// so a github-backed board logs the same `workflow=` on its move events as a
    /// local one. Without the project lookup a card that omits `workflow:` logged
    /// `workflow=default` even under a project whose `default_workflow:` was
    /// something else (e.g. `app`), which silently stripped that workflow's Zen
    /// local checks from the merge gate. The `load_project` failure is soft — the
    /// move itself already succeeded and the canonical default keeps the event
    /// well-formed — matching every other workflow-resolution call site.
    fn move_workflow_name(&self, gh: &GhIssue) -> String {
        gh.explicit_workflow()
            .or_else(|| self.rule_workflow(gh))
            .unwrap_or_else(|| self.default_workflow_name())
    }

    fn default_workflow_name(&self) -> String {
        crate::load_project(&self.project)
            .map(|p| p.default_workflow_name().to_string())
            .unwrap_or_else(|_| DEFAULT_WORKFLOW_NAME.to_string())
    }

    /// The workflow a board rule gives `gh`: only an issue without an id label
    /// takes one ([`GhIssue::is_native`], plan D6), and it is the one the
    /// published board shows. No API call, and nothing read with no rules.
    fn rule_workflow(&self, gh: &GhIssue) -> Option<String> {
        if self.rules.is_empty() || !gh.is_native() {
            return None;
        }
        crate::issue_rules::published_workflow(&self.project, &self.scan_identity(), &self.rules, &gh.resolved_id())
    }

    /// Write the workflow a board rule gives `gh` into the metadata about to be
    /// written: from here on the issue has Shelbi metadata, so it is on its own
    /// workflow, and that must be the one it is already being worked under.
    fn keep_rule_workflow(&self, gh: &GhIssue, meta: &mut ShelbiMeta) {
        if meta.workflow.is_none() {
            meta.workflow = self.rule_workflow(gh);
        }
    }

    /// The [`Column`] an issue with no `shelbi:status/*` label enters at: the
    /// resolved workflow's initial status, never a hardcoded `todo`.
    ///
    /// An issue authored on github.com carries no status label. Landing it in
    /// `todo` pre-promoted it into the ready lane and skipped the user's triage
    /// step, so it must instead enter at the workflow's declared entry status
    /// (`backlog` for the shipped `app`/`default` workflows). The workflow is
    /// resolved through the same chain every other call site uses
    /// ([`GitHubStore::move_workflow_name`]: explicit task `workflow:` ->
    /// project `default_workflow:` -> built-in `default`), then its
    /// [`Workflow::resolved_initial_status`] is mapped to a column.
    ///
    /// The load is soft, matching every other workflow-resolution call site: an
    /// unreadable workflow config falls back to the built-in
    /// [`shelbi_core::default_workflow`] (whose initial status is `backlog`), so
    /// a config gap can never resurrect the pre-promoting `todo`.
    fn initial_status_column(&self, gh: &GhIssue) -> Column {
        crate::board_rules::initial_status(&self.project, &self.move_workflow_name(gh))
    }

    /// [`GhIssue::into_issue_file`] with the unlabeled-open fallback resolved
    /// against this store's project config (see
    /// [`GitHubStore::initial_status_column`]). Every read/write path funnels
    /// its raw issues through here, so a github-authored issue lands in the
    /// workflow's initial status uniformly. The workflow load fires only for an
    /// unlabeled *open* issue — the closure is untouched for every labeled or
    /// closed one.
    fn to_issue_file(&self, gh: GhIssue) -> IssueFile {
        let column = gh.column(|| self.initial_status_column(&gh));
        let from_rule = self.rule_workflow(&gh);
        let mut tf = gh.into_issue_file(column, &self.repo);
        tf.task.workflow = tf.task.workflow.or(from_rule);
        tf
    }

    /// [`GitHubStore::to_issue_file`] before the board rules have a say: what a
    /// scan evaluates them on. A column the issue doesn't have yet is the
    /// project's default workflow's start, so which rules match never depends
    /// on what they matched last time.
    fn unruled_issue_file(&self, gh: GhIssue) -> IssueFile {
        let column = gh.column(|| {
            let name = gh.explicit_workflow().unwrap_or_else(|| self.default_workflow_name());
            crate::board_rules::initial_status(&self.project, &name)
        });
        gh.into_issue_file(column, &self.repo)
    }

    /// Resolve a shelbi id to the raw GitHub issue (number + fields), or `None`.
    ///
    /// Number-first, mirroring [`GitHubStore::get`]: a number already known from
    /// the process-local cache or the published index's id→number map is fetched
    /// directly and verified against the request (a stale mapping is dropped and
    /// falls through); an all-digit id is taken as a native GitHub issue number —
    /// the inverse of [`GhIssue::read_text`]'s number-as-id fallback, which is
    /// what makes an un-migrated issue (one carrying no `shelbi:id/*` label)
    /// actionable through every write and comment path; only then does it fall
    /// back to the `shelbi:id/*` label search. A label carried by more than one
    /// non-PR issue is a hard error, never an arbitrary pick, and a pull request
    /// is never returned on any of the three routes. Every successful resolution
    /// remembers the number so the post-write `get` (the `CachedIssueStore`
    /// write-through) resolves from the cache and never pays a search.
    fn get_raw(&self, id: &str) -> Result<Option<GhIssue>> {
        shelbi_core::validate_task_id(id)?;
        self.refuse_shared_id(id)?;

        // 1. A number the cache or index already resolved. It is fetched directly
        //    and verified against the request, so a (practically impossible)
        //    stale mapping can never return the wrong issue — it just falls
        //    through to the authoritative routes.
        if let Some(number) = self.cached_number(id).or_else(|| self.index_number(id)) {
            if let Some(gh) = self.get_raw_by_number(number)? {
                if gh.resolved_id() == id {
                    self.remember_number(id, gh.number);
                    return Ok(Some(gh));
                }
            }
            self.forget_number(id);
        }

        // 2. An all-digit id names a native GitHub issue number, fetched directly
        //    — the exact inverse of `read_text`'s number-as-id fallback. On a
        //    miss (the number names no issue) fall through to the label search,
        //    which still finds a labeled id that happens to be all digits.
        if id.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(number) = id.parse::<i64>() {
                if let Some(gh) = self.get_raw_by_number(number)? {
                    self.remember_number(id, gh.number);
                    return Ok(Some(gh));
                }
            }
        }

        // 3. The label search.
        let found = self.labeled_issue(id)?;
        if let Some(gh) = &found {
            self.remember_number(id, gh.number);
        }
        Ok(found)
    }

    /// The issue whose `shelbi:id/*` label says it is `id`, open or closed, by
    /// the REST label list. More than one is an error naming them, never
    /// whichever the API listed first, and so is an issue that has the label
    /// but whose text names another id: the label is taken, so nothing else may
    /// be created under it.
    fn labeled_issue(&self, id: &str) -> Result<Option<GhIssue>> {
        let path = format!("repos/{}/issues", self.repo);
        let label = id_label(id);
        let query = format!("labels={label}");
        let issues = self.api_issues(&path, &["-f", "state=all", "-f", &query, "-f", "per_page=100"])?;
        let (mut unmatched, mut found): (Vec<GhIssue>, Vec<GhIssue>) =
            issues.into_iter().filter(|gh| !gh.is_pull_request()).partition(GhIssue::is_native);
        if found.len() > 1 {
            return Err(self.shared_id_error(id, found.iter().map(|gh| gh.number).collect()));
        }
        if let (true, Some(gh)) = (found.is_empty(), unmatched.pop()) {
            return Err(Error::Other(format!(
                "issue #{n} in {} has the label `{label}`, but the settings in its text name another \
                 id, so it goes by its number: use `{n}`. To make it `{id}`, take the `id:` line out \
                 of its text",
                self.repo,
                n = gh.number,
            )));
        }
        Ok(found.pop())
    }

    fn shared_id_error(&self, id: &str, mut numbers: Vec<i64>) -> Error {
        numbers.sort_unstable();
        Error::Other(format!("{}: {}", self.repo, crate::board_index::shared_id_text(id, &numbers)))
    }

    /// Refuse `id` when the last board read found it on more than one open
    /// issue. No request for any other id. For one of those, the issues are
    /// read again first, so the id works as soon as the label is fixed.
    fn refuse_shared_id(&self, id: &str) -> Result<()> {
        let repo = self.board_repo_identity();
        let Some(numbers) = crate::issue_rules::published_shared_id(&self.project, &repo, id) else {
            return Ok(());
        };
        let mut having = Vec::new();
        for (node, number) in self.graphql_issues_by_number(&numbers)? {
            let gh = self.gh_issue_hydrating_labels(node)?;
            if !gh.is_closed() && gh.resolved_id() == id {
                having.push(number);
            }
        }
        match having.as_slice() {
            [] => self.forget_number(id),
            [only] => self.remember_number(id, *only),
            _ => return Err(self.shared_id_error(id, having)),
        }
        Ok(())
    }

    /// Fetch one issue by number as a raw [`GhIssue`] (the shape `get_raw` and
    /// the write paths act on), via the single-issue GraphQL query. `None` when
    /// the number names no issue. A pull request is never returned: GraphQL's
    /// `issue(number:)` yields null for a PR, and the explicit `is_pull_request`
    /// guard keeps the invariant even if that query's shape ever changes.
    fn get_raw_by_number(&self, number: i64) -> Result<Option<GhIssue>> {
        let Some(node) = self.graphql_single_issue(number)? else {
            return Ok(None);
        };
        // Every label, not the first ten: the id label decides the issue's id,
        // and a write that replaces the label set must keep the rest.
        let gh = self.gh_issue_hydrating_labels(node)?;
        if gh.is_pull_request() {
            return Ok(None);
        }
        Ok(Some(gh))
    }

    /// Split `owner/repo` into its two halves for the GraphQL `owner`/`name`
    /// variables. `validate()` already accepted the config, so this only guards
    /// against an empty or over-slashed value reaching the query.
    fn owner_and_name(&self) -> Result<(&str, &str)> {
        self.repo
            .split_once('/')
            .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
            .ok_or_else(|| {
                Error::InvalidIssueTracker(format!(
                    "issue_tracker.github.repo must be `owner/repo`, got `{}`",
                    self.repo
                ))
            })
    }

    /// Cold board read: every open issue via the paginated `BoardIndex` query.
    fn graphql_open_board(&self, with_projects: bool) -> Result<GraphQlBoardPage> {
        self.graphql_paginate(&board_index_query(with_projects), None, None)
    }

    /// Incremental board read: issues touched at/after `since` (both open and
    /// just-closed), via the `BoardIndexDelta` query.
    ///
    /// GitHub keeps `updatedAt` in whole seconds and compares it with `since`
    /// as sent, so an issue changed at 53.9 s reads as 53 and a `since` of 53.3
    /// skips it: a change in the second a refresh starts would stay unseen
    /// until the next cold read. Asking from the start of that second can only
    /// return an issue again, which changes nothing on the board.
    fn graphql_board_delta(&self, since: DateTime<Utc>, with_projects: bool) -> Result<GraphQlBoardPage> {
        let since = chrono::SubsecRound::trunc_subsecs(since, 0);
        self.graphql_paginate(&board_delta_query(with_projects), Some(since), None)
    }

    /// Record that this repo just fell back to the REST list, and warn **once**
    /// per fallback episode (not per tick). A repo already in the fallback set
    /// logs nothing until it recovers.
    fn note_graphql_fallback(&self, err: &Error) {
        let newly = graphql_fallback_repos()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(self.repo.clone());
        if newly {
            tracing::warn!(
                repo = %self.repo,
                error = %err,
                "GitHub GraphQL board read failed (not a rate limit); falling back to the REST open list",
            );
        }
    }

    /// Record that this repo's GraphQL board read succeeded, and — only if it was
    /// previously in the REST fallback — log **once** that it recovered. A repo
    /// that was never in fallback logs nothing.
    fn note_graphql_recovered(&self) {
        let was = graphql_fallback_repos()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.repo);
        if was {
            tracing::info!(
                repo = %self.repo,
                "GitHub GraphQL board read recovered; back on the GraphQL path",
            );
        }
    }

    /// One `gh api graphql` request for `query` with the optional `after` cursor
    /// and `since` watermark, parsed into its issues-connection page + budget.
    /// The single-page primitive both the paginated board read and the one-shot
    /// closed-page read are built on.
    fn graphql_request(
        &self,
        query: &str,
        after: Option<&str>,
        since: Option<&str>,
    ) -> Result<GraphQlResponsePage> {
        let (owner, name) = self.owner_and_name()?;
        let query_arg = format!("query={query}");
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        // All variables are passed with `-f` (raw string), which is the right
        // wire form for the `String`/`DateTime` GraphQL scalars these queries
        // declare and avoids `-F`'s magic coercion of a numeric-looking cursor or
        // timestamp.
        let mut args: Vec<&str> = vec![
            "api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg,
        ];
        let after_arg = after.map(|c| format!("after={c}"));
        if let Some(arg) = after_arg.as_deref() {
            args.push("-f");
            args.push(arg);
        }
        let since_arg = since.map(|s| format!("since={s}"));
        if let Some(arg) = since_arg.as_deref() {
            args.push("-f");
            args.push(arg);
        }
        let out = (self.graphql)(&args)?;
        parse_graphql_board_response(&out)
    }

    /// Map a GraphQL issue node onto [`GhIssue`], fetching the remainder of its
    /// labels when the board node's `labels(first: 10)` page was truncated. The
    /// common (≤10-label) issue costs nothing extra — the branch is skipped — so
    /// the per-tick board request count is unchanged; only the rare overflowing
    /// issue pays the follow-up request(s). This is why the board fragments stay
    /// at `first: 10` rather than widening to dodge the fetch.
    fn gh_issue_hydrating_labels(&self, node: GhIssueNode) -> Result<GhIssue> {
        let more = node.labels.page_info.has_next_page;
        let after = node.labels.page_info.end_cursor.clone();
        let number = node.number;
        let mut gh = node.into_gh_issue();
        if more {
            gh.labels.extend(self.fetch_remaining_labels(number, after)?);
        }
        Ok(gh)
    }

    /// Page through one issue's labels past the first 10 via [`ISSUE_LABELS_QUERY`],
    /// following the label connection's own cursor until `hasNextPage` is false.
    /// `after` is the cursor the truncated board node reported. A `hasNextPage`
    /// with a null cursor is the same malformed response the board pagination
    /// refuses — fail rather than loop or silently drop labels.
    fn fetch_remaining_labels(
        &self,
        number: i64,
        mut after: Option<String>,
    ) -> Result<Vec<GhLabel>> {
        let (owner, name) = self.owner_and_name()?;
        let mut out: Vec<GhLabel> = Vec::new();
        while let Some(cursor) = after {
            let query_arg = format!("query={ISSUE_LABELS_QUERY}");
            let owner_arg = format!("owner={owner}");
            let name_arg = format!("name={name}");
            // `number` is an `Int!` (typed `-F`); the rest are `String` scalars.
            let number_arg = format!("number={number}");
            let after_arg = format!("after={cursor}");
            let args: Vec<&str> = vec![
                "api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg,
                "-F", &number_arg, "-f", &after_arg,
            ];
            let out_text = (self.graphql)(&args)?;
            let conn = parse_issue_labels_response(&out_text)?;
            out.extend(conn.nodes);
            after = match (conn.page_info.has_next_page, conn.page_info.end_cursor) {
                (true, Some(next)) => Some(next),
                (false, _) => None,
                (true, None) => {
                    return Err(Error::Other(format!(
                        "GitHub GraphQL label read for issue #{number} in {} reported \
                         another page but no endCursor to advance on",
                        self.repo
                    )));
                }
            };
        }
        Ok(out)
    }

    /// Drive `query` across every page, following `pageInfo.endCursor`, and
    /// collect the issue nodes (mapped onto the REST [`GhIssue`] shape so the one
    /// existing label/metadata mapping serves both backends). The token budget
    /// from the last page's `rateLimit` rides back on the result.
    ///
    /// `stop_above`: when the first page's `totalCount` is past it, stop there
    /// and return that page with [`GraphQlBoardPage::stopped`] set (a cold read
    /// that will search instead of paging through every open issue).
    fn graphql_paginate(
        &self,
        query: &str,
        since: Option<DateTime<Utc>>,
        stop_above: Option<u64>,
    ) -> Result<GraphQlBoardPage> {
        let since_str = since.map(|s| s.to_rfc3339());
        let mut after: Option<String> = None;
        let mut issues: Vec<GhIssue> = Vec::new();
        // The budget from the most recent page. Left uninitialized: the `loop`
        // body assigns it before any break, so it is definitely set by the time
        // it is read after the loop, and no dead initializer is flagged.
        let mut budget: Option<GhRateLimit>;
        // The authenticated login repeats identically on every page, so the first
        // page that carries one wins and later pages don't clobber it with `None`.
        let mut viewer_login: Option<String> = None;
        let mut total_count: Option<u64> = None;
        let mut stopped = false;

        loop {
            let page = self.graphql_request(query, after.as_deref(), since_str.as_deref())?;
            budget = page.rate_limit;
            if viewer_login.is_none() {
                viewer_login = page.viewer_login;
            }
            if total_count.is_none() {
                total_count = page.connection.total_count;
                if stop_above.is_some_and(|limit| total_count.is_some_and(|n| n > limit)) {
                    stopped = true;
                    break;
                }
            }
            for node in page.connection.nodes {
                issues.push(self.gh_issue_hydrating_labels(node)?);
            }

            match (
                page.connection.page_info.has_next_page,
                page.connection.page_info.end_cursor,
            ) {
                (true, Some(cursor)) => after = Some(cursor),
                (false, _) => break,
                // `hasNextPage: true` with a null `endCursor` is a malformed
                // response: there is no cursor to advance on, so silently
                // stopping would publish a *short* board as if it were complete.
                // Fail the read instead — `refresh_board` routes this to the REST
                // open list rather than a truncated GraphQL board.
                (true, None) => {
                    return Err(Error::Other(format!(
                        "GitHub GraphQL board read for {} reported another page \
                         (hasNextPage) but no endCursor to advance on; refusing to \
                         publish a partial board",
                        self.repo
                    )));
                }
            }
        }
        Ok(GraphQlBoardPage {
            issues,
            remaining: budget.as_ref().and_then(|r| r.remaining),
            reset: budget.and_then(|r| r.reset_at).map(|dt| dt.timestamp()),
            viewer_login,
            total_count,
            stopped,
            strategy: crate::board_rules::StrategyRead::default(),
            queries: Vec::new(),
        })
    }

    // --- fresh single-issue fetch (plan §3) ----------------------------------

    /// Fetch one issue by its GitHub `number` as a **REST conditional `GET`** on
    /// the REST budget (decision 9). "Render stale, never act stale" (decision 1):
    /// an action read never depends on the age, `stale` flag, or contents of the
    /// published board index. The request is
    /// `gh api --include -X GET repos/<owner>/<repo>/issues/<number>`, with an
    /// `If-None-Match: <etag>` header when this process already holds a cached
    /// copy of that number *with its validator* (a fresh CLI process holds none
    /// and pays one full `200`; the `304`s accrue in the long-lived TUI, poller
    /// and daemon, which is where the volume came from). The dispositions, each
    /// exactly what the old GraphQL path produced:
    ///
    /// * `304 Not Modified` — the cached copy is remotely verified, so it is by
    ///   definition not stale. Return it as a normal success; no index age check
    ///   is involved any more.
    /// * `200` — parse the body into [`GhIssue`], fold the local assignment
    ///   overlay, and replace both the cached issue *and* its validator. REST
    ///   returns the full `labels` array, so the old `labels(first: 10)` cutoff is
    ///   gone on this path.
    /// * `404` — "no such issue"; drop any cached entry (the GraphQL null node's
    ///   result).
    /// * a number that names a **pull request** — REST `/issues/<n>` returns the
    ///   PR where GraphQL `issue(number:)` returned null, so the explicit
    ///   `is_pull_request` guard reproduces "no such issue".
    ///
    /// The conditional `GET` is accounted on `Budget::Rest` and participates in
    /// the REST read park: a parked budget fails with the typed rate-limit error
    /// (decision 1 — never serve the unverified cache to an action).
    fn fetch(&self, number: i64) -> Result<Option<IssueFile>> {
        let cached = self.cached_issue_entry(number);
        let etag = cached.as_ref().and_then(|(_, v)| v.clone());
        let path = format!("repos/{}/issues/{number}", self.repo);
        // `--include` (status line + headers, so the `ETag` and the HTTP status
        // are visible) and the pinned API version arrive from `runner-hygiene`;
        // this call adds only `-X GET`, the path, and the conditional header.
        let mut args: Vec<String> = vec![
            "api".into(),
            "--include".into(),
            "-H".into(),
            GH_REST_API_VERSION_HEADER.into(),
            "-X".into(),
            "GET".into(),
            path,
        ];
        let inm;
        if let Some(tag) = &etag {
            inm = format!("If-None-Match: {tag}");
            args.push("-H".into());
            args.push(inm);
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        // The single-issue read path (`park_aware_read` → `governed_read` on the
        // REST tier) returns the *raw* `--include` response unstripped, so this
        // caller can read the status line and `ETag` itself; a parked budget
        // short-circuits into the typed rate-limit error before any `gh` spawns.
        let raw = (self.gh)(&refs)?;
        match http_status_code(&raw) {
            // Remotely verified: hand back the cached copy. We only sent
            // `If-None-Match` when we held one, so a `304` implies a cached entry.
            Some(304) => {
                let Some((mut tf, _)) = cached else {
                    return Err(Error::Other(format!(
                        "GitHub returned 304 for issue #{number} in {} but no cached \
                         copy is held to return",
                        self.repo
                    )));
                };
                // The body is remotely verified, but the local assignment overlay
                // is *not* part of that body — assignment is local-only and never
                // written to GitHub, so assigning a workspace never bumps the
                // issue's `ETag`. The cached copy folded in whatever `assigned_to`
                // was current when the `200` cached it, which in a long-lived
                // process can be arbitrarily stale (e.g. the dev workspace that
                // built the task, after it has since been handed to a review
                // slot). Re-fold the *current* overlay so a `304` reflects the
                // live owner, exactly as the `200` branch below does.
                tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
                Ok(Some(tf))
            }
            // Gone: drop the cache, same as the GraphQL null node.
            Some(404) => {
                self.forget_issue(number);
                Ok(None)
            }
            // `200` (or a bare-JSON test fixture with no header block, whose
            // status is `None`) — parse the body.
            _ => {
                let body = http_response_body(&raw);
                let validator = extract_response_etag(&raw);
                let gh: GhIssue = parse_json_object(body)?;
                // A number that names a pull request is "no such issue".
                if gh.is_pull_request() {
                    self.forget_issue(number);
                    return Ok(None);
                }
                let mut tf = self.to_issue_file(gh);
                // Fold the local assignment overlay so a caller reads the owning
                // workspace even though the tracker stores no assignment.
                tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
                self.cache_issue_with_validator(number, &tf, validator);
                self.remember_number(&tf.task.id, number);
                Ok(Some(tf))
            }
        }
    }

    /// Fetch several issues by number in one aliased GraphQL request
    /// (`i0: issue(number: …) { … } i1: …`), one point each and a single round
    /// trip. Chunked so a very large batch stays within a sane query size.
    /// Returns each `(issue, number)` that exists; missing numbers are dropped.
    fn fetch_many_numbers(&self, numbers: &[i64]) -> Result<Vec<(IssueFile, i64)>> {
        const CHUNK: usize = 50;
        let mut out = Vec::with_capacity(numbers.len());
        for chunk in numbers.chunks(CHUNK) {
            for (node, number) in self.graphql_issues_by_number(chunk)? {
                let mut tf = self.to_issue_file(self.gh_issue_hydrating_labels(node)?);
                tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
                out.push((tf, number));
            }
        }
        Ok(out)
    }

    /// Resolve a shelbi id to a GitHub `number`: the process-local cache, then
    /// the published index's id→number map, then a label search (the fallback for
    /// an id the open index doesn't carry). A number learned from the index or
    /// search is remembered so the next resolution is free.
    fn resolve_number(&self, id: &str) -> Result<Option<i64>> {
        self.refuse_shared_id(id)?;
        if let Some(n) = self.cached_number(id) {
            return Ok(Some(n));
        }
        if let Some(n) = self.index_number(id) {
            self.remember_number(id, n);
            return Ok(Some(n));
        }
        // A recently-confirmed miss short-circuits the label search: an id the
        // index can't resolve and the search already came up empty for is
        // (practically) never going to resolve, so re-searching it on every pass
        // is pure GraphQL-point waste. The index check above still runs first, so
        // a genuinely new task the daemon has since indexed resolves immediately,
        // regardless of a stale miss entry.
        if self.recently_missing(id) {
            return Ok(None);
        }
        let n = self.search_number(id)?;
        match n {
            Some(n) => self.remember_number(id, n),
            None => self.remember_missing(id),
        }
        Ok(n)
    }

    /// The number for `id` from the process-local id→number cache, if known.
    fn cached_number(&self, id: &str) -> Option<i64> {
        id_number_cache()
            .lock()
            .ok()?
            .get(&(self.repo.clone(), id.to_string()))
            .copied()
    }

    /// The host-qualified board-index identity for this store's repository
    /// (`github.com/<owner>/<repo>`). A published index that does not carry a
    /// matching identity describes a different repository (a retargeted project)
    /// or a pre-identity shape, and must not resolve numbers or serve cached
    /// issues for this store.
    fn board_repo_identity(&self) -> String {
        crate::board_index::github_board_repo(&self.repo)
    }

    /// The login of the account `gh` is authenticated as — "the user" new issues
    /// are assigned to on create so the work Shelbi files stays Zen-eligible, and
    /// the same identity the Zen scan gates ownership on.
    ///
    /// Resolution is cheapest-first: the login the daemon already stamped onto the
    /// board index ([`crate::BoardIndex::viewer_login`], no API call), else a
    /// single live `gh api user` read for a fresh project whose index hasn't been
    /// published yet. `None` when neither resolves (an unauthenticated token, or
    /// offline); the caller then creates the issue unassigned rather than failing
    /// the create. Not on a per-heartbeat path — `add` is a manual/orchestrator
    /// create — so the one live read it may cost is acceptable.
    fn resolve_viewer_login(&self) -> Option<String> {
        if let Some(login) = crate::board_index::read_valid_board_index(
            &self.project,
            Some(&self.board_repo_identity()),
        )
        .and_then(|idx| idx.viewer_login)
        {
            if !login.is_empty() {
                return Some(login);
            }
        }
        let out = (self.gh)(&["api", "user", "--jq", ".login"]).ok()?;
        let login = out.trim().to_string();
        (!login.is_empty()).then_some(login)
    }

    /// The number for `id` from the published board index's id→number map, if the
    /// open index carries it **and** describes this store's repository. A
    /// mismatched or pre-identity index resolves nothing here, so `resolve_number`
    /// falls through to its label-search path rather than trusting another
    /// repository's map.
    fn index_number(&self, id: &str) -> Option<i64> {
        crate::board_index::read_valid_board_index(&self.project, Some(&self.board_repo_identity()))?
            .numbers
            .get(id)
            .copied()
    }

    /// Remember `id`→`number` in the process-local cache. A poisoned lock is a
    /// silent miss (the next resolution just re-reads the index or searches). Any
    /// prior negative-cache entry for the id is dropped: a positive resolution
    /// proves the id now resolves, so a stale "missing" verdict must not linger.
    fn remember_number(&self, id: &str, number: i64) {
        if let Ok(mut guard) = id_number_cache().lock() {
            guard.insert((self.repo.clone(), id.to_string()), number);
        }
        if let Ok(mut guard) = id_number_miss_cache().lock() {
            guard.remove(&(self.repo.clone(), id.to_string()));
        }
    }

    /// Whether `id` has a negative-cache entry (a confirmed empty label search)
    /// still inside [`ID_NUMBER_MISS_TTL_SECS`]. A poisoned lock reads as "not
    /// missing" so the search still runs — the cache only ever *saves* work, it
    /// never withholds a resolution.
    fn recently_missing(&self, id: &str) -> bool {
        id_number_miss_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(&(self.repo.clone(), id.to_string())).copied())
            .is_some_and(|at| read_now().saturating_sub(at) < ID_NUMBER_MISS_TTL_SECS)
    }

    /// Record that the label search resolved `id` to nothing, so a repeat
    /// resolution inside the TTL skips the search. A poisoned lock drops the note
    /// (the next resolution just searches again).
    fn remember_missing(&self, id: &str) {
        if let Ok(mut guard) = id_number_miss_cache().lock() {
            guard.insert((self.repo.clone(), id.to_string()), read_now());
        }
    }

    /// Drop `id`'s cached number after a fetch proved the mapping stale, so the
    /// search fallback re-resolves it authoritatively.
    fn forget_number(&self, id: &str) {
        if let Ok(mut guard) = id_number_cache().lock() {
            guard.remove(&(self.repo.clone(), id.to_string()));
        }
    }

    /// Cache the full issue for `number`, keyed by its `updatedAt`, **with no
    /// validator**. The publish path for a write's mutation response
    /// ([`GitHubStore::publish_write`]) and the aliased batch read
    /// ([`IssueStore::fetch_many`]) both come through here: neither carries the
    /// per-issue `ETag`, so storing `None` keeps the invariant that a validator
    /// only ever sits beside the exact body it came with. The next
    /// [`GitHubStore::fetch`] then pays one full `200` (no `If-None-Match`) and
    /// learns the validator from that response.
    fn cache_issue(&self, number: i64, tf: &IssueFile) {
        if let Ok(mut guard) = issue_cache().lock() {
            guard.insert(
                (self.repo.clone(), number),
                (tf.task.updated_at, tf.clone(), None),
            );
        }
    }

    /// Cache the full issue for `number` **together with the `ETag` validator
    /// that came with its body**. Only the `200` branch of [`GitHubStore::fetch`]
    /// calls this, so a stored validator always names the exact body beside it —
    /// the invariant a `304` (`If-None-Match: <validator>`) relies on to prove
    /// *that* body fresh.
    fn cache_issue_with_validator(&self, number: i64, tf: &IssueFile, validator: Option<String>) {
        if let Ok(mut guard) = issue_cache().lock() {
            guard.insert(
                (self.repo.clone(), number),
                (tf.task.updated_at, tf.clone(), validator),
            );
        }
    }

    /// The cached `(issue, validator)` for `number` in this store's repo, if any.
    /// [`GitHubStore::fetch`] reads it to decide whether to send `If-None-Match`
    /// and what to return on a `304`.
    fn cached_issue_entry(&self, number: i64) -> Option<(IssueFile, Option<String>)> {
        issue_cache_get(&self.repo, number).map(|(_, tf, validator)| (tf, validator))
    }

    /// Drop any cached full issue for `number` (a fetch found it gone).
    fn forget_issue(&self, number: i64) {
        if let Ok(mut guard) = issue_cache().lock() {
            guard.remove(&(self.repo.clone(), number));
        }
    }

    /// Write a freshly-read issue back into the published index so a move/edit we
    /// just read is visible to the sidebar on its next paint (§3 "reads also
    /// refresh that issue's entry in the index"). A terminal card is dropped from
    /// the open index; a non-terminal one is upserted with its number. A no-op
    /// when no index has been published yet.
    fn refresh_index_entry(&self, tf: &IssueFile, number: i64) {
        if is_terminal(&tf.task.column) {
            let _ = crate::board_index::remove_board_index_issue(&self.project, &tf.task.id);
        } else {
            let _ = crate::board_index::patch_board_index_issue_with_number(
                &self.project,
                tf,
                Some(number),
            );
        }
    }

    /// Publish a just-written issue into the two on-disk caches the render path
    /// reads — the daemon-owned `board-index.json` (the open board) and
    /// `done-history.json` (the terminal history) — so a mutation is visible on
    /// the next paint without waiting out a daemon tick (decision 9). The
    /// canonical copy comes from the mutation's own response, never a follow-up
    /// read, so a stale index can't reintroduce the pre-write copy. A terminal
    /// card is dropped from the open index and spliced to the top of the done
    /// page; a non-terminal one is upserted with its number and dropped from the
    /// done page. Best-effort: an absent index or page means the next daemon tick
    /// reconciles, and a failure here must never fail a mutation that already
    /// succeeded remotely.
    fn publish_write(&self, tf: &IssueFile, number: i64) {
        if is_terminal(&tf.task.column) {
            let _ = crate::board_index::remove_board_index_issue(&self.project, &tf.task.id);
            let _ = crate::done_history::patch_done_history_issue(&self.project, tf);
        } else {
            let _ = crate::board_index::patch_board_index_issue_with_number(
                &self.project,
                tf,
                Some(number),
            );
            let _ = crate::done_history::remove_done_history_issue(&self.project, &tf.task.id);
        }
        self.cache_issue(number, tf);
    }

    /// Re-fold the local assignment overlay onto this id's *existing* published
    /// index entry, in place — the publish for an `assigned_to`-only `set_fields`
    /// that sends no PATCH. The daemon's `refresh_board` folds the overlay onto
    /// every published entry, so `shelbi issue start`'s new owner would otherwise
    /// not show until the next tick. A no-op (and no backend request) when the
    /// index carries no entry for the id.
    fn publish_assignment_overlay(&self, id: &str) -> Result<()> {
        let Some(idx) = crate::board_index::read_board_index(&self.project) else {
            return Ok(());
        };
        let Some(entry) = idx.board.iter().find(|f| f.task.id == id) else {
            return Ok(());
        };
        let mut tf = entry.clone();
        tf.task.assigned_to = crate::get_task_assignment(&self.project, id)?;
        let _ = crate::board_index::patch_board_index_issue(&self.project, &tf);
        Ok(())
    }

    /// Fetch one issue node by number via the single-issue GraphQL query, or
    /// `None` when the number names no issue (deleted, or a pull request — GraphQL
    /// `issue(number:)` returns null for a PR).
    fn graphql_single_issue(&self, number: i64) -> Result<Option<GhIssueNode>> {
        let (owner, name) = self.owner_and_name()?;
        let query_arg = format!("query={SINGLE_ISSUE_QUERY}");
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        // `number` is an `Int!`, so pass it with `-F` (typed) rather than `-f`
        // (raw string), which would send `"5"` and fail the scalar coercion.
        let number_arg = format!("number={number}");
        let args: Vec<&str> = vec![
            "api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg, "-F",
            &number_arg,
        ];
        let out = (self.graphql)(&args)?;
        parse_single_issue_response(&out)
    }

    /// Fetch a chunk of issues in one aliased GraphQL request. Numbers are
    /// integers inlined into the query text (never user input), aliased `i0`,
    /// `i1`, … so one response carries them all. Returns each `(node, number)`
    /// that resolved to a real issue.
    fn graphql_issues_by_number(&self, numbers: &[i64]) -> Result<Vec<(GhIssueNode, i64)>> {
        if numbers.is_empty() {
            return Ok(Vec::new());
        }
        let (owner, name) = self.owner_and_name()?;
        let query = build_issues_by_number_query(numbers);
        let query_arg = format!("query={query}");
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        let args: Vec<&str> = vec![
            "api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg,
        ];
        let out = (self.graphql)(&args)?;
        parse_issues_by_number_response(&out, numbers)
    }

    /// Resolve an id to a number via GitHub's search API — the fallback for an id
    /// the open index doesn't carry (a done task, or one added since the last
    /// tick). One point: `search(query: "repo:o/r label:\"shelbi:id/<label>\"",
    /// type: ISSUE, first: 2)`, taking the first issue's number.
    fn search_number(&self, id: &str) -> Result<Option<i64>> {
        let q = format!("repo:{} label:\"{}\"", self.repo, id_label(id));
        let query_arg = format!("query={ID_SEARCH_QUERY}");
        let q_arg = format!("q={q}");
        let args: Vec<&str> = vec!["api", "graphql", "-f", &query_arg, "-f", &q_arg];
        let out = (self.graphql)(&args)?;
        match parse_search_number_response(&out)?.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(*only)),
            // Several issues have the label: the list says whose id it is.
            _ => Ok(self.labeled_issue(id)?.map(|gh| gh.number)),
        }
    }

    /// One page (50, newest-updated first) of the terminal `done`/`canceled`
    /// history via the `BoardClosed` query (`states: [CLOSED]`). `after` is the
    /// cursor from a prior page, or `None` for the first. Returns the page's
    /// issues, the cursor for the next page (`None` when this is the last), and
    /// the token budget — a single GraphQL request, never the six-page history
    /// sweep. Closed issues always map to a terminal column, so no PR/open filter
    /// is needed.
    fn graphql_closed_page(&self, after: Option<&str>, with_projects: bool) -> Result<GraphQlClosedPage> {
        let page = self.graphql_request(&board_closed_query(with_projects), after, None)?;
        let next_cursor = match (
            page.connection.page_info.has_next_page,
            page.connection.page_info.end_cursor,
        ) {
            (true, Some(cursor)) => Some(cursor),
            (false, _) => None,
            // A null cursor with `hasNextPage: true` is malformed — quietly
            // returning `None` here would stop the "load more" history a page
            // short. Fail the read (the same rule the board pagination applies).
            (true, None) => {
                return Err(Error::Other(format!(
                    "GitHub GraphQL closed-history read for {} reported another page \
                     (hasNextPage) but no endCursor to advance on",
                    self.repo
                )));
            }
        };
        let mut issues: Vec<GhIssue> = Vec::with_capacity(page.connection.nodes.len());
        for node in page.connection.nodes {
            issues.push(self.gh_issue_hydrating_labels(node)?);
        }
        Ok(GraphQlClosedPage {
            issues,
            next_cursor,
            remaining: page.rate_limit.as_ref().and_then(|r| r.remaining),
            reset: page
                .rate_limit
                .and_then(|r| r.reset_at)
                .map(|dt| dt.timestamp()),
        })
    }

    /// Live-read the comments on a GitHub issue by its number, oldest first.
    fn comments_for_number(&self, number: i64) -> Result<Vec<IssueComment>> {
        self.comments_for_number_since(number, None)
    }

    /// Like [`GitHubStore::comments_for_number`] but, when `since` is set, scopes
    /// the fetch to comments GitHub touched at/after that watermark (`since=`).
    /// The change-detection path passes the poll watermark so a quiescent issue
    /// transfers no comment bodies; `list_comments` passes `None` for the full
    /// history. `since=` filters on the comment's `updated_at`, so an edited
    /// pre-watermark comment can still come back — the caller keeps only those
    /// whose `created_at` is genuinely past the cursor.
    fn comments_for_number_since(
        &self,
        number: i64,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<IssueComment>> {
        let raw = self.raw_comments_for_number(number, since)?;
        // Map each raw comment to the public shape, which strips the hidden
        // shelbi marker (see [`GhComment::into_comment`]). This is the single
        // choke point both `list_comments` and the change-detection comment
        // scan pass through, so the marker never reaches a caller.
        let mut comments: Vec<IssueComment> = raw.into_iter().map(GhComment::into_comment).collect();
        // The API returns comments in creation order already; sort defensively
        // on the id so the ordering contract holds regardless.
        comments.sort_by_key(|c| c.created_at);
        Ok(comments)
    }

    /// Live-read a GitHub issue's comments as raw [`GhComment`]s (bodies still
    /// carrying any hidden shelbi marker), optionally scoped with `since=`. The
    /// unstripped bodies are what the create reconcile matches its marker
    /// against; [`GitHubStore::comments_for_number_since`] maps these through
    /// [`GhComment::into_comment`] for every rendering caller.
    fn raw_comments_for_number(
        &self,
        number: i64,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<GhComment>> {
        let path = format!("repos/{}/issues/{number}/comments", self.repo);
        let since_param = since.map(|w| format!("since={}", w.to_rfc3339()));
        // `--include` + pinned API version (see [`GitHubStore::api_issues`]); the
        // per-page header blocks are split off before `parse_jsonl`.
        let mut args: Vec<&str> = vec![
            "api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET", &path, "--paginate",
        ];
        args.extend_from_slice(&["-f", "per_page=100"]);
        if let Some(param) = since_param.as_deref() {
            args.push("-f");
            args.push(param);
        }
        args.extend_from_slice(&["--jq", ".[]"]);
        let out = (self.gh)(&args)?;
        parse_jsonl(&out)
    }

    /// One bounded reconcile read after a comment create whose outcome was
    /// unknown: read this issue's comments and return the one whose *raw* body
    /// still carries `marker`, if any. `None` means the create did not land (so
    /// the caller surfaces the unknown-outcome error); an `Err` bubbles up and is
    /// likewise treated as unsettled.
    fn find_raw_comment_with_marker(
        &self,
        number: i64,
        marker: &str,
    ) -> Result<Option<GhComment>> {
        let raw = self.raw_comments_for_number(number, None)?;
        Ok(raw
            .into_iter()
            .find(|c| c.body.as_deref().is_some_and(|b| b.contains(marker))))
    }

    // --- write helpers -------------------------------------------------------

    /// Run a mutating `gh api` call (`POST` / `PATCH` / `PUT`) with a set of
    /// `-f key=value` form fields, returning the raw response body. Repeated
    /// keys (e.g. `labels[]`) build an array, which is how GitHub expects label
    /// lists. Every value is passed as a distinct argv entry, so newlines and
    /// shell metacharacters in a title / body / comment are never interpreted.
    fn api_send(&self, method: &str, path: &str, fields: &[(&str, String)]) -> Result<String> {
        // Write reserve (plan §6): the single choke point for every REST mutation,
        // so a low REST budget refuses the write here — up front, naming the reset
        // time — instead of letting it fail on a 403 deep inside a transition. Only
        // an actual write is gated (this method is writes-only); the preliminary
        // reads a mutator makes ride the separate GraphQL budget.
        // Resolve the token once (gated inert under test) and reuse the key for
        // both the reserve check and the REST-budget recording, so a write shells
        // to the keychain at most once here.
        let key = self.budget_token_key();
        self.check_write_reserve(key.as_deref())?;
        // `--include` prepends the response's status line + headers so the REST
        // rate-limit budget (`x-ratelimit-*`) can be recorded; the body is split
        // back off before the caller parses it. See [`record_and_strip_rest`].
        let mut args: Vec<String> = vec![
            "api".into(),
            "--include".into(),
            "-H".into(),
            GH_REST_API_VERSION_HEADER.into(),
            "-X".into(),
            method.into(),
            path.into(),
        ];
        for (k, v) in fields {
            args.push("-f".into());
            args.push(format!("{k}={v}"));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = (self.gh)(&refs);
        // Every mutation attempt is logged hub-wide for the Phase 3 diagnostics,
        // tagged with its outcome so a failed write (a dead network spent nothing;
        // a 422 spent one) is distinguished from a spent request. Gated on
        // `key.is_some()` — the "governance active" signal — so it is inert under
        // test (where `budget_token_key` returns `None`) and never writes the
        // request log into a test's home.
        if key.is_some() {
            let outcome = match &result {
                Ok(_) => crate::gh_requests::Outcome::Ok,
                Err(e) => crate::gh_requests::Outcome::Err(crate::gh_retry::error_class(e)),
            };
            crate::gh_requests::record_request(crate::gh_budget::Budget::Rest, "write", outcome);
        }
        let out = result?;
        Ok(record_and_strip_rest(key.as_deref(), &out))
    }

    /// The token-file key for this store's project, resolved for the budget
    /// governor — or `None` when governance is inert. Inert under test by default
    /// (like the read-path park): keying the budget file would shell to the
    /// keychain on every write in every write-path test and read whichever
    /// `SHELBI_HOME` is mounted. A shipped build always resolves; a test opts in
    /// via [`set_test_park_side_effects`]. Also `None` when no token resolves
    /// (then the reserve fails open and no REST budget is recorded).
    fn budget_token_key(&self) -> Option<String> {
        if !read_park_side_effects_enabled() {
            return None;
        }
        resolve_github_token_by_name(&self.project)
            .ok()
            .map(|t| crate::gh_budget::token_key(t.expose()))
    }

    /// Refuse a mutation up front when the token's REST budget is below the
    /// configured reserve floor (plan §6). Returns the reset time in the error so
    /// the caller sees *when* it can write again, rather than a bare 403. Fails
    /// open: a `None` key (governance inert, or no token) or an unrecorded REST
    /// `remaining` lets the write proceed — the reserve narrows the failure
    /// window, it is not a hard gate.
    fn check_write_reserve(&self, key: Option<&str>) -> Result<()> {
        let Some(key) = key else {
            return Ok(());
        };
        let rest = crate::gh_budget::read_state(key)
            .tier(crate::gh_budget::Budget::Rest)
            .clone();
        let Some(remaining) = rest.remaining else {
            return Ok(());
        };
        let reserve = self.budget_config().rest_reserve() as i64;
        if remaining >= reserve {
            return Ok(());
        }
        let when = rest
            .reset_at
            .and_then(|r| DateTime::from_timestamp(r, 0))
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_else(|| "an unknown time".to_string());
        Err(Error::Other(format!(
            "shelbi: refusing to write to {}: only {remaining} GitHub REST requests remain \
             (reserve floor {reserve}); the limit resets at {when}. Not sending the request.",
            self.repo
        )))
    }

    /// The project's `issue_tracker.budget` thresholds, defaulting when the
    /// project can't be loaded (a test store, or a transient config read) — a
    /// missing config just means the shipped defaults.
    fn budget_config(&self) -> shelbi_core::BudgetConfig {
        crate::load_project(&self.project)
            .map(|p| p.issue_tracker.budget)
            .unwrap_or_default()
    }


    /// Open or close an issue, optionally recording a close `state_reason`
    /// (`completed` for `done`, `not_planned` for `canceled`).
    fn set_state(&self, number: i64, state: &str, reason: Option<&str>) -> Result<()> {
        let mut fields = vec![("state", state.to_string())];
        if let Some(r) = reason {
            fields.push(("state_reason", r.to_string()));
        }
        self.api_send(
            "PATCH",
            &format!("repos/{}/issues/{number}", self.repo),
            &fields,
        )?;
        Ok(())
    }

    /// Rewrite a single issue's stored priority integer inside its fenced
    /// metadata block, leaving the human prose (and every other metadata field)
    /// untouched. Reads the live body so a concurrent human prose edit is
    /// preserved.
    fn rewrite_priority(&self, id: &str, priority: u32) -> Result<()> {
        let Some(gh) = self.get_raw(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found in {}", self.repo)));
        };
        let (prose, mut meta) = gh.text_for_write(id)?;
        meta.priority = Some(priority);
        self.keep_rule_workflow(&gh, &mut meta);
        let after = self.patch_text(id, &gh, &self.text_fields(id, &gh, &prose, &meta)?)?;
        // The PATCH response carries the full updated issue, so the new priority
        // reads back from the metadata block. Publish it into the render-path
        // caches so the reorder shows before the next daemon tick. `set_priority`
        // renumbers a whole column, so one `prio` command can publish several
        // cards — intended.
        let mut tf = self.to_issue_file(after);
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        self.publish_write(&tf, gh.number);
        Ok(())
    }

    /// The PATCH fields that write `prose` and `meta` as `gh`'s text.
    ///
    /// Settings count only under a `shelbi:id/*` label, so the first ones
    /// written to an issue that goes by its number bring the label with them,
    /// `shelbi:id/<number>`: its id stays what it was. A block already in that
    /// text was not in use, so it is kept as text ([`retire_meta_blocks`]) and
    /// none of it carries over.
    fn text_fields(
        &self,
        id: &str,
        gh: &GhIssue,
        prose: &str,
        meta: &ShelbiMeta,
    ) -> Result<Vec<(&'static str, String)>> {
        if !gh.is_native() || meta_yaml(meta).is_none() {
            return Ok(vec![("body", build_body(prose, meta))]);
        }
        let prose = retire_meta_blocks(prose).map_err(|detail| malformed_meta(id, detail))?;
        let label = id_label(&gh.number.to_string());
        self.create_label(&label)?;
        let mut fields = vec![("body", build_body(&prose, meta))];
        let others = gh.labels.iter().filter(|l| !l.name.starts_with(ID_LABEL_PREFIX));
        fields.extend(others.map(|l| ("labels[]", l.name.clone())));
        fields.push(("labels[]", label));
        Ok(fields)
    }

    /// Send [`GitHubStore::text_fields`] (and any other field) to `gh` and
    /// return the issue as GitHub now has it. GitHub drops a label the account
    /// may not add without an error, and settings without one don't count, so
    /// that is a failed write.
    fn patch_text(&self, id: &str, gh: &GhIssue, fields: &[(&str, String)]) -> Result<GhIssue> {
        let out = self.api_send("PATCH", &format!("repos/{}/issues/{}", self.repo, gh.number), fields)?;
        let after: GhIssue = parse_json_object(&out)?;
        let sent = fields.iter().find(|(k, v)| *k == "labels[]" && v.starts_with(ID_LABEL_PREFIX));
        if let Some((_, label)) = sent.filter(|(_, label)| !after.labels.iter().any(|l| l.name == *label)) {
            return Err(Error::Other(format!(
                "GitHub didn't add the label `{label}` to issue `{id}` in {}, so its settings can't be \
                 kept there: the account needs permission to label issues",
                self.repo
            )));
        }
        Ok(after)
    }

    /// The full label set to ensure on first use: the caller's specific labels
    /// (id + the status being applied) plus the stock `shelbi:status/*` set, so
    /// a fresh repo lands every status label the board can move a card into.
    fn bootstrap_labels(&self, specific: &[String]) -> Vec<String> {
        let mut out: Vec<String> = specific.to_vec();
        for col in Column::core() {
            out.push(status_label_name(&col));
        }
        out
    }

    /// Ensure every named label exists in the repo, creating the missing ones.
    /// Idempotent: existing labels are left as-is (one list call snapshots the
    /// repo, and [`GitHubStore::create_label`] additionally swallows GitHub's
    /// "already_exists" so a label that raced into existence is not an error).
    fn ensure_labels(&self, names: &[String]) -> Result<()> {
        let existing = self.list_label_names()?;
        let mut seen: std::collections::HashSet<&str> =
            existing.iter().map(String::as_str).collect();
        for name in names {
            if seen.insert(name.as_str()) {
                self.create_label(name)?;
            }
        }
        Ok(())
    }

    /// Every label name defined in the repo.
    fn list_label_names(&self) -> Result<Vec<String>> {
        let path = format!("repos/{}/labels", self.repo);
        // `--include` + pinned API version (see [`GitHubStore::api_issues`]); the
        // per-page header blocks are split off before `parse_jsonl`.
        let args = [
            "api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET", &path, "--paginate",
            "--jq", ".[]",
        ];
        let out = (self.gh)(&args)?;
        let labels: Vec<GhLabel> = parse_jsonl(&out)?;
        Ok(labels.into_iter().map(|l| l.name).collect())
    }

    /// Create one repo label, tolerating a concurrent creation: GitHub answers a
    /// duplicate `POST /labels` with `422 already_exists`, which we treat as
    /// success so label bootstrap stays idempotent even against a stale list.
    fn create_label(&self, name: &str) -> Result<()> {
        let fields = vec![
            ("name", name.to_string()),
            ("color", label_color(name).to_string()),
            ("description", "Managed by shelbi".to_string()),
        ];
        match self.api_send("POST", &format!("repos/{}/labels", self.repo), &fields) {
            Ok(_) => Ok(()),
            Err(Error::Command { stderr, .. }) if stderr.contains("already_exists") => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Whether a `gh api` invocation mutates state, inferred from its `-X <method>`
/// argument: `POST` / `PATCH` / `PUT` / `DELETE` are writes, everything else
/// (`GET`, or an absent `-X`) is a read. Drives which retry policy wraps the
/// call in [`GitHubStore::new`].
fn is_mutating_gh(args: &[&str]) -> bool {
    args.iter()
        .position(|a| *a == "-X")
        .and_then(|i| args.get(i + 1))
        .map(|method| {
            matches!(
                method.to_ascii_uppercase().as_str(),
                "POST" | "PATCH" | "PUT" | "DELETE"
            )
        })
        .unwrap_or(false)
}

/// Whether a `gh api` invocation is one of the two *replay-unsafe* creates: a
/// `POST` to an issue-create endpoint (path ends `/issues`) or a comment-create
/// endpoint (path ends `/comments`). These are the only mutations GitHub can
/// commit without shelbi ever seeing the response, so a blind replay would risk
/// a duplicate — they route through the create policy in [`GitHubStore::new`],
/// which declines to replay an unknown outcome.
///
/// The method must be exactly `POST`: the idempotent label bootstrap is also a
/// `POST` but targets `.../labels` (excluded by the path suffix), and the comment
/// *read* path builds `.../issues/<n>/comments` with `-X GET` (excluded by the
/// method). The path is read as the argv token immediately after `-X <method>`
/// (every call site places it there), never a `-f key=value` field value, so a
/// title or body that happens to end in `/issues` can never trip it.
fn is_replay_unsafe_create(args: &[&str]) -> bool {
    let Some(i) = args.iter().position(|a| *a == "-X") else {
        return false;
    };
    let method_is_post = args
        .get(i + 1)
        .map(|m| m.eq_ignore_ascii_case("POST"))
        .unwrap_or(false);
    if !method_is_post {
        return false;
    }
    let Some(path) = args.get(i + 2) else {
        return false;
    };
    let path = path.trim_end_matches('/');
    path.ends_with("/issues") || path.ends_with("/comments")
}

/// Run the real `gh` CLI with resolved auth. The token is resolved through the
/// full chain (env → `gh` keychain → out-of-repo `tokens.yml`) and handed to
/// the child as `GH_TOKEN`; a failure to resolve surfaces the actionable
/// [`Error::MissingIssueTrackerAuth`]. A non-zero exit (network down, repo not
/// found, not authed) becomes an [`Error::Command`] — never a stale render.
fn run_gh(project: &str, args: &[&str]) -> Result<String> {
    let token = resolve_github_token_by_name(project)?;
    invalidate_token_on_401(project, run_gh_with_token(&token, args))
}

/// If a `gh` call came back a 401 (`Bad credentials`), the token shelbi is
/// holding was revoked or rotated. Drop it from the in-process cache so the next
/// resolution re-probes `gh` for the current one rather than replaying the dead
/// credential for the rest of the process's TTL. Returns `result` untouched.
fn invalidate_token_on_401<T>(project: &str, result: Result<T>) -> Result<T> {
    if let Err(Error::Command { status, stderr, .. }) = &result {
        let hay = format!("{status}\n{stderr}").to_ascii_lowercase();
        if hay.contains("http 401") || hay.contains("bad credentials") {
            crate::invalidate_cached_token(project);
        }
    }
    result
}

/// Wall-clock bound on a single `gh` child, spawn through exit. It covers a
/// whole `--paginate` run — that's one child issuing several sequential
/// requests, so the bound is the total for the paginated read, not per page (a
/// per-request timeout that reset each page would not have fired on the
/// 2026-09-15 wedge, which hung mid-request after the host slept). Chosen in
/// the 30–60s band: generous enough for a real multi-page board read against a
/// slow network, short enough that a wedged child can't park the daemon's
/// single board-refresh thread for minutes. It must be wall-clock (not CPU- or
/// activity-based): a sleep/wake cycle silently orphans an in-flight request,
/// and a timer that stopped counting while asleep would wake and keep waiting.
/// The bound is on the child only; the retry policy's own backoff is separate.
const GH_OP_DEADLINE: Duration = Duration::from_secs(45);

/// How often [`run_gh_with_deadline`] polls the child for exit — small enough
/// not to add noticeable latency, large enough not to spin the CPU.
const GH_DEADLINE_POLL: Duration = Duration::from_millis(15);

/// Run `gh` with an already-resolved token, under [`GH_OP_DEADLINE`]. Kept
/// separate from token *resolution* so the read-path park governor can resolve
/// the token once (to key its per-token budget file) and reuse it for the call,
/// so the write path can resolve once per operation and reuse it across retry
/// attempts, and so the free `/rate_limit` probe can shell out without going
/// back through the park check that would block it. The resolved token is handed
/// to the child as `GH_TOKEN`; a non-zero exit (network down, repo not found,
/// not authed) becomes an [`Error::Command`] — never a stale render.
fn run_gh_with_token(token: &SecretToken, args: &[&str]) -> Result<String> {
    run_gh_with_deadline(token, args, GH_OP_DEADLINE)
}

/// The captured result of one bounded `gh` child: its `stdout`, `stderr`, and
/// exit `status`. A non-zero `status` is *not* an error here — the caller
/// decides, because the single-issue conditional `GET` treats a `304`/`404`
/// (both non-zero exits) as a definitive success carried on stdout, while every
/// other call maps a non-zero exit to [`Error::Command`].
struct GhRawOutput {
    stdout: String,
    stderr: String,
    status: std::process::ExitStatus,
}

/// The bounded core of [`run_gh_with_token`], with the deadline injected so a
/// test can drive the timeout path with a few hundred milliseconds instead of
/// waiting out the shipped bound. Every `gh` child spawned by this crate goes
/// through here.
///
/// The child runs in its own process group with `stdin` nulled and both output
/// pipes drained on their own threads, so it can neither prompt (a `gh` that
/// decides to ask blocks on an inherited terminal otherwise) nor deadlock the
/// waiter on a full pipe buffer. On the deadline the whole process group is
/// SIGKILLed, so a grandchild doesn't go on running. Collecting the output is
/// bounded too ([`shelbi_core::child_output`]), for a holder of the pipes the
/// kill can't reach. This mirrors [`shelbi_ssh::run_with_deadline`];
/// `shelbi-state` deliberately does not depend on `shelbi-ssh`, so the pattern
/// is reproduced rather than shared.
///
/// `Err` only for a failure to *run* the child (spawn, wait, or the deadline);
/// a completed child — success or non-zero exit — comes back as `Ok` so the two
/// callers can diverge on how they treat a non-zero exit.
fn run_gh_raw(token: &SecretToken, args: &[&str], deadline: Duration) -> Result<GhRawOutput> {
    use shelbi_core::child_output::{Drain, GRACE};
    use std::process::Stdio;

    let cmd_str = || format!("gh {}", args.join(" "));

    let mut cmd = shelbi_core::gh_cli::command();
    cmd.args(args)
        .env("GH_TOKEN", token.expose())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Own process group so the deadline can SIGKILL the whole tree. See the
    // fn doc; `process_group(0)` makes the child a group leader (pgid == pid),
    // which the timeout signals as `-pid`. (Windows: its own process group,
    // whose tree the timeout terminates.)
    shelbi_core::platform::new_process_group(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::GhNotFound,
        _ => Error::Command {
            cmd: cmd_str(),
            status: "failed to spawn".to_string(),
            stderr: e.to_string(),
        },
    })?;

    let stdout_reader = Drain::spawn(child.stdout.take().expect("stdout was piped"));
    let stderr_reader = Drain::spawn(child.stderr.take().expect("stderr was piped"));

    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                return Err(Error::Command {
                    cmd: cmd_str(),
                    status: "wait failed".to_string(),
                    stderr: e.to_string(),
                });
            }
        }
        if start.elapsed() >= deadline {
            // Deadline blown. Kill the whole process group (best-effort — the
            // child may have exited in the gap), then reap so the long-lived hub
            // daemon doesn't accumulate zombies.
            // `child.id()` is the group leader.
            let _ = shelbi_core::platform::signal_group(
                child.id(),
                shelbi_core::platform::signal::SIGKILL,
            );
            let _ = child.kill();
            let _ = child.wait();
            // The kill normally closed the pipes, so the readers see EOF and
            // finish; a holder outside the group can't keep us here.
            let until = std::time::Instant::now() + GRACE;
            let _ = stdout_reader.finish(until);
            let partial = stderr_reader.finish(until);
            let partial = String::from_utf8_lossy(&partial);
            let partial = partial.trim();
            // Reuse `Error::Command` rather than adding an `Error` variant: the
            // bound is named in `status` (e.g. `timed out after 45s`) and the
            // pre-kill stderr rides along in `stderr`, so the failure isn't
            // blank. The `timed out` phrasing lands it in `gh_retry::classify`'s
            // transient bucket — the read policy gets one more attempt and then
            // fails fast, instead of the caller spinning on a wedge or parking.
            let stderr = if partial.is_empty() {
                format!("gh did not finish within {deadline:?}")
            } else {
                format!("gh did not finish within {deadline:?}; stderr before kill: {partial}")
            };
            return Err(Error::Command {
                cmd: cmd_str(),
                status: format!("timed out after {deadline:?}"),
                stderr,
            });
        }
        std::thread::sleep(GH_DEADLINE_POLL);
    };

    let until = std::time::Instant::now() + GRACE;
    let stdout = stdout_reader.finish(until);
    let stderr = stderr_reader.finish(until);
    Ok(GhRawOutput {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        status,
    })
}

/// Build the [`Error::Command`] for a completed-but-non-zero `gh` child, folding
/// the API's JSON error body (which `gh` prints to *stdout*, not stderr) into the
/// detail so an `external command failed` is self-diagnosing — and, with
/// `--include`, so [`crate::gh_retry::classify`] decides from the HTTP status
/// line rather than the human text.
fn gh_command_error(args: &[&str], out: &GhRawOutput) -> Error {
    Error::Command {
        cmd: format!("gh {}", args.join(" ")),
        status: out.status.to_string(),
        stderr: combine_gh_error_detail(&out.stderr, &out.stdout),
    }
}

/// The bounded core of [`run_gh_with_token`]: run `gh`, return its stdout on a
/// success and an [`Error::Command`] on a non-zero exit (or a run failure). Every
/// non-conditional `gh` child goes through here.
fn run_gh_with_deadline(token: &SecretToken, args: &[&str], deadline: Duration) -> Result<String> {
    let out = run_gh_raw(token, args, deadline)?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(gh_command_error(args, &out))
    }
}

/// Run the single-issue conditional `GET`, recognizing the two definitive
/// non-2xx answers it must not treat as failures. `gh` exits non-zero on any
/// non-2xx status, so a `304 Not Modified` (the conditional-GET hit) and a `404`
/// (no such issue) would otherwise become an [`Error::Command`] that the retry
/// policy and the park logic misread — a `304` in particular could be
/// misclassified as a rate limit when `x-ratelimit-remaining: 0` happens to be in
/// the `--include` headers. Recognize the `HTTP/… 304`/`404` status line on
/// stdout and return the raw response as a success, so [`GitHubStore::fetch`]
/// reads its status and `ETag` while the retry and park paths never see it. Every
/// other non-zero exit stays a real error. Scoped to this one request shape, so a
/// mutation is never told a `404` means success.
fn run_gh_conditional(token: &SecretToken, args: &[&str]) -> Result<String> {
    let out = run_gh_raw(token, args, GH_OP_DEADLINE)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    match http_status_code(&out.stdout) {
        Some(304) | Some(404) => Ok(out.stdout),
        _ => Err(gh_command_error(args, &out)),
    }
}

/// Run a read (`GET`) call under the per-token rate-limit park (plan Phase 0,
/// item 3) *and* the connection-level circuit breaker. Resolves the token, keys
/// the shared per-token budget file off a hash of it, and delegates to
/// [`governed_read`] on the REST tier — which strips the `--include` header
/// blocks off the body, records the token's REST budget from them, and (via
/// [`rest_read_caller`]) attributes the read in the request log.
fn park_aware_read(
    project: &str,
    read_policy: &crate::gh_retry::RetryPolicy,
    args: &[&str],
) -> Result<String> {
    let token = resolve_github_token_by_name(project)?;
    let key = crate::gh_budget::token_key(token.expose());
    // The single-issue conditional `GET` runs through [`run_gh_conditional`],
    // which recognizes a `304`/`404` status line on stdout and returns it as a
    // success *before* the non-zero exit becomes an [`Error::Command`] — so the
    // retry policy and the park logic never mistake a conditional-GET hit or a
    // "no such issue" for a failure. Every other REST read keeps the plain
    // [`run_gh_with_token`] mapping (a non-zero exit is a real failure there).
    // The two branches differ only in the run closure, so the surrounding park /
    // budget / attribution wiring is shared through [`governed_read`].
    let result = if is_issue_search(args) {
        // The issue search is metered on GitHub's separate search quota, so it
        // reads and parks the `search` tier. No token is handed over: a hintless
        // refusal must not probe (and record) the *core* reset for a search
        // limit; it parks on the search tier's recorded reset or the short
        // default instead.
        governed_read(
            project,
            &key,
            read_policy,
            crate::gh_budget::Budget::Search,
            args,
            &|a| run_gh_with_token(&token, a),
            None,
            read_park_side_effects_enabled().then_some("issue-search"),
        )
    } else if is_single_issue_get(args) {
        governed_read(
            project,
            &key,
            read_policy,
            crate::gh_budget::Budget::Rest,
            args,
            &|a| run_gh_conditional(&token, a),
            Some(&token),
            rest_read_caller(args),
        )
    } else {
        governed_read(
            project,
            &key,
            read_policy,
            crate::gh_budget::Budget::Rest,
            args,
            &|a| run_gh_with_token(&token, a),
            Some(&token),
            rest_read_caller(args),
        )
    };
    invalidate_token_on_401(project, result)
}

/// The request-log caller label for a REST `GET`, or `None` when governance is
/// inert (a test build that has not opted into park side effects — see
/// [`read_park_side_effects_enabled`]), so a test never appends to a real home's
/// request log. The single-issue conditional `GET`
/// (`repos/<owner>/<repo>/issues/<number>`) is `issue-fetch`, mirroring the
/// GraphQL [`graphql_caller`] label of the same name so the before/after
/// comparison is direct and — being exactly one HTTP request, never a
/// `--paginate` run — an *exact* per-request count (decision 13). Every other
/// REST read stays `rest-read`; those pass `--paginate`, so one `gh` invocation
/// can be several HTTP requests and one log line is a lower bound.
fn rest_read_caller(args: &[&str]) -> Option<&'static str> {
    if !read_park_side_effects_enabled() {
        return None;
    }
    if is_single_issue_get(args) {
        Some("issue-fetch")
    } else {
        Some("rest-read")
    }
}

/// Whether `args` is the board's issue search, `-X GET search/issues`: read on
/// the search budget rather than the core REST one.
fn is_issue_search(args: &[&str]) -> bool {
    args.windows(2).any(|w| w == ["-X", "GET"]) && args.contains(&SEARCH_ISSUES_PATH)
}

/// Whether `args` is the single-issue conditional `GET`:
/// `-X GET repos/<owner>/<repo>/issues/<number>` with no `--paginate` (so it is
/// exactly one HTTP response, and its header block is read whole rather than
/// through the multi-page splitter). Keyed off the request shape so both the
/// production runner and `governed_read` classify it identically.
fn is_single_issue_get(args: &[&str]) -> bool {
    let is_get = args.windows(2).any(|w| w == ["-X", "GET"]);
    if !is_get || args.contains(&"--paginate") {
        return false;
    }
    args.iter().any(|a| is_single_issue_path(a))
}

/// Whether `path` is `repos/<owner>/<repo>/issues/<number>` (a bare issue number,
/// no `/comments` or `/labels` sub-resource, no trailing segment).
fn is_single_issue_path(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').collect();
    segs.len() == 5
        && segs[0] == "repos"
        && !segs[1].is_empty()
        && !segs[2].is_empty()
        && segs[3] == "issues"
        && !segs[4].is_empty()
        && segs[4].bytes().all(|b| b.is_ascii_digit())
}

/// The HTTP status code from a `gh api --include` response's first status line
/// (`HTTP/2.0 304 Not Modified` → `304`), or `None` when the output carries no
/// `HTTP/…` line — a bare-JSON test fixture, which the single-issue read then
/// treats as a `200` body. This request sends no `--paginate`, so there is
/// exactly one status line.
fn http_status_code(raw: &str) -> Option<u16> {
    raw.lines()
        .find(|l| l.starts_with("HTTP/"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
}

/// Whether a raw `--include` response is a `304 Not Modified` — the signal that
/// records the request-log line with the non-spending `not-modified` outcome
/// rather than `ok`. Only a conditional `GET` ever produces a `304`, so this is
/// safe to consult for every governed read.
fn is_not_modified(raw: &str) -> bool {
    http_status_code(raw) == Some(304)
}

/// The `ETag` validator from a `gh api --include` response's header block, or
/// `None` when absent (a bare-JSON fixture, or a response GitHub sent without
/// one). Case-insensitive; stops at the blank line so a body that happens to
/// contain `etag:` can't be misread. Stored beside the exact body it came with,
/// then replayed as the next read's `If-None-Match`.
fn extract_response_etag(raw: &str) -> Option<String> {
    for line in raw.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("etag") {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// The shared governed-read core behind both [`park_aware_read`] (REST) and
/// [`graphql_governed_read`] (GraphQL), parameterized on the run closure and the
/// budget-file key so a test can drive the whole park lifecycle without a real
/// token or `gh` (see `with_governed_runner`). The flow:
///
/// 1. **Short-circuit** when reads are already parked — the network is down (the
///    shared unreachable breaker) or this budget's quota is exhausted — returning
///    the typed error **without spawning `gh`**. This is what turns a 900/min
///    storm into a handful of attempts per window.
/// 2. Otherwise run through the fail-fast read policy, then react
///    ([`on_read_result`]): a success clears the breaker (network is back) and,
///    for GraphQL, records the response's budget; a rate-limit failure parks the
///    budget tier; a connection failure parks the (escalating) unreachable
///    breaker. Each failure is attributed in the request log with its outcome
///    when `log_caller` is set.
#[allow(clippy::too_many_arguments)]
fn governed_read(
    project: &str,
    key: &str,
    read_policy: &crate::gh_retry::RetryPolicy,
    budget: crate::gh_budget::Budget,
    args: &[&str],
    run: &dyn Fn(&[&str]) -> Result<String>,
    token: Option<&SecretToken>,
    log_caller: Option<&str>,
) -> Result<String> {
    let now = read_now();
    if let Some(err) = read_park_short_circuit(project, key, budget, args, now) {
        return Err(err);
    }
    let result = read_policy.run(|| run(args));
    // Re-read the clock now the (retried, possibly slow-timing-out) call has
    // returned. The connection breaker anchors its window to *this* observation
    // time, not the pre-call `now`: a connect timeout that outlasts the 15s
    // starting window would otherwise write a `parked_until` already in the past,
    // parking nothing and sending the next caller straight back over the dead
    // network. The rate-limit branch still uses `now` (see `on_read_result`).
    let observed_now = read_now();
    on_read_result(
        project, key, budget, args, now, observed_now, &result, token, log_caller,
    );
    // A REST `GET` now carries `--include`, so the body arrives behind one HTTP
    // header block per page. GraphQL bodies are not `--include` and pass through
    // untouched; an injected runner answering bare JSON (no `HTTP/` prefix) is
    // untouched too.
    match result {
        Ok(raw) if budget != crate::gh_budget::Budget::Graphql => {
            if is_single_issue_get(args) {
                // The single-issue conditional `GET` returns the *raw* response
                // unstripped: `GitHubStore::fetch` reads the status line (`304`/
                // `404`/`200`) and the `ETag` itself, so the header block must
                // survive. Record the REST budget from it, but do not strip.
                record_rest_read_headers(key, &raw);
                Ok(raw)
            } else {
                // A list/comments/labels read: strip the per-page header blocks
                // and record the token's REST budget from the last one (the
                // lowest `remaining`) before the caller parses the JSONL.
                Ok(strip_and_record_rest_read(key, budget, &raw))
            }
        }
        other => other,
    }
}

/// Record the token's REST rate-limit budget from a single-issue conditional
/// `GET`'s raw `--include` response (its one header block, read from the top),
/// without stripping the body — the caller keeps the raw to read the status line
/// and `ETag`. Both a `200` and a `304` carry the `x-ratelimit-*` headers, so
/// both update the tier. Gated on the "governance active" opt-in (like the rest
/// of the read-path park writes) and on the `HTTP/` prefix, so a bare-JSON test
/// fixture records nothing.
fn record_rest_read_headers(key: &str, raw: &str) {
    if !raw.starts_with("HTTP/") {
        return;
    }
    if read_park_side_effects_enabled() {
        crate::gh_budget::record_rest_headers(
            key,
            &crate::gh_budget::parse_rate_limit_headers(raw),
        );
    }
}

/// Strip the per-page `HTTP/…` header blocks out of a REST `GET`'s
/// `--include`/`--paginate` response and record the token's REST rate-limit
/// budget from the **last** block (whose `x-ratelimit-remaining` is the lowest,
/// hence the most recent quota). The recording rides the same "governance
/// active" gate as the rest of the read-path park writes, so a test never
/// scribbles the budget into whichever `SHELBI_HOME` is mounted; the body
/// transform itself is unconditional so parsing always sees clean JSONL. A
/// response that does not begin with `HTTP/` (a bare-JSON test fixture) is
/// returned verbatim, the same escape hatch [`record_and_strip_rest`] keeps.
fn strip_and_record_rest_read(key: &str, budget: crate::gh_budget::Budget, raw: &str) -> String {
    let (body, last_header) = split_include_pages(raw);
    if let Some(header) = last_header {
        if read_park_side_effects_enabled() {
            let headers = crate::gh_budget::parse_rate_limit_headers(&header);
            crate::gh_budget::record(key, budget, headers.remaining, headers.reset_at);
        }
    }
    body
}

/// Split a `gh api --include --paginate` GET stream into `(body, last_header)`:
/// the concatenated JSONL body with every `HTTP/…` header block removed, and
/// the text of the last header block (for rate-limit parsing) when one was
/// present. `--paginate` emits one header block per page, each terminated by a
/// blank line, followed by that page's JSONL, with a blank line between pages:
///
/// ```text
/// HTTP/2.0 200 OK
/// x-ratelimit-remaining: 3999
///
/// {"n":11}
/// {"n":12}
///
/// HTTP/2.0 200 OK
/// x-ratelimit-remaining: 3998
///
/// {"n":13}
/// ```
///
/// A stream that does not start with `HTTP/` is returned verbatim with no
/// header captured, so an injected runner answering bare JSON is untouched.
/// Blank lines in the body are dropped, matching [`parse_jsonl`], which the
/// caller runs next.
fn split_include_pages(raw: &str) -> (String, Option<String>) {
    if !raw.starts_with("HTTP/") {
        return (raw.to_string(), None);
    }
    let mut body = String::new();
    let mut last_header = String::new();
    let mut cur_header = String::new();
    let mut in_header = false;
    for line in raw.lines() {
        if line.starts_with("HTTP/") {
            // A new page's header block begins.
            in_header = true;
            cur_header.clear();
            cur_header.push_str(line);
            cur_header.push('\n');
            continue;
        }
        if in_header {
            if line.trim().is_empty() {
                // The blank line terminates this page's header block.
                in_header = false;
                last_header = std::mem::take(&mut cur_header);
            } else {
                cur_header.push_str(line);
                cur_header.push('\n');
            }
            continue;
        }
        // Body (JSONL). Skip the blank line that separates pages.
        if line.trim().is_empty() {
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    // A header block that ran to EOF without a trailing blank line (unusual, but
    // don't lose its rate-limit numbers).
    if in_header && !cur_header.is_empty() {
        last_header = cur_header;
    }
    let last = (!last_header.is_empty()).then_some(last_header);
    (body, last)
}

/// The short-circuit decision shared by both read paths: an error to return
/// *without spawning `gh`* when reads are parked, or `None` to go live. The
/// unreachable breaker is checked first — a dead network parks *both* budgets, so
/// it dominates a per-tier quota park.
fn read_park_short_circuit(
    project: &str,
    key: &str,
    budget: crate::gh_budget::Budget,
    args: &[&str],
    now: i64,
) -> Option<Error> {
    if let Some(until) = crate::gh_budget::unreachable_parked_until(key, now) {
        return Some(unreachable_park_error(project, args, until));
    }
    crate::gh_budget::parked_until(key, budget, now)
        .map(|reset| rate_limited_park_error(project, args, reset))
}

/// React to a governed read's result: clear/park the breakers and record the
/// outcome. Split from [`governed_read`] so the bookkeeping is one place, and so
/// the test-build opt-in gate ([`read_park_side_effects_enabled`]) wraps every
/// shared-state park write in a single spot. Request-log attribution (when
/// `log_caller` is set) is *not* gated — it mirrors the historical unconditional
/// GraphQL recording, and is only reached from the production wrappers and the
/// governed test constructor, never a raced background refresh.
///
/// Two clocks: `now` was captured *before* the (retried) call and is the frame
/// the rate-limit branch interprets a server-supplied reset epoch against;
/// `observed_now` was re-read *after* the call returned and is when a connection
/// failure was actually observed. The unreachable breaker anchors its window to
/// `observed_now` so a slow connect timeout can't record a window that already
/// expired.
#[allow(clippy::too_many_arguments)]
fn on_read_result(
    project: &str,
    key: &str,
    budget: crate::gh_budget::Budget,
    _args: &[&str],
    now: i64,
    observed_now: i64,
    result: &Result<String>,
    token: Option<&SecretToken>,
    log_caller: Option<&str>,
) {
    match result {
        Ok(body) => {
            if let Some(caller) = log_caller {
                // A conditional `GET` that came back `304` reached GitHub and
                // proved the cached copy fresh but spent no primary quota — record
                // it as `not-modified`, neither spend (`ok`) nor a failed attempt.
                // Only a conditional `GET` ever produces a `304`, so this check is
                // inert for every other read.
                let outcome = if is_not_modified(body) {
                    crate::gh_requests::Outcome::NotModified
                } else {
                    crate::gh_requests::Outcome::Ok
                };
                // Attribute the GraphQL point cost (`rateLimit { cost }`) so the
                // doctor projects exhaustion from points, not request count; REST
                // spends one request per call, so it carries no `cost=`.
                if budget == crate::gh_budget::Budget::Graphql {
                    crate::gh_requests::record_request_with_cost(
                        budget,
                        caller,
                        outcome,
                        extract_graphql_cost(body),
                    );
                } else {
                    crate::gh_requests::record_request(budget, caller, outcome);
                }
            }
            // Fold the GraphQL response's `rateLimit` into the governor's tier.
            if budget == crate::gh_budget::Budget::Graphql {
                if let Some((remaining, reset)) = extract_graphql_rate_limit(body) {
                    crate::gh_budget::record(key, crate::gh_budget::Budget::Graphql, remaining, reset);
                }
            }
            // A live success proves the API is reachable again — clear the
            // connection breaker so the next outage escalates from the start,
            // and this tier's rate-limit backoff so the next misread limit
            // starts short again.
            if read_park_side_effects_enabled() {
                crate::gh_budget::clear_unreachable(key);
                crate::gh_budget::clear_read_backoff(key, budget);
            }
        }
        Err(e) => {
            if let Some(caller) = log_caller {
                crate::gh_requests::record_request(
                    budget,
                    caller,
                    crate::gh_requests::Outcome::Err(crate::gh_retry::error_class(e)),
                );
            }
            // `read_park_side_effects_enabled` is always true in a shipped build;
            // under test it gates the shared-state writes (the `/rate_limit` probe
            // and the home-keyed park files) off the opt-in.
            if !read_park_side_effects_enabled() {
                return;
            }
            if let Some(mut hit) = crate::gh_retry::rate_limit_hit(e) {
                // The reset epoch is server-supplied (or a probe/recorded value),
                // interpreted against the pre-call `now`, so this branch keeps
                // `now` — not the observation-time clock. A secondary limit that
                // names its `Retry-After` parks for that alone, so it skips the
                // `/rate_limit` probe the primary reset needs.
                // The refusing page's own reset (the last header block) wins.
                let header_reset = hit
                    .reset_at
                    .or_else(|| crate::gh_retry::rate_limit_reset_epoch(e, now));
                let needs_probe = header_reset.is_none()
                    && !(hit.kind == crate::gh_retry::RateLimitKind::Secondary
                        && hit.retry_after_secs.is_some());
                let probed = if needs_probe {
                    token.and_then(|t| probe_core_reset_and_record(t, key))
                } else {
                    None
                };
                if hit.remaining.is_none() {
                    hit.remaining = probed.and_then(|p| p.remaining);
                }
                let reset = header_reset
                    .or_else(|| probed.and_then(|p| p.reset))
                    .or_else(|| crate::gh_budget::recorded_reset_after(key, budget, now))
                    .unwrap_or(now + crate::gh_budget::DEFAULT_PARK_SECS);
                record_budget_park(project, key, budget, &hit, reset, now);
            } else if crate::gh_retry::is_connection_error(e) {
                // The network is down — park (escalating) so a dead network costs
                // a handful of attempts per window, not one per caller per tick.
                // Anchor the window to `observed_now` (the clock re-read after the
                // call returned), not the pre-call `now`: a connect timeout longer
                // than the 15s starting window would otherwise write a window that
                // already expired, parking nothing.
                record_read_unreachable(project, key, observed_now);
            }
        }
    }
}

/// Park `budget`'s tier after a rate-limited read (see
/// [`crate::gh_budget::plan_rate_limit_park`] for how the expiry is chosen) and,
/// iff this call transitioned the tier to parked, append the single `board
/// rate-limited` events.log line for the park, naming which limit tripped, the
/// remaining count the refusal reported, and how the expiry was chosen — so the
/// cause is diagnosable from events.log alone.
fn record_budget_park(
    project: &str,
    key: &str,
    budget: crate::gh_budget::Budget,
    hit: &crate::gh_retry::RateLimitHit,
    reset: i64,
    now: i64,
) {
    let Some(decision) = crate::gh_budget::park_rate_limited(key, budget, hit, reset, now) else {
        return;
    };
    let until = DateTime::from_timestamp(decision.until, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();
    // The search tier parks the board's issue search alone (the board itself
    // keeps reading), so it writes no `board rate-limited` line: the search
    // falls back to local results and says so in the search box.
    if budget != crate::gh_budget::Budget::Search {
        if let Err(ev) = crate::append_board_rate_limited_event(
            project,
            &until,
            hit.kind.as_str(),
            hit.remaining,
            decision.mode.as_str(),
        ) {
            tracing::warn!(project = %project, error = %ev, "append_board_rate_limited_event failed");
        }
    }
    let tier = crate::gh_requests::budget_tag(budget);
    tracing::warn!(
        project = %project,
        budget = tier,
        until = %until,
        limit = hit.kind.as_str(),
        remaining = ?hit.remaining,
        park = decision.mode.as_str(),
        "GitHub read rate-limited; parking board reads for this token",
    );
}

/// Park the token's reads after a connection-level failure (escalating window)
/// and, iff this call transitioned the breaker from clear to parked, append the
/// single `board unreachable` events.log line for the window. The network-down
/// sibling of [`record_budget_park`].
fn record_read_unreachable(project: &str, key: &str, now: i64) {
    if let Some(until_epoch) = crate::gh_budget::park_unreachable(key, now) {
        let until = DateTime::from_timestamp(until_epoch, 0)
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        if let Err(ev) = crate::append_board_unreachable_event(project, &until) {
            tracing::warn!(project = %project, error = %ev, "append_board_unreachable_event failed");
        }
        tracing::warn!(
            project = %project,
            until = %until,
            "GitHub API unreachable (connection failure); parking board reads until the window expires",
        );
    }
}

/// Run a GraphQL read (the board index and single-issue fetches) under the
/// per-token **GraphQL** budget park — the governor's read side (plan Phase 3
/// §6). Mirrors [`park_aware_read`] but on the `graphql` tier, which GitHub
/// prices on a budget separate from REST:
///
/// 1. Resolve the token once and key the shared per-token budget file off it.
/// 2. If the GraphQL budget is already parked (a prior 403/429 set its
///    `parked_until`), short-circuit with the typed rate-limit error **without
///    spawning `gh`** — so a genuinely exhausted GraphQL budget stops re-issuing
///    403s, and the daemon's governor holds the tick until the reset.
/// 3. Otherwise run through the fail-fast read retry policy. On success, record
///    the `rateLimit { remaining resetAt }` the response carried into the
///    `graphql` tier (the number the governor scales the tick from). On a
///    rate-limit failure, park the GraphQL budget until its reset — once, with a
///    single `board rate-limited` events.log line.
fn graphql_governed_read(
    project: &str,
    read_policy: &crate::gh_retry::RetryPolicy,
    args: &[&str],
) -> Result<String> {
    let token = resolve_github_token_by_name(project)?;
    let key = crate::gh_budget::token_key(token.expose());
    // Attributed in the request log (Phase 3 §6) with its outcome so `shelbi
    // doctor` can tell spent budget from a failed attempt (a dead network).
    invalidate_token_on_401(
        project,
        governed_read(
            project,
            &key,
            read_policy,
            crate::gh_budget::Budget::Graphql,
            args,
            &|a| run_gh_with_token(&token, a),
            None,
            Some(graphql_caller(args)),
        ),
    )
}

/// A GraphQL read on `project`'s token, for what isn't a board read (the diff
/// view's pull request). It's governed as every other GraphQL read is: a parked
/// budget or a dead network answers at once without spawning `gh`, a limit it
/// hits parks the budget for everyone, and it fails fast rather than waiting a
/// limit out. `args` are `gh`'s, from `api graphql`.
pub fn graphql_read(project: &str, args: &[&str]) -> Result<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(runner) = test_gh_runner_override() {
        return runner(args);
    }
    graphql_governed_read(project, &crate::gh_retry::RetryPolicy::reads(), args)
}

/// A GraphQL read that the caller runs itself, governed like every other one:
/// a parked budget or a dead network answers at once without running it, it is
/// recorded in the request log as `caller`, and a limit it hits parks the budget
/// for everyone. For the orchestrator's own `gh` calls, which run in the
/// project's checkout through the login shell rather than on a resolved token.
///
/// `gh_host` is the GitHub host it goes to, and `what` is the command as errors
/// name it, after `gh`. `run` returns the response body; if that asks for
/// `rateLimit { cost remaining resetAt }`, the cost is logged and the budget
/// recorded.
pub fn graphql_governed(
    project: &str,
    gh_host: &str,
    caller: &str,
    what: &str,
    run: &dyn Fn() -> Result<String>,
) -> Result<String> {
    invalidate_token_on_401(
        project,
        governed_read(
            project,
            &host_budget_key(project, gh_host),
            &crate::gh_retry::RetryPolicy::reads(),
            crate::gh_budget::Budget::Graphql,
            &[what],
            &|_| run(),
            None,
            Some(caller),
        ),
    )
}

/// When a failed [`graphql_governed`] call is worth making again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphqlRetry {
    /// Epoch seconds.
    pub at: i64,
    /// Whether GitHub's rate limit is what's in the way, and not the network.
    pub rate_limited: bool,
}

/// When to repeat a [`graphql_governed`] call that failed with `err`: when the
/// rate limit resets, or when the network is next tried. `None` when waiting
/// wouldn't help.
pub fn graphql_retry(project: &str, gh_host: &str, err: &Error) -> Option<GraphqlRetry> {
    let now = read_now();
    let key = host_budget_key(project, gh_host);
    if crate::gh_retry::is_rate_limit_error(err) {
        let at = crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Graphql, now)
            .or_else(|| crate::gh_retry::rate_limit_reset_epoch(err, now))
            .unwrap_or(now + crate::gh_budget::DEFAULT_PARK_SECS);
        Some(GraphqlRetry { at, rate_limited: true })
    } else if crate::gh_retry::is_connection_error(err) {
        let at = crate::gh_budget::unreachable_parked_until(&key, now)
            .unwrap_or(now + crate::gh_budget::UNREACHABLE_WINDOW_START_SECS);
        Some(GraphqlRetry { at, rate_limited: false })
    } else {
        None
    }
}

/// The budget file a `gh` call to `gh_host` shares. On github.com that is the
/// project token's, the one the board reads park. Another host (GitHub
/// Enterprise) has limits of its own, so it gets a file of its own, as does a
/// login no token can be read from. A test never reads the developer's token.
fn host_budget_key(project: &str, gh_host: &str) -> String {
    let under_test = cfg!(any(test, feature = "test-support"));
    if gh_host == "github.com" && !under_test {
        if let Ok(token) = resolve_github_token_by_name(project) {
            return crate::gh_budget::token_key(token.expose());
        }
    }
    crate::gh_budget::token_key(&format!("host:{gh_host}"))
}

/// A GraphQL mutation on `project`'s token. A parked budget refuses it up front,
/// naming why, instead of a 403 from `gh`. It runs under the create policy,
/// since most of these post something: a limit is waited out, and a connection
/// that dropped mid-send isn't replayed, as that could post it twice.
pub fn graphql_write(project: &str, args: &[&str]) -> Result<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(runner) = test_gh_runner_override() {
        return runner(args);
    }
    let token = resolve_github_token_by_name(project)?;
    let key = crate::gh_budget::token_key(token.expose());
    if let Some(err) = read_park_short_circuit(project, &key, crate::gh_budget::Budget::Graphql, args, read_now()) {
        return Err(err);
    }
    let policy = crate::gh_retry::RetryPolicy::creates();
    let result = invalidate_token_on_401(project, policy.run(|| run_gh_with_token(&token, args)));
    let outcome = match &result {
        Ok(_) => crate::gh_requests::Outcome::Ok,
        Err(e) => crate::gh_requests::Outcome::Err(crate::gh_retry::error_class(e)),
    };
    crate::gh_requests::record_request(crate::gh_budget::Budget::Graphql, "diff-pr-write", outcome);
    result
}

/// Why a `gh` call didn't answer, in words for a person: a rate limit with when
/// it lifts, no network, no login, or what GitHub said.
pub fn gh_failure_reason(err: &Error) -> String {
    if crate::gh_retry::is_rate_limit_error(err) {
        let reset = crate::gh_retry::rate_limit_reset_epoch(err, read_now())
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|at| at.with_timezone(&chrono::Local).format("%H:%M").to_string());
        return match reset {
            Some(at) => format!("GitHub's rate limit is spent until {at}"),
            None => "GitHub's rate limit is spent for now".to_string(),
        };
    }
    if crate::gh_retry::is_connection_error(err) {
        return "Can't reach GitHub".to_string();
    }
    match err {
        Error::MissingIssueTrackerAuth { .. } => "No GitHub login here: run gh auth login".to_string(),
        Error::GhNotFound => "Couldn't find gh, the GitHub CLI".to_string(),
        Error::Command { stderr, .. } => {
            let said = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("gh failed");
            said.strip_prefix("gh: ").unwrap_or(said).to_string()
        }
        other => other.to_string(),
    }
}

/// The caller label recorded for a GraphQL read, derived from the query name in
/// `args` (the `-f query=query <Name>(…)` form field). Lets `shelbi doctor` name
/// which reader is spending the GraphQL budget: the daemon's board-index refresh,
/// a single-issue fetch, the id→number search, or an on-demand done page. An
/// unrecognized (or absent) query falls back to a generic `graphql-read`.
fn graphql_caller(args: &[&str]) -> &'static str {
    let query = args
        .iter()
        .find_map(|a| a.strip_prefix("query="))
        .unwrap_or("");
    if query.contains("ShelbiDiffPr") {
        "diff-pr"
    } else if query.contains("BoardRules") {
        "board-rules"
    } else if query.contains("BoardIndex") {
        "board-refresh"
    } else if query.contains("ClosedPage") || query.contains("states: [CLOSED]") {
        "done-page"
    } else if query.contains("IdSearch") || query.contains("search(") {
        "id-search"
    } else if query.contains("IssuesByNumber") || query.contains("issue(") {
        "issue-fetch"
    } else {
        "graphql-read"
    }
}

/// Extract `data.rateLimit { remaining resetAt }` from any GraphQL response —
/// board page, single issue, search, or aliased batch, all of which request it.
/// Returns `(remaining, reset_epoch)`; best-effort `None` when the body isn't the
/// expected envelope (a `gh` error string, an `errors`-only response), which just
/// means this response updates no budget.
fn extract_graphql_rate_limit(body: &str) -> Option<(Option<i64>, Option<i64>)> {
    #[derive(Deserialize)]
    struct Env {
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(rename = "rateLimit")]
        rate_limit: Option<GhRateLimit>,
    }
    let env: Env = serde_json::from_str(body.trim()).ok()?;
    let rl = env.data?.rate_limit?;
    Some((
        rl.remaining.map(|r| r as i64),
        rl.reset_at.map(|dt| dt.timestamp()),
    ))
}

/// The point `cost` GitHub charged for a GraphQL response, from its
/// `data.rateLimit { cost }`. `None` when the body isn't the expected envelope or
/// the query didn't ask for `cost` (the board/single/search/batch queries do;
/// the narrower ones don't) — the request log then carries no `cost=` and the
/// doctor charges that request one point.
fn extract_graphql_cost(body: &str) -> Option<u64> {
    #[derive(Deserialize)]
    struct Env {
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(rename = "rateLimit")]
        rate_limit: Option<GhRateLimit>,
    }
    let env: Env = serde_json::from_str(body.trim()).ok()?;
    env.data?.rate_limit?.cost
}

/// The typed error a parked read returns instead of calling `gh`. Its `stderr`
/// carries the "rate limit" phrasing and the `x-ratelimit-reset` epoch so
/// [`crate::gh_retry::is_rate_limit_error`] classifies it as rate-limited and
/// [`crate::gh_retry::rate_limit_reset_epoch`] can recover the reset — keeping a
/// short-circuited read indistinguishable, to every downstream classifier, from
/// the live 403 it stands in for.
fn rate_limited_park_error(project: &str, args: &[&str], reset: i64) -> Error {
    Error::Command {
        cmd: format!("gh {}", args.join(" ")),
        status: "parked (rate limit)".to_string(),
        stderr: format!(
            "shelbi: board reads for project `{project}` are parked until the GitHub \
             API rate limit resets (x-ratelimit-reset: {reset}); not calling gh"
        ),
    }
}

/// The typed error a read parked by the connection breaker returns instead of
/// calling `gh`. Its `stderr` carries the "error connecting to" phrasing so
/// [`crate::gh_retry::is_connection_error`] classifies it exactly like the live
/// connection failure it stands in for — a short-circuited unreachable read is
/// indistinguishable, to every downstream classifier, from the real thing (and
/// so is never mistaken for spent budget or a rate limit).
fn unreachable_park_error(project: &str, args: &[&str], until: i64) -> Error {
    Error::Command {
        cmd: format!("gh {}", args.join(" ")),
        status: "parked (unreachable)".to_string(),
        stderr: format!(
            "shelbi: board reads for project `{project}` are parked because the GitHub \
             API is unreachable (error connecting to api.github.com); retrying after \
             {until}; not calling gh"
        ),
    }
}

/// Fetch the authoritative core-REST reset epoch via the free `/rate_limit`
/// endpoint (it never consumes quota and answers `200` even when the core budget
/// is exhausted), and opportunistically record the response's rate-limit headers
/// to the per-token budget file for the Phase 3 governor. Returns the core reset
/// and remaining from the JSON body — the values a bare, headerless 403 could
/// not carry.
fn probe_core_reset_and_record(token: &SecretToken, key: &str) -> Option<RateLimitProbeResource> {
    let out = run_gh_with_token(
        token,
        &["api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET", "rate_limit"],
    )
    .ok()?;
    // Best-effort budget snapshot from the header block (stops at the blank
    // line, so it never reads the body below).
    crate::gh_budget::record_rest_headers(key, &crate::gh_budget::parse_rate_limit_headers(&out));
    let body = http_response_body(&out);
    let probe: RateLimitProbe = serde_json::from_str(body).ok()?;
    Some(probe.resources.core)
}

/// Split the body off a `gh api --include` write response, recording the REST
/// rate-limit headers into the token's `rest` budget on the way (plan §6 — the
/// REST reserve reads what this records). A real `--include` response begins with
/// the HTTP status line (`HTTP/…`); a canned test body (or an unexpected shape)
/// does not, and is returned verbatim with no recording — so injected test
/// runners that answer with bare JSON are untouched. A `None` key (governance
/// inert) strips the body but records nothing.
fn record_and_strip_rest(key: Option<&str>, raw: &str) -> String {
    if !raw.starts_with("HTTP/") {
        return raw.to_string();
    }
    if let Some(key) = key {
        crate::gh_budget::record_rest_headers(
            key,
            &crate::gh_budget::parse_rate_limit_headers(raw),
        );
    }
    http_response_body(raw).to_string()
}

/// The body of a `gh api --include` response: everything after the first blank
/// line that separates the header block from the payload. Handles both CRLF and
/// LF separators; falls back to the whole string when no blank line is found
/// (e.g. `--include` was not honored), so a plain JSON body still parses.
fn http_response_body(raw: &str) -> &str {
    if let Some(idx) = raw.find("\r\n\r\n") {
        &raw[idx + 4..]
    } else if let Some(idx) = raw.find("\n\n") {
        &raw[idx + 2..]
    } else {
        raw
    }
}

/// Minimal shape of `GET /rate_limit` — only the core resource's reset, which is
/// all the park needs; other fields are ignored.
#[derive(Deserialize)]
struct RateLimitProbe {
    resources: RateLimitProbeResources,
}

#[derive(Deserialize)]
struct RateLimitProbeResources {
    core: RateLimitProbeResource,
}

#[derive(Deserialize)]
#[derive(Clone, Copy)]
struct RateLimitProbeResource {
    reset: Option<i64>,
    remaining: Option<i64>,
}

/// Merge a failed `gh` invocation's `stderr` and `stdout` into one diagnostic
/// string for [`Error::Command`]. `gh api` writes the terse status line to
/// stderr and the rich JSON error body (the field-level reason) to stdout, so
/// both halves matter; either may be empty. When both carry text they are
/// joined with a newline, stderr first (the summary), stdout second (the body).
fn combine_gh_error_detail(stderr: &str, stdout: &str) -> String {
    match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
        (false, false) => format!("{}\n{}", stderr.trim_end(), stdout.trim_end()),
        (true, false) => stdout.trim_end().to_string(),
        _ => stderr.to_string(),
    }
}

/// Parse a `--jq '.[]'` stream (one JSON object per line) into a vec, skipping
/// blank lines. A malformed line is a hard error — a partial read must never be
/// silently rendered as a truncated board.
fn parse_jsonl<T: for<'de> Deserialize<'de>>(text: &str) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out.push(
            serde_json::from_str(line)
                .map_err(|e| Error::Other(format!("gh returned unparseable JSON: {e}")))?,
        );
    }
    Ok(out)
}

/// The closed-history page size (`BoardClosed` reads `first: 50`).
const CLOSED_PAGE_SIZE: usize = 50;

/// With board rules, how many closed pages one history request reads at most
/// while looking for a full page of matches (plan §2.2): bounds the cost on a
/// repository with a long history and a narrow rule.
const RULED_CLOSED_PAGES: usize = 4;

// --- new issues under the board rules (`Plans/tracker-matching-rules.md` §3.2) ---

impl GitHubStore {
    /// The resolution a create plans with: the board read's, built without an
    /// API call from the last name check, the last scan (projects by title) and
    /// `viewer` for `me`.
    pub(crate) fn creation_resolution(&self, viewer: Option<&str>) -> shelbi_core::matching::Resolution {
        if self.rules.is_empty() {
            // No rules: nothing to resolve but the creator, and no cache to read.
            return crate::board_rules::github_resolution(&[], viewer, None, &[]);
        }
        let scan = crate::board_rules::read_tracker_scan(&self.project)
            .filter(|s| s.serves(&self.scan_identity(), false))
            .map(|s| s.issues)
            .unwrap_or_default();
        crate::board_rules::github_resolution(&self.rules, viewer, self.rules_check().as_ref(), &scan)
    }

    /// Plan a new issue in `column` under the rules, or refuse it with what is
    /// missing and how to fix it.
    fn plan_create(
        &self,
        ask: &crate::RuleAsk,
        column: &Column,
        viewer: Option<&str>,
    ) -> Result<(shelbi_core::matching::NewIssuePlan, shelbi_core::matching::Resolution)> {
        use shelbi_core::matching::{plan_new_issue, NewIssueAsk};
        let res = self.creation_resolution(viewer);
        let ask_ = NewIssueAsk { rule: ask.rule.as_deref(), picks: &ask.picks, status: column.as_str() };
        let plan = plan_new_issue(&self.rules, &res, shelbi_core::IssueTrackerBackend::Github, ask_)
            .map_err(|refusal| Error::Other(refusal.message(ask.style)))?;
        Ok((plan, res))
    }

    /// The number of the repository's milestone titled `title`
    /// (case-insensitive), open or closed.
    fn milestone_number(&self, title: &str) -> Result<i64> {
        #[derive(Deserialize)]
        struct Milestone {
            number: i64,
            #[serde(default)]
            title: String,
        }
        let path = format!("repos/{}/milestones", self.repo);
        let args: Vec<&str> = vec![
            "api", "--include", "-H", GH_REST_API_VERSION_HEADER, "-X", "GET", &path, "--paginate", "-f",
            "state=all", "-f", "per_page=100", "--jq", ".[]",
        ];
        let out = (self.gh)(&args)?;
        let milestones: Vec<Milestone> = parse_jsonl(&out)?;
        milestones
            .iter()
            .find(|m| m.title.trim().eq_ignore_ascii_case(title.trim()))
            .map(|m| m.number)
            .ok_or_else(|| {
                let known: Vec<&str> = milestones.iter().map(|m| m.title.as_str()).collect();
                Error::Other(if known.is_empty() {
                    format!("{} has no milestone named `{title}` (it has no milestones)", self.repo)
                } else {
                    format!("{} has no milestone named `{title}`; it has {}", self.repo, known.join(", "))
                })
            })
    }

    /// Add issue node `content` to the GitHub Project (v2) `name` names (its
    /// title or `owner/number`), answering the project as a fact.
    fn add_to_project(
        &self,
        name: &str,
        res: &shelbi_core::matching::Resolution,
        content: Option<&str>,
    ) -> Result<shelbi_core::matching::FactRef> {
        use crate::board_rules::github_id;
        let content = content.ok_or_else(|| Error::Other("GitHub didn't answer the new issue's node id".into()))?;
        let wanted = res
            .ids(Field::Project, name)
            .and_then(|ids| ids.first().cloned())
            .unwrap_or_else(|| github_id(name));
        const QUERY: &str = "query NewIssueProjects($owner: String!, $name: String!) {\n  repository(owner: $owner, name: $name) {\n    projectsV2(first: 100) { nodes { id number title owner { ... on Organization { login } ... on User { login } } } }\n  }\n}\n";
        let data = self.graphql_value(QUERY)?;
        let mut found: Option<(String, shelbi_core::matching::FactRef)> = None;
        for node in data["repository"]["projectsV2"]["nodes"].as_array().into_iter().flatten() {
            let project: GhProject = serde_json::from_value(node.clone()).unwrap_or_default();
            let fact = project.fact(&self.repo);
            if fact.id == wanted || github_id(&project.title) == wanted {
                if let Some(id) = node["id"].as_str() {
                    found = Some((id.to_string(), fact));
                    break;
                }
            }
        }
        let (project_id, fact) =
            found.ok_or_else(|| Error::Other(format!("{} can't see a project named `{name}`", self.repo)))?;
        const MUTATION: &str = "mutation AddToProject($project: ID!, $content: ID!) {\n  addProjectV2ItemById(input: { projectId: $project, contentId: $content }) { item { id } }\n}\n";
        let query_arg = format!("query={MUTATION}");
        let project_arg = format!("project={project_id}");
        let content_arg = format!("content={content}");
        let out = (self.gh)(&["api", "graphql", "-f", &query_arg, "-f", &project_arg, "-f", &content_arg])?;
        let value: serde_json::Value = serde_json::from_str(out.trim())
            .map_err(|e| Error::Other(format!("gh returned unparseable JSON: {e}")))?;
        if let Some(errors) = value.get("errors").filter(|e| !e.is_null()) {
            return Err(Error::Other(format!("GitHub GraphQL errors: {errors}")));
        }
        Ok(fact)
    }

    /// After a create under a rule: add it to the plan's projects, then
    /// evaluate the issue GitHub answered against the rules. On the board,
    /// say which rule holds it; not (GitHub dropped a label or an assignee the
    /// account may not set), the create stands and a warning says what didn't
    /// take and what to fix.
    #[allow(clippy::too_many_arguments)]
    fn check_created(
        &self,
        plan: &shelbi_core::matching::NewIssuePlan,
        res: &shelbi_core::matching::Resolution,
        mut facts: shelbi_core::matching::IssueFacts,
        column: &str,
        number: i64,
        node_id: Option<&str>,
        added: &mut crate::Added,
    ) {
        use crate::board_rules::github_id;
        use shelbi_core::matching::{evaluate, FactRef, Value};
        for name in plan.names(Field::Project) {
            match self.add_to_project(&name, res, node_id) {
                Ok(fact) => facts.projects.push(fact),
                Err(e) => added.warnings.push(format!("couldn't add #{number} to project {name}: {e}")),
            }
        }
        facts.status = Some(FactRef::new(github_id(column), column));
        let m = evaluate(&self.rules, &facts, res);
        if m.on_board {
            added.notes.extend(plan.note());
            return;
        }
        let has = |refs: &[FactRef], name: &str| refs.iter().any(|r| r.id == github_id(name) || r.name.eq_ignore_ascii_case(name));
        let missing: Vec<String> = plan
            .set
            .iter()
            .filter(|n| match (&n.field, &n.value) {
                (Field::Label, Value::Name(l)) => !has(&facts.labels, l),
                (Field::Assignee, Value::Name(u)) => !has(&facts.assignees, u),
                (Field::Assignee, Value::Me) => res.me.as_ref().is_some_and(|me| !has(&facts.assignees, me)),
                (Field::Milestone, Value::Name(t)) => !facts.milestone.as_ref().is_some_and(|m| has(std::slice::from_ref(m), t)),
                (Field::Type, Value::Name(t)) => !facts.issue_type.as_ref().is_some_and(|m| has(std::slice::from_ref(m), t)),
                (Field::Project, Value::Name(p)) => !has(&facts.projects, p),
                _ => false,
            })
            .map(shelbi_core::matching::Need::describe)
            .collect();
        let rule = plan.rule.as_deref().map(|r| format!("board rule \u{201c}{r}\u{201d}")).unwrap_or_else(|| "the board rules".into());
        added.warnings.push(if missing.is_empty() {
            format!("#{number} was created, but it doesn't match {rule}, so it won't show on the board.")
        } else {
            format!(
                "#{number} was created, but GitHub didn't keep {}, so it doesn't match {rule} and won't show on \
                 the board. Set {} on the issue in GitHub (an account without push access to {} can't set labels, \
                 assignees or milestones on a new issue).",
                missing.join(", "),
                if missing.len() == 1 { "it" } else { "them" },
                self.repo
            )
        });
    }
}

// --- board rules on the board read (`Plans/tracker-matching-rules.md` §2.2) ---

impl GitHubStore {
    /// The identity the scan cache is stamped with: the same
    /// `github.com/<owner>/<repo>` the board index carries.
    fn scan_identity(&self) -> String {
        crate::board_index::github_board_repo(&self.repo)
    }

    /// The last name check made for this repository, whatever rules it
    /// covered (a name it found missing is still worth knowing).
    fn rules_check(&self) -> Option<crate::board_rules::GithubRulesCache> {
        crate::board_rules::read_github_rules_cache(&self.project).filter(|c| {
            c.schema_version == crate::board_rules::GITHUB_RULES_SCHEMA_VERSION && c.repo == self.repo
        })
    }

    /// Whether board reads select GitHub Projects membership: only when a rule
    /// has a `project` condition and the token isn't known to lack
    /// `read:project` (which would fail the whole board query).
    fn select_projects(&self, check: Option<&crate::board_rules::GithubRulesCache>) -> bool {
        crate::board_rules::rules_use_projects(&self.rules) && !check.is_some_and(|c| c.projects_scope_missing)
    }

    /// The login the token is authenticated as, from the published index (the
    /// board read stamps it there), for `me` on a read that carried none.
    fn index_viewer_login(&self) -> Option<String> {
        crate::board_index::read_board_index(&self.project).and_then(|i| i.viewer_login)
    }

    /// The name check the rules need: the cached one when it covers the
    /// current rules (and, on a cold read, is younger than the TTL), else a
    /// fresh one, written back. `None`-free: a board whose rules name nothing
    /// never pays a request. A failed check is recorded with its error and
    /// retried after the TTL; it never fails the board read.
    fn ensure_rules_check(&self, cold: bool) -> Option<crate::board_rules::GithubRulesCache> {
        use crate::board_rules as br;
        let cached = self.rules_check();
        let names = shelbi_core::matching::rule_names(&self.rules);
        if names.is_empty() {
            return cached;
        }
        let now = Utc::now();
        if let Some(c) = &cached {
            if c.covers(&self.repo, &self.rules) && (!cold || c.is_fresh_for(&self.repo, &self.rules, now)) {
                return cached;
            }
        }
        let check = self.check_rule_names(now);
        if let Err(e) = br::write_github_rules_cache(&self.project, &check) {
            tracing::debug!(repo = %self.repo, error = %e, "failed to write github-rules.json");
        }
        Some(check)
    }

    /// The name check for this store's rules, for `shelbi tracker rules` and
    /// `shelbi config lint`: the cached one when it covers the rules and is
    /// younger than [`crate::board_rules::NAME_CHECK_TTL`], else a fresh one
    /// (one request, two when a rule names a project), written back for the
    /// daemon. `None` when the rules name nothing. A failed check comes back
    /// with its [`error`](crate::board_rules::GithubRulesCache::error) set.
    pub fn board_rules_check(&self) -> Option<crate::board_rules::GithubRulesCache> {
        self.ensure_rules_check(true)
    }

    /// The last name check for this repository, without asking GitHub, when
    /// it covers this store's rules (whatever its age).
    pub fn cached_board_rules_check(&self) -> Option<crate::board_rules::GithubRulesCache> {
        self.rules_check().filter(|c| c.covers(&self.repo, &self.rules))
    }

    /// Every open issue, for a rules preview (`shelbi tracker rules test`):
    /// the scan cache when it serves this store's rules and `fresh` is false
    /// (no request), else one cold board read (not saved: the rules may be a
    /// draft). With the viewer login `me` resolves to.
    pub fn rules_preview_rows(&self, fresh: bool) -> Result<crate::board_rules::PreviewRows> {
        use crate::board_rules as br;
        let check = self.rules_check();
        let mut with_projects = self.select_projects(check.as_ref());
        if !fresh {
            // A scan read through search holds only what the last search
            // returned: it previews only rules compiling to the same searches.
            let prior = br::read_tracker_scan(&self.project);
            let queries = self.search_plan(check.as_ref(), prior.as_ref()).ok().map(|p| p.queries());
            if let Some(scan) = prior.filter(|s| {
                s.serves(&self.scan_identity(), with_projects) && s.holds_results_of(queries.as_deref())
            }) {
                return Ok(br::PreviewRows { rows: scan.issues, viewer: self.index_viewer_login(), from_cache: true });
            }
        }
        let mut page = self.graphql_open_board(with_projects);
        if with_projects && page.as_ref().is_err_and(is_scope_error) {
            with_projects = false;
            page = self.graphql_open_board(with_projects);
        }
        let page = page?;
        let viewer = page.viewer_login.clone().or_else(|| self.index_viewer_login());
        let rows = page.issues.into_iter().filter(|gh| !gh.is_closed()).map(|gh| self.scan_row(gh)).collect();
        Ok(br::PreviewRows { rows, viewer, from_cache: false })
    }

    /// Ask GitHub which names the rules use exist (`Plans/tracker-matching-rules.md`
    /// §3.3): labels by `labels(query:)` (so the repository's thousands of
    /// `shelbi:id/*` labels are never paged), milestones, assignable users,
    /// authors by user search and issue types, in one request; projects in a
    /// second, only when a rule names one, which also tells whether the token
    /// can read projects at all.
    fn check_rule_names(&self, now: DateTime<Utc>) -> crate::board_rules::GithubRulesCache {
        use crate::board_rules as br;
        use shelbi_core::matching::Field;
        let mut cache = br::GithubRulesCache {
            schema_version: br::GITHUB_RULES_SCHEMA_VERSION,
            repo: self.repo.clone(),
            names: br::checked_names(&self.rules),
            checked_at: now.to_rfc3339(),
            ..br::GithubRulesCache::default()
        };
        let names = shelbi_core::matching::rule_names(&self.rules);
        let checked: Vec<(Field, String)> = names
            .iter()
            .filter(|(f, _)| matches!(f, Field::Label | Field::Assignee | Field::Author | Field::Milestone | Field::Type))
            .cloned()
            .collect();
        if !checked.is_empty() {
            match self.graphql_names_check(&checked) {
                Ok(missing) => cache.missing = missing,
                Err(e) => {
                    tracing::warn!(repo = %self.repo, error = %e, "couldn't check the names board rules use");
                    cache.error = Some(e.to_string());
                }
            }
        }
        if br::rules_use_projects(&self.rules) {
            match self.graphql_projects() {
                Ok(projects) => {
                    for (field, name) in names.iter().filter(|(f, _)| *f == Field::Project) {
                        let key = br::github_id(name);
                        if !key.contains('/') && !projects.contains_key(&key) {
                            cache.missing.push(br::MissingName { field: *field, name: key });
                        }
                    }
                    cache.projects = projects;
                }
                Err(e) if is_scope_error(&e) => cache.projects_scope_missing = true,
                Err(e) => {
                    tracing::warn!(repo = %self.repo, error = %e, "couldn't list the repository's projects");
                    cache.error.get_or_insert(e.to_string());
                }
            }
        }
        cache
    }

    /// One aliased GraphQL request answering whether each name exists. Returns
    /// the names that don't.
    fn graphql_names_check(
        &self,
        names: &[(shelbi_core::matching::Field, String)],
    ) -> Result<Vec<crate::board_rules::MissingName>> {
        use shelbi_core::matching::Field;
        let lit = |name: &str| serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into());
        let mut repo_parts = String::new();
        let mut root_parts = String::new();
        let mut wants_types = false;
        for (i, (field, name)) in names.iter().enumerate() {
            match field {
                Field::Label => repo_parts
                    .push_str(&format!("    n{i}: labels(query: {}, first: 20) {{ nodes {{ name }} }}\n", lit(name))),
                Field::Milestone => repo_parts.push_str(&format!(
                    "    n{i}: milestones(query: {}, first: 20, states: [OPEN, CLOSED]) {{ nodes {{ title }} }}\n",
                    lit(name)
                )),
                Field::Assignee => repo_parts.push_str(&format!(
                    "    n{i}: assignableUsers(query: {}, first: 20) {{ nodes {{ login }} }}\n",
                    lit(name)
                )),
                Field::Author => root_parts.push_str(&format!(
                    "  n{i}: search(query: {}, type: USER, first: 10) {{ nodes {{ ... on User {{ login }} ... on Organization {{ login }} }} }}\n",
                    lit(&format!("{name} in:login"))
                )),
                Field::Type => wants_types = true,
                _ => {}
            }
        }
        if wants_types {
            repo_parts.push_str("    issueTypes(first: 50) { nodes { name } }\n");
        }
        let query = format!(
            "query BoardRulesCheck($owner: String!, $name: String!) {{\n  rateLimit {{ cost remaining resetAt }}\n  repository(owner: $owner, name: $name) {{\n{repo_parts}  }}\n{root_parts}}}\n"
        );
        let data = self.graphql_value(&query)?;
        let repo = &data["repository"];
        let has = |nodes: &serde_json::Value, key: &str, name: &str| {
            nodes["nodes"].as_array().is_some_and(|ns| {
                ns.iter().any(|n| n[key].as_str().is_some_and(|v| v.eq_ignore_ascii_case(name.trim())))
            })
        };
        let mut missing = Vec::new();
        for (i, (field, name)) in names.iter().enumerate() {
            let alias = format!("n{i}");
            let found = match field {
                Field::Label => has(&repo[&alias], "name", name),
                Field::Milestone => has(&repo[&alias], "title", name),
                Field::Assignee => has(&repo[&alias], "login", name),
                Field::Author => has(&data[&alias], "login", name),
                Field::Type => has(&repo["issueTypes"], "name", name),
                _ => true,
            };
            if !found {
                missing.push(crate::board_rules::MissingName { field: *field, name: name.trim().to_lowercase() });
            }
        }
        Ok(missing)
    }

    /// The values Settings' rule builder lists (plan §4.2): the repository's
    /// labels (paged, at most [`CHOICE_LABEL_PAGES`] pages of 100; Shelbi's
    /// `shelbi:*` labels left out), assignable users, open milestones and
    /// issue types in one more request, and, with `projects`, the projects
    /// (v2) it can see (a scope error marks `projects_scope_missing`).
    pub fn rule_choices(&self, projects: bool) -> Result<crate::board_rules::GithubChoices> {
        let mut out = crate::board_rules::GithubChoices::default();
        let lit = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
        let mut after: Option<String> = None;
        for page in 0..CHOICE_LABEL_PAGES {
            let after_arg = after.as_deref().map(|c| format!(", after: {}", lit(c))).unwrap_or_default();
            let extra = if page == 0 {
                "    assignableUsers(first: 100) { nodes { login name } }\n    milestones(first: 100, states: [OPEN]) { nodes { title } }\n    issueTypes(first: 50) { nodes { name } }\n"
            } else {
                ""
            };
            let query = format!(
                "query BoardRulesChoices($owner: String!, $name: String!) {{\n  rateLimit {{ cost remaining resetAt }}\n  repository(owner: $owner, name: $name) {{\n    labels(first: 100{after_arg}, orderBy: {{ field: NAME, direction: ASC }}) {{ nodes {{ name color }} pageInfo {{ hasNextPage endCursor }} }}\n{extra}  }}\n}}\n"
            );
            let data = self.graphql_value(&query)?;
            let repo = &data["repository"];
            for n in repo["labels"]["nodes"].as_array().into_iter().flatten() {
                let name = n["name"].as_str().unwrap_or_default();
                if !name.is_empty() && !name.to_ascii_lowercase().starts_with("shelbi:") {
                    out.labels.push((name.to_string(), n["color"].as_str().unwrap_or_default().to_string()));
                }
            }
            if page == 0 {
                for n in repo["assignableUsers"]["nodes"].as_array().into_iter().flatten() {
                    if let Some(login) = n["login"].as_str() {
                        out.users.push((login.to_string(), n["name"].as_str().unwrap_or_default().to_string()));
                    }
                }
                for n in repo["milestones"]["nodes"].as_array().into_iter().flatten() {
                    out.milestones.extend(n["title"].as_str().map(str::to_string));
                }
                // Issue types exist on organization repositories only; a
                // user's repository answers null.
                for n in repo["issueTypes"]["nodes"].as_array().into_iter().flatten() {
                    out.types.extend(n["name"].as_str().map(str::to_string));
                }
            }
            let info = &repo["labels"]["pageInfo"];
            if !info["hasNextPage"].as_bool().unwrap_or(false) {
                break;
            }
            after = info["endCursor"].as_str().map(str::to_string);
            if after.is_none() {
                break;
            }
        }
        if projects {
            match self.graphql_projects_titles() {
                Ok(titles) => out.projects = titles,
                Err(e) if is_scope_error(&e) => out.projects_scope_missing = true,
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// The repository's projects (v2) titles.
    fn graphql_projects_titles(&self) -> Result<Vec<String>> {
        const QUERY: &str = "query BoardRulesProjects($owner: String!, $name: String!) {\n  rateLimit { cost remaining resetAt }\n  repository(owner: $owner, name: $name) {\n    projectsV2(first: 100) { nodes { number title owner { ... on Organization { login } ... on User { login } } } }\n  }\n}\n";
        let data = self.graphql_value(QUERY)?;
        Ok(data["repository"]["projectsV2"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["title"].as_str().map(str::to_string))
            .collect())
    }

    /// The repository's projects (v2): lowercased title and `owner/number` to
    /// the `owner/number` id. Fails with a scope error when the token lacks
    /// `read:project`.
    fn graphql_projects(&self) -> Result<std::collections::BTreeMap<String, Vec<String>>> {
        const QUERY: &str = "query BoardRulesProjects($owner: String!, $name: String!) {\n  rateLimit { cost remaining resetAt }\n  repository(owner: $owner, name: $name) {\n    projectsV2(first: 100) { nodes { number title owner { ... on Organization { login } ... on User { login } } } }\n  }\n}\n";
        let data = self.graphql_value(QUERY)?;
        let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for node in data["repository"]["projectsV2"]["nodes"].as_array().into_iter().flatten() {
            let project: GhProject = serde_json::from_value(node.clone()).unwrap_or_default();
            let fact = project.fact(&self.repo);
            for key in [crate::board_rules::github_id(&project.title), fact.id.clone()] {
                let ids = out.entry(key).or_default();
                if !ids.contains(&fact.id) {
                    ids.push(fact.id.clone());
                }
            }
        }
        Ok(out)
    }

    /// Run a repository-scoped GraphQL query and return its `data`.
    fn graphql_value(&self, query: &str) -> Result<serde_json::Value> {
        let (owner, name) = self.owner_and_name()?;
        let query_arg = format!("query={query}");
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        let args: Vec<&str> = vec!["api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg];
        let out = (self.graphql)(&args)?;
        let value: serde_json::Value = serde_json::from_str(out.trim())
            .map_err(|e| Error::Other(format!("gh returned unparseable JSON: {e}")))?;
        if let Some(errors) = value.get("errors").filter(|e| !e.is_null()) {
            return Err(Error::Other(format!("GitHub GraphQL errors: {errors}")));
        }
        Ok(value["data"].clone())
    }

    /// The scan row for one issue: the card, its number, and its facts (the
    /// status once the column is mapped).
    fn scan_row(&self, gh: GhIssue) -> crate::board_rules::ScanRow {
        let number = gh.number;
        let mut facts = gh.rule_facts(&self.repo);
        let entering = !gh.is_closed() && gh.status_label().is_none();
        let issue = self.unruled_issue_file(gh);
        // An issue that closes leaves the index, and its number with it. The
        // process that read the board keeps the number, so a later `get` (the
        // poller confirming a closed issue before it ends a session) is one
        // request rather than a search and then a read.
        self.remember_number(&issue.task.id, number);
        let status = issue.task.column.to_string();
        facts.status = Some(shelbi_core::matching::FactRef::new(crate::board_rules::github_id(&status), status));
        crate::board_rules::ScanRow { issue, number, facts, entering }
    }

    /// The REST list in `state` as scan rows (no project membership: REST
    /// doesn't carry it).
    fn rest_scan_rows(&self, state: &str) -> Result<Vec<crate::board_rules::ScanRow>> {
        let path = format!("repos/{}/issues", self.repo);
        let state_arg = format!("state={state}");
        let issues = self.api_issues(&path, &["-f", &state_arg, "-f", "per_page=100"])?;
        let unread = if crate::board_rules::rules_use_projects(&self.rules) {
            vec![shelbi_core::matching::Field::Project]
        } else {
            Vec::new()
        };
        Ok(issues
            .into_iter()
            .filter(|gh| !gh.is_pull_request())
            .map(|gh| {
                let mut row = self.scan_row(gh);
                row.facts.unread = unread.clone();
                row
            })
            .collect())
    }

    /// The rows the rules put on the board (no holding: history and other
    /// one-off reads).
    fn matching_rows(
        &self,
        rows: Vec<crate::board_rules::ScanRow>,
        viewer: Option<&str>,
        check: Option<&crate::board_rules::GithubRulesCache>,
    ) -> Vec<crate::board_rules::ScanRow> {
        let res = crate::board_rules::github_resolution(&self.rules, viewer, check, &rows);
        rows.into_iter()
            .filter_map(|mut r| {
                let result = shelbi_core::matching::evaluate(&self.rules, &r.facts, &res);
                crate::board_rules::settle(&self.project, &mut r, &result.attrs);
                result.on_board.then_some(r)
            })
            .collect()
    }

    /// Fold the assignment overlay onto scanned rows, apply the rules, and
    /// return the board read (budget, reopens and viewer left for the caller).
    fn evaluate_scan(
        &self,
        rows: Vec<crate::board_rules::ScanRow>,
        viewer: Option<&str>,
        check: Option<&crate::board_rules::GithubRulesCache>,
        previous: &[IssueFile],
    ) -> Result<BoardRead> {
        let assignments = crate::task_assignments(&self.project)?;
        let res = crate::board_rules::github_resolution(&self.rules, viewer, check, &rows);
        // An id two open issues have names neither: both stay off the board,
        // and the index says which they are.
        let shared = crate::board_rules::shared_ids(rows.iter().map(|r| (r.issue.task.id.as_str(), r.number)));
        let rows = rows
            .into_iter()
            .filter(|r| !shared.contains_key(&r.issue.task.id))
            .map(|mut r| {
                r.issue = fold_assignment(r.issue, &assignments);
                r
            })
            .collect();
        let mut out = crate::board_rules::apply_rules(&self.project, &self.rules, &res, rows, previous);
        out.rules.shared_ids = shared;
        let mut board = out.board;
        sort_board(&mut board);
        Ok(BoardRead {
            board,
            numbers: out.numbers,
            remaining: None,
            reset: None,
            rest_fallback: false,
            reopened: Vec::new(),
            viewer_login: None,
            rules: Some(out.rules),
        })
    }

    /// Persist the scan cache; a failed write only costs the next tick a cold
    /// read, so it is logged, not propagated.
    fn save_scan(&self, scan: &crate::board_rules::TrackerScan) {
        if let Err(e) = crate::board_rules::write_tracker_scan(&self.project, scan) {
            tracing::warn!(repo = %self.repo, error = %e, "failed to write tracker-scan.json");
        }
    }

    /// The search plan the board rules compile to on this repository
    /// ([`crate::github_search::plan`]), or why they can't be searched.
    /// Projects resolve as the board resolves them (the name check, and the
    /// titles `prior`, the last scan, has seen). `@me` in a search is the
    /// token's account, the login the board read reports as `viewer`, so `me`
    /// compiles whatever login the index last recorded.
    fn search_plan(
        &self,
        check: Option<&crate::board_rules::GithubRulesCache>,
        prior: Option<&crate::board_rules::TrackerScan>,
    ) -> std::result::Result<crate::github_search::SearchPlan, crate::github_search::NoPushdown> {
        let rows = prior.map(|s| s.issues.as_slice()).unwrap_or(&[]);
        let res = crate::board_rules::github_resolution(&self.rules, Some("@me"), check, rows);
        crate::github_search::plan(&self.repo, &self.rules, &res)
    }

    /// The GraphQL board read: the delta since `since`, or a cold read
    /// (`Plans/tracker-matching-rules.md` §2.2). A cold read scans every open
    /// issue unless the repository has more than
    /// [`SEARCH_THRESHOLD`](crate::github_search::SEARCH_THRESHOLD) open issues
    /// and the rules compile to a search (`plan`), in which case it searches
    /// for the rules' issues instead. The first page of a scan counts the open
    /// issues, so a repository that has grown past the threshold switches after
    /// one page; one the last read searched (`prefer_search`) searches straight
    /// away, and the search counts the open issues too, so one that has shrunk
    /// back under the threshold switches back to the scan.
    fn board_page(
        &self,
        since: Option<DateTime<Utc>>,
        with_projects: bool,
        plan: Option<&crate::github_search::SearchPlan>,
        prefer_search: bool,
    ) -> Result<GraphQlBoardPage> {
        use crate::board_rules::StrategyRead;
        use crate::github_search::SEARCH_THRESHOLD;
        if let Some(since) = since {
            return self.graphql_board_delta(since, with_projects);
        }
        let Some(plan) = plan else {
            let mut page = self.graphql_open_board(with_projects)?;
            page.strategy = StrategyRead { open_count: page.total_count, ..StrategyRead::default() };
            return Ok(page);
        };
        if prefer_search {
            let page = self.graphql_search_board(plan, with_projects)?;
            if page.total_count.is_none_or(|n| n > SEARCH_THRESHOLD) {
                return Ok(page);
            }
        }
        let mut page = self.graphql_paginate(&board_index_query(with_projects), None, Some(SEARCH_THRESHOLD))?;
        if page.stopped {
            return self.graphql_search_board(plan, with_projects);
        }
        page.strategy = StrategyRead { open_count: page.total_count, ..StrategyRead::default() };
        Ok(page)
    }

    /// One `BoardSearch` page: search `q` from `after`.
    fn search_request(&self, q: &str, after: Option<&str>, with_projects: bool) -> Result<SearchResponsePage> {
        let (owner, name) = self.owner_and_name()?;
        let query_arg = format!("query={}", board_search_query(with_projects));
        let owner_arg = format!("owner={owner}");
        let name_arg = format!("name={name}");
        let q_arg = format!("q={q}");
        let mut args: Vec<&str> =
            vec!["api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg, "-f", &q_arg];
        let after_arg = after.map(|c| format!("after={c}"));
        if let Some(arg) = after_arg.as_deref() {
            args.push("-f");
            args.push(arg);
        }
        let out = (self.graphql)(&args)?;
        parse_search_response(&out)
    }

    /// The search read (plan D12): run every search in `plan`, page each to
    /// GitHub's result cap, and union the results, dropping an issue a second
    /// search returns again (a split plan's rules overlap). The issue number
    /// is the de-duplication key: unique in the repository, as the node id
    /// is, and already on every node. A search that matched more than the cap
    /// is recorded so the board shows the banner.
    fn graphql_search_board(
        &self,
        plan: &crate::github_search::SearchPlan,
        with_projects: bool,
    ) -> Result<GraphQlBoardPage> {
        use crate::board_rules::{CappedSearch, Strategy, StrategyRead};
        use crate::github_search::SEARCH_CAP;
        let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let mut issues: Vec<GhIssue> = Vec::new();
        let mut budget: Option<GhRateLimit> = None;
        let mut viewer_login: Option<String> = None;
        let mut open_count: Option<u64> = None;
        let mut capped: Vec<CappedSearch> = Vec::new();
        for search in plan.searches() {
            let mut after: Option<String> = None;
            let mut fetched: u64 = 0;
            loop {
                let page = self.search_request(&search.query, after.as_deref(), with_projects)?;
                if page.rate_limit.is_some() {
                    budget = page.rate_limit;
                }
                if viewer_login.is_none() {
                    viewer_login = page.viewer_login;
                }
                if open_count.is_none() {
                    open_count = page.open_count;
                }
                if after.is_none() && page.issue_count > SEARCH_CAP {
                    capped.push(CappedSearch { rule: search.rule.clone(), matches: page.issue_count });
                }
                for node in page.nodes {
                    fetched += 1;
                    if seen.insert(node.number) {
                        issues.push(self.gh_issue_hydrating_labels(node)?);
                    }
                }
                match (page.page_info.has_next_page, page.page_info.end_cursor) {
                    (true, Some(cursor)) if fetched < SEARCH_CAP => after = Some(cursor),
                    (true, None) => {
                        return Err(Error::Other(format!(
                            "GitHub search for {} reported another page (hasNextPage) but no endCursor \
                             to advance on; refusing to publish a partial board",
                            self.repo
                        )));
                    }
                    _ => break,
                }
            }
        }
        Ok(GraphQlBoardPage {
            issues,
            remaining: budget.as_ref().and_then(|r| r.remaining),
            reset: budget.and_then(|r| r.reset_at).map(|dt| dt.timestamp()),
            viewer_login,
            total_count: open_count,
            stopped: false,
            strategy: StrategyRead {
                strategy: Strategy::Search,
                open_count,
                searches: plan.searches().len(),
                capped,
            },
            queries: plan.queries(),
        })
    }

    /// Issues read by number with the board node's fields, in one aliased
    /// request per 50 (`BoardIssues`). A number that names nothing (deleted,
    /// transferred) is skipped.
    fn graphql_board_issues(&self, numbers: &[i64], with_projects: bool) -> Result<Vec<GhIssue>> {
        let (owner, name) = self.owner_and_name()?;
        let mut out = Vec::new();
        for chunk in numbers.chunks(50) {
            let query_arg = format!("query={}", board_issues_query(chunk, with_projects));
            let owner_arg = format!("owner={owner}");
            let name_arg = format!("name={name}");
            let args: Vec<&str> = vec!["api", "graphql", "-f", &query_arg, "-f", &owner_arg, "-f", &name_arg];
            let text = (self.graphql)(&args)?;
            let value: serde_json::Value = serde_json::from_str(text.trim())
                .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
            let errors: Vec<serde_json::Value> = value["errors"].as_array().cloned().unwrap_or_default();
            if errors.iter().any(|e| e["type"].as_str() != Some("NOT_FOUND")) {
                return Err(Error::Other(format!(
                    "GitHub GraphQL returned errors on the board issue read: {}",
                    summarize_graphql_errors(&errors)
                )));
            }
            for k in 0..chunk.len() {
                let node = &value["data"]["repository"][format!("i{k}")];
                if node.is_null() {
                    continue;
                }
                let node: GhIssueNode = serde_json::from_value(node.clone())
                    .map_err(|e| Error::Other(format!("gh graphql returned an issue Shelbi can't read: {e}")))?;
                out.push(self.gh_issue_hydrating_labels(node)?);
            }
        }
        Ok(out)
    }

    /// A search cold read returns only what the rules match now, so an issue
    /// that stopped matching while work is under way would silently leave the
    /// board instead of being held (U4). Read those back by number: every
    /// issue on the previous board that work has started on and the search
    /// didn't return. Usually none, so usually no request.
    fn add_held_candidates(&self, page: &mut GraphQlBoardPage, previous: &[IssueFile], with_projects: bool) -> Result<()> {
        let have: std::collections::HashSet<i64> = page.issues.iter().map(|g| g.number).collect();
        let started = crate::board_rules::work_started_ids(&self.project, previous);
        let numbers: Vec<i64> = previous
            .iter()
            .filter(|tf| started.contains(&tf.task.id))
            .filter_map(|tf| tf.home.identifier()?.strip_prefix('#')?.parse::<i64>().ok())
            .filter(|n| !have.contains(n))
            .collect();
        if numbers.is_empty() {
            return Ok(());
        }
        for gh in self.graphql_board_issues(&numbers, with_projects)? {
            if !gh.is_closed() {
                page.issues.push(gh);
            }
        }
        Ok(())
    }

    /// [`IssueStore::refresh_board`] for GitHub: read (cold, or the delta folded
    /// onto the scan cache), save the scan, and apply the board rules.
    fn rules_board_read(&self, since: Option<DateTime<Utc>>, previous: &[IssueFile]) -> Result<BoardRead> {
        use crate::board_rules as br;
        let mut check = self.ensure_rules_check(since.is_none());
        let identity = self.scan_identity();
        let mut with_projects = self.select_projects(check.as_ref());
        // The last scan of this repository, whatever rules it was read for:
        // its strategy decides how a cold read starts, and its titles help
        // resolve projects for the search.
        let prior = br::read_tracker_scan(&self.project).filter(|s| s.serves(&identity, false));
        let plan = self.search_plan(check.as_ref(), prior.as_ref());
        let queries = plan.as_ref().ok().map(|p| p.queries());
        let prefer_search = prior.as_ref().is_some_and(|s| s.strategy.strategy == br::Strategy::Search);
        // A delta folds onto the scan; without one that serves these rules
        // (the first read after an upgrade, a torn file, project conditions it
        // didn't read, a search made for other rules), read cold instead.
        let mut scan = since
            .and(prior)
            .filter(|s| s.serves(&identity, with_projects) && s.holds_results_of(queries.as_deref()));
        let mut since = scan.as_ref().and(since);
        let search = plan.as_ref().ok();
        let mut graphql = self.board_page(since, with_projects, search, prefer_search);
        if with_projects && graphql.as_ref().is_err_and(is_scope_error) {
            // The token lost `read:project`: record it so project conditions
            // are reported as needing the scope, and read without projects.
            let mut c = check.take().unwrap_or_default();
            c.projects_scope_missing = true;
            if let Err(e) = br::write_github_rules_cache(&self.project, &c) {
                tracing::debug!(repo = %self.repo, error = %e, "failed to write github-rules.json");
            }
            check = Some(c);
            with_projects = false;
            scan = None;
            since = None;
            graphql = self.board_page(since, with_projects, search, prefer_search);
        }
        let mut page = match graphql {
            Ok(page) => {
                self.note_graphql_recovered();
                page
            }
            // A rate limit is terminal for this tick: propagate it (no REST
            // fallback — the two budgets are separate, and hammering REST on a
            // GraphQL limit helps nobody).
            Err(e) if crate::gh_retry::is_rate_limit_error(&e) => return Err(e),
            // Any other failure: serve the REST open list as a full board. The
            // delta path falls back the same way. The degraded list carries no
            // raw state the reopen check needs and no `viewer`, so it reports
            // no reopened pairs and the daemon carries the last login forward.
            Err(e) => {
                self.note_graphql_fallback(&e);
                let rows = self.rest_scan_rows("open")?;
                let viewer = self.index_viewer_login();
                let mut read = self.evaluate_scan(rows.clone(), viewer.as_deref(), check.as_ref(), previous)?;
                let strategy = br::StrategyRead { open_count: Some(rows.len() as u64), ..br::StrategyRead::default() };
                if let Some(rules) = read.rules.as_mut() {
                    rules.strategy = Some(strategy.clone());
                }
                self.save_scan(&br::TrackerScan::new(identity, false, rows).read_with(strategy, Vec::new()));
                read.rest_fallback = true;
                return Ok(read);
            }
        };
        if scan.is_none() && page.strategy.strategy == br::Strategy::Search {
            match self.add_held_candidates(&mut page, previous, with_projects) {
                Ok(()) => {}
                Err(e) if crate::gh_retry::is_rate_limit_error(&e) => return Err(e),
                // Not worth failing the board for: the issues leave it until
                // the next read brings them back.
                Err(e) => tracing::warn!(repo = %self.repo, error = %e, "failed to read held issues back"),
            }
        }
        let viewer_login = page.viewer_login.clone();
        // Reopened-with-terminal-label issues, captured before the scan rows
        // consume the raw `GhIssue`s.
        let mut reopened: Vec<(String, String)> = Vec::new();
        let (rows, changed, strategy, queries) = match scan {
            None => {
                let rows: Vec<br::ScanRow> = page
                    .issues
                    .into_iter()
                    .map(|gh| {
                        if let Some(pair) = gh.reopened_terminal() {
                            reopened.push(pair);
                        }
                        self.scan_row(gh)
                    })
                    .collect();
                (rows, true, page.strategy, page.queries)
            }
            Some(scan) => {
                let touched = !page.issues.is_empty();
                // By number: two issues can have one id, and an issue's id
                // changes when its label does.
                let mut by_number: std::collections::HashMap<i64, br::ScanRow> =
                    scan.issues.into_iter().map(|r| (r.number, r)).collect();
                for gh in page.issues {
                    // The scan is the GitHub-*open* set: a closed issue (however
                    // its stale status label reads) leaves it; every other
                    // touched issue is upserted in place.
                    let closed = gh.is_closed();
                    if let Some(pair) = gh.reopened_terminal() {
                        reopened.push(pair);
                    }
                    let row = self.scan_row(gh);
                    if closed {
                        by_number.remove(&row.number);
                    } else {
                        by_number.insert(row.number, row);
                    }
                }
                (by_number.into_values().collect(), touched, scan.strategy, scan.queries)
            }
        };
        let viewer = viewer_login.clone().or_else(|| self.index_viewer_login());
        let mut read = self.evaluate_scan(rows.clone(), viewer.as_deref(), check.as_ref(), previous)?;
        if let Some(rules) = read.rules.as_mut() {
            rules.strategy = Some(strategy.clone());
        }
        if changed {
            self.save_scan(&br::TrackerScan::new(identity, with_projects, rows).read_with(strategy, queries));
        }
        read.remaining = page.remaining;
        read.reset = page.reset;
        read.reopened = reopened;
        read.viewer_login = viewer_login;
        Ok(read)
    }
}

/// Whether a GitHub error is a missing token scope for projects
/// (`INSUFFICIENT_SCOPES`, naming `read:project`).
fn is_scope_error(err: &Error) -> bool {
    let text = err.to_string();
    text.contains("INSUFFICIENT_SCOPES") || text.contains("read:project")
}

/// Canonical board order: column order first, then priority, then id — the same
/// ordering [`crate::list_tasks`] gives the filesystem board.
fn sort_board(issues: &mut [IssueFile]) {
    issues.sort_by(|a, b| {
        a.task
            .column
            .board_order()
            .cmp(&b.task.column.board_order())
            .then(a.task.priority.cmp(&b.task.priority))
            .then(a.task.id.cmp(&b.task.id))
    });
}

/// The home of an issue read from `repo`: GitHub, `#<number>`, and its page.
/// The store reads one repo on github.com (the same link its duplicate-label
/// error gives), so the url is built rather than read: the GraphQL board query
/// carries no url, and building it keeps every read path's home identical.
fn github_home(repo: &str, number: i64) -> crate::IssueHome {
    crate::IssueHome::Tracker {
        backend: shelbi_core::IssueTrackerBackend::Github,
        identifier: Some(format!("#{number}")),
        url: Some(format!("https://github.com/{repo}/issues/{number}")),
        rank: None,
    }
}

/// Fold the current local assignment overlay onto one issue — the workspace
/// that owns it, or `None`. Shared by the cold and incremental board reads so
/// ownership is refreshed every tick regardless of GitHub `updatedAt`.
fn fold_assignment(
    mut tf: IssueFile,
    assignments: &std::collections::BTreeMap<String, String>,
) -> IssueFile {
    tf.task.assigned_to = assignments.get(&tf.task.id).cloned();
    tf
}

// --- GitHub GraphQL board index ----------------------------------------------
//
// The board index reads through GraphQL rather than REST (plan §2): one query
// returns exactly the fields the board needs, `body` rides along for free
// (GraphQL prices connections, not fields), and `repository.issues` excludes
// pull requests so the `is_pull_request` filter isn't needed on this path. The
// nodes map onto the same [`GhIssue`] shape the REST path parses, so the whole
// label → id/status/column + fenced-metadata mapping is reused unchanged.

/// Repos currently served from the REST fallback because their last GraphQL
/// board read failed with a non-rate-limit error. Process-global (the daemon is
/// one process) and keyed by `owner/repo`, so the "which path is active" log
/// fires once per repo on each transition — a warning on the first fallback, an
/// info when GraphQL recovers — never on every 30-second tick.
static GRAPHQL_FALLBACK_REPOS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

/// The (lazily initialized) set of repos in GraphQL fallback.
fn graphql_fallback_repos() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    GRAPHQL_FALLBACK_REPOS.get_or_init(Default::default)
}

/// The fields every board node selects: the card itself (title, state, body,
/// labels, assignees) plus the facts board rules evaluate (`author`,
/// `milestone`, `issueType`), which GitHub prices at zero points
/// (`Plans/tracker-matching-rules.md` §2.1).
const BOARD_NODE_FIELDS: &str = r#"number title state stateReason createdAt updatedAt body
        author { login }
        milestone { title }
        issueType { name }
        assignees(first: 10) { nodes { login } }
        labels(first: 10) { pageInfo { hasNextPage endCursor } nodes { name } }"#;

/// GitHub Projects (v2) membership, selected only when a board rule has a
/// `project` condition and the token can read projects (`read:project`): one
/// more nested connection, one more point per page.
const BOARD_PROJECT_ITEMS: &str = r#"
        projectItems(first: 10) { nodes { project { number title owner { ... on Organization { login } ... on User { login } } } } }"#;

/// The board node selection, with project membership when `with_projects`.
fn board_node_fields(with_projects: bool) -> String {
    if with_projects {
        format!("{BOARD_NODE_FIELDS}{BOARD_PROJECT_ITEMS}")
    } else {
        BOARD_NODE_FIELDS.to_string()
    }
}

/// Cold fetch of every open issue, newest-updated first, one page of 100. `body`
/// and `labels(first: 10)` ride along; `rateLimit` reports the points budget.
fn board_index_query(with_projects: bool) -> String {
    format!(
        r#"
query BoardIndex($owner: String!, $name: String!, $after: String) {{
  rateLimit {{ cost remaining resetAt }}
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    issues(states: [OPEN], first: 100, after: $after,
           orderBy: {{ field: UPDATED_AT, direction: DESC }}) {{
      totalCount
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        {}
      }}
    }}
  }}
}}
"#,
        board_node_fields(with_projects)
    )
}

/// Incremental fetch: issues touched at/after `$since`, with **no** `states`
/// filter so a just-closed issue comes back and is dropped from the open index.
/// A quiet board returns zero nodes (one point). Identical node shape to
/// [`board_index_query`] so both share [`GhIssueNode`].
fn board_delta_query(with_projects: bool) -> String {
    format!(
        r#"
query BoardIndexDelta($owner: String!, $name: String!, $after: String, $since: DateTime!) {{
  rateLimit {{ cost remaining resetAt }}
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    issues(first: 100, after: $after,
           filterBy: {{ since: $since }},
           orderBy: {{ field: UPDATED_AT, direction: DESC }}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        {}
      }}
    }}
  }}
}}
"#,
        board_node_fields(with_projects)
    )
}

/// The done/canceled history on demand (plan §4): one page of 50 closed issues,
/// newest-updated first. Same node shape as [`board_index_query`] (so both share
/// [`GhIssueNode`]); `states: [CLOSED]` means every node maps to a terminal
/// column, and `pageInfo` carries the cursor a "load more" pages with.
fn board_closed_query(with_projects: bool) -> String {
    format!(
        r#"
query BoardClosed($owner: String!, $name: String!, $after: String) {{
  rateLimit {{ cost remaining resetAt }}
  repository(owner: $owner, name: $name) {{
    issues(states: [CLOSED], first: 50, after: $after,
           orderBy: {{ field: UPDATED_AT, direction: DESC }}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        {}
      }}
    }}
  }}
}}
"#,
        board_node_fields(with_projects)
    )
}

/// The search read (plan D12): one page of the rules' compiled search `$q`
/// (`type: ISSUE_ADVANCED`, which takes `OR`, parentheses and `-qualifier:`),
/// with the repository's open-issue count beside it so every search read
/// re-checks the strategy at no extra request. Same node fields as
/// [`board_index_query`], on the `Issue` fragment (`is:issue` keeps pull
/// requests out).
fn board_search_query(with_projects: bool) -> String {
    format!(
        r#"
query BoardSearch($owner: String!, $name: String!, $q: String!, $after: String) {{
  rateLimit {{ cost remaining resetAt }}
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    issues(states: [OPEN]) {{ totalCount }}
  }}
  search(query: $q, type: ISSUE_ADVANCED, first: 100, after: $after) {{
    issueCount
    pageInfo {{ hasNextPage endCursor }}
    nodes {{
      ... on Issue {{
        {}
      }}
    }}
  }}
}}
"#,
        board_node_fields(with_projects)
    )
}

/// Several issues by number with the board node's fields, each its own
/// `i<k>: issue(number: <n>)` alias (numbers are integers, never user input):
/// how a search cold read reads back issues it must hold.
fn board_issues_query(numbers: &[i64], with_projects: bool) -> String {
    let fields = board_node_fields(with_projects);
    let mut aliases = String::new();
    for (k, n) in numbers.iter().enumerate() {
        aliases.push_str(&format!("    i{k}: issue(number: {n}) {{\n      {fields}\n    }}\n"));
    }
    format!(
        "query BoardIssues($owner: String!, $name: String!) {{\n  \
         rateLimit {{ cost remaining resetAt }}\n  \
         repository(owner: $owner, name: $name) {{\n{aliases}  }}\n}}\n"
    )
}

/// One parsed [`board_search_query`] page.
struct SearchResponsePage {
    nodes: Vec<GhIssueNode>,
    page_info: GhPageInfo,
    /// How many issues the search matched (GitHub returns at most
    /// [`crate::github_search::SEARCH_CAP`] of them).
    issue_count: u64,
    /// The repository's open issues (`totalCount`).
    open_count: Option<u64>,
    rate_limit: Option<GhRateLimit>,
    viewer_login: Option<String>,
}

/// Parse a [`board_search_query`] response. An `errors` array fails the read,
/// as on the scan; a node that isn't an issue (an empty object from the
/// `Issue` fragment) is skipped.
fn parse_search_response(text: &str) -> Result<SearchResponsePage> {
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = value["errors"].as_array().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the board search: {}",
            summarize_graphql_errors(errors)
        )));
    }
    let data = &value["data"];
    let search = &data["search"];
    if search.is_null() {
        return Err(Error::Other("gh graphql board search response carried no search".into()));
    }
    let nodes = search["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n.get("number").is_some())
        .map(|n| {
            serde_json::from_value::<GhIssueNode>(n.clone())
                .map_err(|e| Error::Other(format!("gh graphql returned an issue Shelbi can't read: {e}")))
        })
        .collect::<Result<Vec<_>>>()?;
    let page_info: GhPageInfo = serde_json::from_value(search["pageInfo"].clone()).unwrap_or_default();
    Ok(SearchResponsePage {
        nodes,
        page_info,
        issue_count: search["issueCount"].as_u64().unwrap_or(0),
        open_count: data["repository"]["issues"]["totalCount"].as_u64(),
        rate_limit: serde_json::from_value(data["rateLimit"].clone()).ok(),
        viewer_login: data["viewer"]["login"].as_str().map(str::to_string),
    })
}

/// The collected result of a (possibly paginated) GraphQL board read: every
/// issue node mapped onto [`GhIssue`], plus the token budget the last page
/// reported.
struct GraphQlBoardPage {
    issues: Vec<GhIssue>,
    remaining: Option<u64>,
    reset: Option<i64>,
    /// The authenticated account login this read carried (`viewer { login }`),
    /// stamped by the daemon onto the board index for the Zen ownership gate.
    viewer_login: Option<String>,
    /// The connection's `totalCount` on the first page, when the query selects
    /// it (the cold read does: it decides the read strategy).
    total_count: Option<u64>,
    /// The read stopped after its first page because `totalCount` was past
    /// the caller's limit: `issues` is incomplete and must not be published.
    stopped: bool,
    /// How a cold read read the board (filled by the cold read; a delta
    /// leaves the default and the caller keeps the scan's).
    strategy: crate::board_rules::StrategyRead,
    /// Under search: the queries it ran.
    queries: Vec<String>,
}

// --- single-issue + aliased multi-fetch + id search (plan §3) -----------------

/// The fresh single-issue read: one issue by number, the same node shape the
/// board index parses so [`GhIssueNode`] serves both. One point.
const SINGLE_ISSUE_QUERY: &str = r#"
query Issue($owner: String!, $name: String!, $number: Int!) {
  rateLimit { cost remaining resetAt }
  repository(owner: $owner, name: $name) {
    issue(number: $number) {
      number title state stateReason createdAt updatedAt body
      assignees(first: 10) { nodes { login } }
      labels(first: 10) { pageInfo { hasNextPage endCursor } nodes { name } }
    }
  }
}
"#;

/// Resolve an id to a number for an issue the open index doesn't carry (a done
/// task, or one added since the last tick): search by the `shelbi:id/*` label.
/// One point.
const ID_SEARCH_QUERY: &str = r#"
query IdSearch($q: String!) {
  rateLimit { cost remaining resetAt }
  search(query: $q, type: ISSUE, first: 2) {
    nodes { ... on Issue { number } }
  }
}
"#;

/// Build the aliased multi-issue query for `numbers`: each is inlined as its own
/// `i<k>: issue(number: <n>) { … }` field (numbers are integers, never user
/// input), so one request and one round trip return them all. The node shape
/// matches [`GhIssueNode`] so the same mapping serves single, aliased and board
/// reads.
fn build_issues_by_number_query(numbers: &[i64]) -> String {
    let mut aliases = String::new();
    for (k, n) in numbers.iter().enumerate() {
        aliases.push_str(&format!(
            "    i{k}: issue(number: {n}) {{ number title state stateReason createdAt \
             updatedAt body assignees(first: 10) {{ nodes {{ login }} }} \
             labels(first: 10) {{ pageInfo {{ hasNextPage endCursor }} \
             nodes {{ name }} }} }}\n"
        ));
    }
    format!(
        "query IssuesByNumber($owner: String!, $name: String!) {{\n  \
         rateLimit {{ cost remaining resetAt }}\n  \
         repository(owner: $owner, name: $name) {{\n{aliases}  }}\n}}\n"
    )
}

/// The label-overflow follow-up (one issue at a time). The board fragments cap
/// labels at `first: 10` to keep the per-tick board cost flat (raising it to 100
/// would multiply the board's node count by ~10 on every project); the rare issue
/// that overflows pays one extra request per label page here instead. `after` is
/// the label connection's cursor from the truncated board node, then each page's
/// own cursor. One point per request.
const ISSUE_LABELS_QUERY: &str = r#"
query IssueLabels($owner: String!, $name: String!, $number: Int!, $after: String) {
  rateLimit { cost remaining resetAt }
  repository(owner: $owner, name: $name) {
    issue(number: $number) {
      labels(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { name }
      }
    }
  }
}
"#;

/// `shelbi issue why`'s fresh read of one number: an issue (with the board
/// node's fields) or a pull request.
fn issue_why_query(with_projects: bool) -> String {
    format!(
        r#"
query IssueWhy($owner: String!, $name: String!, $number: Int!) {{
  rateLimit {{ cost remaining resetAt }}
  repository(owner: $owner, name: $name) {{
    issueOrPullRequest(number: $number) {{
      __typename
      ... on Issue {{
        {}
      }}
    }}
  }}
}}
"#,
        board_node_fields(with_projects)
    )
}

/// What [`issue_why_query`] answered.
enum IssueOrPr {
    Issue(Box<GhIssueNode>),
    PullRequest,
    Missing,
}

/// Parse an [`issue_why_query`] response. A number that names nothing comes
/// back as a null node with a `NOT_FOUND` error: that is [`IssueOrPr::Missing`],
/// not a failure. Any other error is.
fn parse_issue_why_response(text: &str) -> Result<IssueOrPr> {
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    let node = &value["data"]["repository"]["issueOrPullRequest"];
    let errors: Vec<serde_json::Value> = value["errors"].as_array().cloned().unwrap_or_default();
    let not_found = |e: &serde_json::Value| e["type"].as_str() == Some("NOT_FOUND");
    if !errors.is_empty() && !(node.is_null() && errors.iter().all(not_found)) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the issue read: {}",
            summarize_graphql_errors(&errors)
        )));
    }
    if value["data"]["repository"].is_null() && errors.is_empty() {
        return Err(Error::Other(
            "gh graphql issue response has no repository (wrong name, or the token can't see it)".into(),
        ));
    }
    if node.is_null() {
        return Ok(IssueOrPr::Missing);
    }
    if node["__typename"].as_str() == Some("PullRequest") {
        return Ok(IssueOrPr::PullRequest);
    }
    serde_json::from_value(node.clone())
        .map(|node| IssueOrPr::Issue(Box::new(node)))
        .map_err(|e| Error::Other(format!("gh graphql returned an issue Shelbi can't read: {e}")))
}

/// `{ "data": { "rateLimit": …, "repository": { "issue": <node>|null } } }`.
#[derive(Debug, Deserialize)]
struct SingleIssueResponse {
    #[serde(default)]
    data: Option<SingleIssueData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct SingleIssueData {
    repository: Option<SingleIssueRepo>,
}

#[derive(Debug, Deserialize)]
struct SingleIssueRepo {
    #[serde(default)]
    issue: Option<GhIssueNode>,
}

/// Parse a single-issue GraphQL response into its node, or `None` when the
/// number names no issue (deleted, or a pull request → `issue` is null). A
/// GraphQL `errors` array or a missing `repository` is a hard error, exactly as
/// on the board read.
fn parse_single_issue_response(text: &str) -> Result<Option<GhIssueNode>> {
    let resp: SingleIssueResponse = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = resp.errors.as_ref().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the single-issue read: {}",
            summarize_graphql_errors(errors)
        )));
    }
    let data = resp
        .data
        .ok_or_else(|| Error::Other("gh graphql single-issue response carried no data".into()))?;
    let repository = data.repository.ok_or_else(|| {
        Error::Other(
            "gh graphql single-issue response has no repository (wrong name, or the token \
             can't see it)"
                .into(),
        )
    })?;
    Ok(repository.issue)
}

/// `{ "data": { "rateLimit": …, "repository": { "issue": { "labels": <conn> } } } }`
/// — the label-overflow follow-up response.
#[derive(Debug, Deserialize)]
struct IssueLabelsResponse {
    #[serde(default)]
    data: Option<IssueLabelsData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct IssueLabelsData {
    repository: Option<IssueLabelsRepo>,
}

#[derive(Debug, Deserialize)]
struct IssueLabelsRepo {
    #[serde(default)]
    issue: Option<IssueLabelsIssue>,
}

#[derive(Debug, Deserialize)]
struct IssueLabelsIssue {
    labels: GhLabelConnection,
}

/// Parse one page of the [`ISSUE_LABELS_QUERY`] follow-up into its label
/// connection. A GraphQL `errors` array or a missing issue is a hard error, as on
/// every other GraphQL read.
fn parse_issue_labels_response(text: &str) -> Result<GhLabelConnection> {
    let resp: IssueLabelsResponse = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = resp.errors.as_ref().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the issue-labels read: {}",
            summarize_graphql_errors(errors)
        )));
    }
    resp.data
        .and_then(|d| d.repository)
        .and_then(|r| r.issue)
        .map(|i| i.labels)
        .ok_or_else(|| {
            Error::Other("gh graphql issue-labels response has no issue".into())
        })
}

/// `{ "data": { "rateLimit": …, "repository": { "i0": <node>|null, … } } }`.
#[derive(Debug, Deserialize)]
struct AliasResponse {
    #[serde(default)]
    data: Option<AliasData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct AliasData {
    repository: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Parse an aliased multi-issue response, pairing each present `i<k>` node with
/// `numbers[k]` (the order the aliases were built in). Null aliases (a number
/// that named no issue) are skipped.
fn parse_issues_by_number_response(
    text: &str,
    numbers: &[i64],
) -> Result<Vec<(GhIssueNode, i64)>> {
    let resp: AliasResponse = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = resp.errors.as_ref().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the multi-issue read: {}",
            summarize_graphql_errors(errors)
        )));
    }
    let data = resp
        .data
        .ok_or_else(|| Error::Other("gh graphql multi-issue response carried no data".into()))?;
    let repository = data.repository.ok_or_else(|| {
        Error::Other("gh graphql multi-issue response has no repository".into())
    })?;
    let mut out = Vec::new();
    for (k, number) in numbers.iter().enumerate() {
        let Some(value) = repository.get(&format!("i{k}")) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let node: GhIssueNode = serde_json::from_value(value.clone())
            .map_err(|e| Error::Other(format!("gh graphql returned unparseable issue node: {e}")))?;
        out.push((node, *number));
    }
    Ok(out)
}

/// `{ "data": { "rateLimit": …, "search": { "nodes": [ { "number": n }, … ] } } }`.
#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Option<SearchData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct SearchData {
    search: Option<SearchConnection>,
}

#[derive(Debug, Deserialize)]
struct SearchConnection {
    #[serde(default)]
    nodes: Vec<SearchNode>,
}

#[derive(Debug, Deserialize)]
struct SearchNode {
    /// Present via the `... on Issue { number }` inline fragment; a non-Issue
    /// node (a PR the query filtered out anyway) has none.
    #[serde(default)]
    number: Option<i64>,
}

/// The issue numbers a label search found (at most two, the query's `first:`,
/// which is enough to see that a label isn't one issue's alone). A GraphQL
/// `errors` array is a hard error.
fn parse_search_number_response(text: &str) -> Result<Vec<i64>> {
    let resp: SearchResponse = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = resp.errors.as_ref().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the id search: {}",
            summarize_graphql_errors(errors)
        )));
    }
    let nodes = resp.data.and_then(|d| d.search).map(|s| s.nodes).unwrap_or_default();
    Ok(nodes.into_iter().filter_map(|n| n.number).collect())
}

/// Process-local id→number resolution cache, keyed by `(repo, shelbi id)`. Small
/// and process-scoped (like the board snapshot cache); the daemon's index is the
/// cross-process authority.
type IdNumberCache = std::sync::Mutex<std::collections::HashMap<(String, String), i64>>;
static ID_NUMBER_CACHE: std::sync::OnceLock<IdNumberCache> = std::sync::OnceLock::new();
fn id_number_cache() -> &'static IdNumberCache {
    ID_NUMBER_CACHE.get_or_init(Default::default)
}

/// How long a **confirmed id→number miss** (the label search returned nothing) is
/// remembered before the search is retried for that id.
///
/// Without this, an id the open index doesn't carry and the search can't resolve
/// — a done/canceled task whose issue was deleted, or a stale `assignments/`
/// marker for a long-gone task — is label-searched on *every* `resolve_number`
/// pass. A long-lived consumer that re-resolves such a set on a periodic cadence
/// (the Activity feed waking on each events.log append, the orchestrator drain)
/// then burns one GraphQL `id-search` point per unresolved id per pass — the
/// 4k-points/hr burn this cache stops. Ten minutes comfortably exceeds every
/// consumer's wake cadence (the ~30s board tick, the ~3min heartbeat), so a
/// quiet board costs zero periodic searches; it matches the cold-read /
/// done-history TTLs, and a genuinely new task still resolves well inside it via
/// [`GitHubStore::index_number`] (the daemon publishes its number within a tick,
/// and that check precedes the negative cache), so the miss never masks a real
/// id for more than one daemon cadence.
const ID_NUMBER_MISS_TTL_SECS: i64 = 600;

/// Process-local **negative** id→number cache: `(repo, shelbi id)` → the epoch at
/// which the label search last confirmed the id resolves to nothing. Read by
/// [`GitHubStore::recently_missing`] under [`ID_NUMBER_MISS_TTL_SECS`]; cleared
/// for an id the moment a positive resolution lands ([`GitHubStore::remember_number`]).
type IdNumberMissCache = std::sync::Mutex<std::collections::HashMap<(String, String), i64>>;
static ID_NUMBER_MISS_CACHE: std::sync::OnceLock<IdNumberMissCache> = std::sync::OnceLock::new();
fn id_number_miss_cache() -> &'static IdNumberMissCache {
    ID_NUMBER_MISS_CACHE.get_or_init(Default::default)
}

/// Per-number full-issue cache keyed by `(repo, number)` →
/// `(updatedAt, issue, validator)`. The `If-None-Match` ETag store the REST
/// conditional-GET single-issue read (`GitHubStore::fetch`) reads and writes: the
/// `validator` is the `ETag` that came with the exact body stored beside it, or
/// `None` for an entry a write path published (which must not inherit a prior
/// validator — a `304` proves *that* body fresh, not another).
type IssueCache =
    std::sync::Mutex<std::collections::HashMap<(String, i64), (DateTime<Utc>, IssueFile, Option<String>)>>;
static ISSUE_CACHE: std::sync::OnceLock<IssueCache> = std::sync::OnceLock::new();
fn issue_cache() -> &'static IssueCache {
    ISSUE_CACHE.get_or_init(Default::default)
}

/// The cached `(updatedAt, issue, validator)` for `(repo, number)`, if any. The
/// reader is [`GitHubStore::fetch`], which uses the stored `validator` to build
/// the conditional `GET`'s `If-None-Match` header and returns the cached issue on
/// a `304`.
fn issue_cache_get(repo: &str, number: i64) -> Option<(DateTime<Utc>, IssueFile, Option<String>)> {
    issue_cache()
        .lock()
        .ok()?
        .get(&(repo.to_string(), number))
        .cloned()
}

/// Clear both process-local caches — the id→number map and the per-number full
/// issue cache — so a test's cache state can't leak into another (both statics
/// are process-global). Test-only.
#[cfg(any(test, feature = "test-support"))]
pub fn clear_issue_caches_for_test() {
    if let Ok(mut g) = id_number_cache().lock() {
        g.clear();
    }
    if let Ok(mut g) = id_number_miss_cache().lock() {
        g.clear();
    }
    if let Ok(mut g) = issue_cache().lock() {
        g.clear();
    }
}

/// Issues whose malformed metadata block has already been warned about, keyed by
/// `(number, parse message)`. Process-global (the daemon is one process) so the
/// board re-read every ~30s warns once per distinct break, not per tick —
/// mirroring [`GRAPHQL_FALLBACK_REPOS`] here and `PARSE_WARN_CACHE` in the file
/// backend. Keyed on the message too so a block that is broken, fixed, then
/// broken *differently* warns each time.
static MALFORMED_META_WARNED: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<(i64, String)>>,
> = std::sync::OnceLock::new();

fn malformed_meta_warned() -> &'static std::sync::Mutex<std::collections::HashSet<(i64, String)>> {
    MALFORMED_META_WARNED.get_or_init(Default::default)
}

/// True the first time `(number, detail)` is seen this process — the caller then
/// warns. A repeat of the exact same break returns `false` (already warned).
fn should_warn_meta(number: i64, detail: &str) -> bool {
    malformed_meta_warned()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((number, detail.to_string()))
}

/// Forget every warning recorded for `number` — called when the issue next parses
/// cleanly, so a later regression on the same issue warns again.
fn forget_meta_warn(number: i64) {
    malformed_meta_warned()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(n, _)| *n != number);
}

/// Clear the malformed-metadata warn dedupe set so a test's captured warnings
/// can't be suppressed by another test's (the set is process-global). Test-only.
#[cfg(test)]
fn clear_meta_warn_cache_for_test() {
    malformed_meta_warned()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// One page of closed history from [`GitHubStore::graphql_closed_page`]: the
/// mapped issue nodes, the cursor for the next page (`None` on the last), and the
/// token budget the read reported.
struct GraphQlClosedPage {
    issues: Vec<GhIssue>,
    next_cursor: Option<String>,
    remaining: Option<u64>,
    reset: Option<i64>,
}

/// Top-level GraphQL envelope: `{ "data": {...}, "errors": [...] }`.
#[derive(Debug, Deserialize)]
struct GraphQlResponse {
    #[serde(default)]
    data: Option<GraphQlData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlData {
    #[serde(rename = "rateLimit")]
    rate_limit: Option<GhRateLimit>,
    repository: Option<GhRepository>,
    /// The authenticated account (`viewer { login }`). Selected on the board
    /// queries so the daemon captures "who the token is" with no extra request;
    /// the login flows into `board-index.json` for the Zen ownership gate.
    #[serde(default)]
    viewer: Option<GhViewer>,
}

/// GitHub's `viewer` — the account the request is authenticated as. Only its
/// `login` is read, to stamp onto the board index as the Zen "user".
#[derive(Debug, Deserialize)]
struct GhViewer {
    login: String,
}

/// The `rateLimit` block on every board response — the free budget signal the
/// index stamps into `board-index.json` and the Phase 3 governor reads.
#[derive(Debug, Deserialize)]
struct GhRateLimit {
    #[serde(default)]
    remaining: Option<u64>,
    #[serde(rename = "resetAt", default)]
    reset_at: Option<DateTime<Utc>>,
    /// The point cost GitHub charged this query, when the query asked for it
    /// (`rateLimit { cost … }`). Recorded on the request log so `shelbi doctor`
    /// projects GraphQL exhaustion from points spent, not request count.
    #[serde(default)]
    cost: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GhRepository {
    issues: GhIssuesConnection,
}

#[derive(Debug, Deserialize)]
struct GhIssuesConnection {
    #[serde(rename = "pageInfo")]
    page_info: GhPageInfo,
    nodes: Vec<GhIssueNode>,
    /// Every issue the connection holds (the cold read selects it: the open
    /// count decides between the repo scan and search).
    #[serde(rename = "totalCount", default)]
    total_count: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct GhPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

/// One issue node from `repository.issues`. GraphQL enums arrive upper-cased
/// (`OPEN`/`CLOSED`, `COMPLETED`/`NOT_PLANNED`), so [`GhIssueNode::into_gh_issue`]
/// lower-cases them onto the REST [`GhIssue`] shape the mapping already handles.
#[derive(Debug, Deserialize)]
struct GhIssueNode {
    number: i64,
    title: String,
    state: String,
    #[serde(rename = "stateReason", default)]
    state_reason: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: DateTime<Utc>,
    #[serde(rename = "updatedAt")]
    updated_at: DateTime<Utc>,
    #[serde(default)]
    body: Option<String>,
    /// GitHub's native assignees (`assignees(first: 10) { nodes { login } }`).
    /// Defaulted so a fixture without the connection still parses.
    #[serde(default)]
    assignees: GhAssigneeConnection,
    labels: GhLabelConnection,
    /// Who opened the issue (`author { login }`); `None` for a deleted account.
    #[serde(default)]
    author: Option<GhUser>,
    #[serde(default)]
    milestone: Option<GhMilestone>,
    #[serde(rename = "issueType", default)]
    issue_type: Option<GhIssueType>,
    /// GitHub Projects (v2) membership, present only when the read selected it.
    #[serde(rename = "projectItems", default)]
    project_items: Option<GhProjectItems>,
}

/// A milestone on an issue: only its title is read (titles are unique per
/// repository, so the title is the board-rule id).
#[derive(Debug, Default, Deserialize)]
struct GhMilestone {
    #[serde(default)]
    title: String,
}

/// An issue's type (organization repositories): only its name is read.
#[derive(Debug, Default, Deserialize)]
struct GhIssueType {
    #[serde(default)]
    name: String,
}

/// `projectItems(first: 10) { nodes { project { … } } }` on a board node.
#[derive(Debug, Default, Deserialize)]
struct GhProjectItems {
    #[serde(default)]
    nodes: Vec<GhProjectItem>,
}

#[derive(Debug, Default, Deserialize)]
struct GhProjectItem {
    #[serde(default)]
    project: Option<GhProject>,
}

/// A GitHub Project (v2), identified on the board as `owner/number`.
#[derive(Debug, Default, Deserialize)]
struct GhProject {
    #[serde(default)]
    number: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    owner: Option<GhOwner>,
}

/// A project's owner (an organization or a user); `login` is absent when the
/// fragment matched neither.
#[derive(Debug, Default, Deserialize)]
struct GhOwner {
    #[serde(default)]
    login: Option<String>,
}

impl GhProject {
    /// The board-rule fact for this project: id `owner/number` (lowercased),
    /// name its title.
    fn fact(&self, repo: &str) -> shelbi_core::matching::FactRef {
        let owner = self
            .owner
            .as_ref()
            .and_then(|o| o.login.clone())
            .unwrap_or_else(|| repo.split('/').next().unwrap_or_default().to_string());
        shelbi_core::matching::FactRef::new(
            crate::board_rules::github_id(&format!("{owner}/{}", self.number)),
            self.title.clone(),
        )
    }
}

/// The `assignees` connection on a GraphQL issue node — only the logins are
/// read, to populate [`IssueFile::tracker_assignees`] for the Zen ownership gate.
#[derive(Debug, Default, Deserialize)]
struct GhAssigneeConnection {
    #[serde(default)]
    nodes: Vec<GhUser>,
}

#[derive(Debug, Deserialize)]
struct GhLabelConnection {
    nodes: Vec<GhLabel>,
    /// The label page's cursor. `first: 10` on the board fragments means an issue
    /// with more than ten labels reports `hasNextPage: true` here, and
    /// [`GitHubStore::gh_issue_hydrating_labels`] fetches the remainder so the
    /// `shelbi:id/*` / `shelbi:status/*` anchors are seen regardless of position.
    /// Defaulted so a fixture (or a fragment without `pageInfo`) still parses.
    #[serde(rename = "pageInfo", default)]
    page_info: GhPageInfo,
}

impl GhIssueNode {
    /// Map a GraphQL issue node onto the REST [`GhIssue`] the whole board
    /// mapping is written against: lower-case the `state`/`stateReason` enums to
    /// match REST, and never set `pull_request` (the issues connection excludes
    /// PRs). `createdAt` is carried so the persisted `Issue.created_at` stays
    /// accurate rather than collapsing onto `updatedAt`.
    fn into_gh_issue(self) -> GhIssue {
        GhIssue {
            number: self.number,
            node_id: None,
            title: self.title,
            body: self.body,
            state: self.state.to_ascii_lowercase(),
            state_reason: self.state_reason.map(|r| r.to_ascii_lowercase()),
            labels: self.labels.nodes,
            assignees: self.assignees.nodes,
            created_at: self.created_at,
            updated_at: self.updated_at,
            pull_request: None,
            user: self.author,
            milestone: self.milestone,
            issue_type: self.issue_type,
            projects: self.project_items.map(|items| {
                items.nodes.into_iter().filter_map(|item| item.project).collect()
            }),
        }
    }
}

/// The one issues-connection page a single GraphQL response carries.
struct GraphQlResponsePage {
    connection: GhIssuesConnection,
    rate_limit: Option<GhRateLimit>,
    /// The authenticated login from this response's `viewer { login }`, when
    /// present. The same value repeats on every page, so a paginated read keeps
    /// the first page's.
    viewer_login: Option<String>,
}

/// Parse one `gh api graphql` board response into its issues page + budget.
///
/// A GraphQL `errors` array (returned with HTTP 200, so `gh` exits 0) fails the
/// read: a partial board must never be published as if it were complete — the
/// previous index stays in place and the next tick retries. A missing
/// `repository` (bad name, or no access) is the same hard error.
fn parse_graphql_board_response(text: &str) -> Result<GraphQlResponsePage> {
    let resp: GraphQlResponse = serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh graphql returned unparseable JSON: {e}")))?;
    if let Some(errors) = resp.errors.as_ref().filter(|e| !e.is_empty()) {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors on the board read: {}",
            summarize_graphql_errors(errors)
        )));
    }
    let data = resp
        .data
        .ok_or_else(|| Error::Other("gh graphql board response carried no data".into()))?;
    let repository = data.repository.ok_or_else(|| {
        Error::Other(
            "gh graphql board response has no repository (wrong name, or the token \
             can't see it)"
                .into(),
        )
    })?;
    Ok(GraphQlResponsePage {
        connection: repository.issues,
        rate_limit: data.rate_limit,
        viewer_login: data.viewer.map(|v| v.login),
    })
}

/// A short, log-safe summary of a GraphQL `errors` array — each error's
/// `message`, joined — for the [`Error::Other`] a failed board read surfaces.
fn summarize_graphql_errors(errors: &[serde_json::Value]) -> String {
    let msgs: Vec<String> = errors
        .iter()
        .map(|e| {
            e.get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("<no message>")
                .to_string()
        })
        .collect();
    msgs.join("; ")
}

// --- GitHub REST wire shapes -------------------------------------------------

/// One issue object from `GET /repos/{owner}/{repo}/issues`. Only the fields
/// the mapping needs are named; the rest are ignored.
#[derive(Debug, Deserialize)]
struct GhIssue {
    number: i64,
    /// The issue's GraphQL node id (REST's `node_id`), for adding a new issue
    /// to a GitHub Project. Defaulted: the GraphQL board read doesn't select it.
    #[serde(default)]
    node_id: Option<String>,
    title: String,
    #[serde(default)]
    body: Option<String>,
    /// `"open"` | `"closed"`.
    state: String,
    /// `"completed"` | `"not_planned"` | null — only set when closed.
    #[serde(default)]
    state_reason: Option<String>,
    #[serde(default)]
    labels: Vec<GhLabel>,
    /// GitHub's native assignees. On the REST issues endpoint this is the
    /// `assignees: [{ login, … }]` array; on the GraphQL path it is carried over
    /// from the node's `assignees.nodes` by [`GhIssueNode::into_gh_issue`]. Only
    /// the login is read. Defaulted so a response that omits it still parses.
    #[serde(default)]
    assignees: Vec<GhUser>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    /// Present only on pull requests, which the issues endpoint also returns;
    /// its presence is how we tell a PR apart from an issue.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
    /// Who opened the issue: REST's `user`, GraphQL's `author`.
    #[serde(default)]
    user: Option<GhUser>,
    #[serde(default)]
    milestone: Option<GhMilestone>,
    /// The issue's type: REST's `type`, GraphQL's `issueType`.
    #[serde(rename = "type", default)]
    issue_type: Option<GhIssueType>,
    /// GitHub Projects (v2) the issue is in, when the read selected them
    /// (GraphQL only; `None` means "not read", not "in none").
    #[serde(skip)]
    projects: Option<Vec<GhProject>>,
}

#[derive(Debug, Deserialize)]
struct GhLabel {
    name: String,
}

impl GhIssue {
    /// The facts board rules evaluate (`Plans/tracker-matching-rules.md` §1.3),
    /// everything but the status (which the caller adds once the issue's column
    /// is mapped). Ids are lowercased names ([`crate::board_rules::github_id`]);
    /// Shelbi's own `shelbi:*` labels are not facts (rules can't name them).
    fn rule_facts(&self, repo: &str) -> shelbi_core::matching::IssueFacts {
        use crate::board_rules::github_id;
        use shelbi_core::matching::FactRef;
        let named = |name: &str| FactRef::new(github_id(name), name);
        shelbi_core::matching::IssueFacts {
            labels: self
                .labels
                .iter()
                .filter(|l| !l.name.to_ascii_lowercase().starts_with("shelbi:"))
                .map(|l| named(&l.name))
                .collect(),
            assignees: self.assignees.iter().map(|u| named(&u.login)).collect(),
            author: self.user.as_ref().map(|u| named(&u.login)),
            projects: self
                .projects
                .as_ref()
                .map(|ps| ps.iter().map(|p| p.fact(repo)).collect())
                .unwrap_or_default(),
            native: self.is_native(),
            milestone: self
                .milestone
                .as_ref()
                .filter(|m| !m.title.trim().is_empty())
                .map(|m| named(&m.title)),
            issue_type: self
                .issue_type
                .as_ref()
                .filter(|t| !t.name.trim().is_empty())
                .map(|t| named(&t.name)),
            ..Default::default()
        }
    }

    /// True when this "issue" is really a pull request (the issues endpoint
    /// returns both; a PR carries a `pull_request` object).
    fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }

    /// The values of the issue's `shelbi:id/*` labels.
    fn id_labels(&self) -> impl Iterator<Item = &str> {
        self.labels.iter().filter_map(|l| l.name.strip_prefix(ID_LABEL_PREFIX))
    }

    /// The issue's text split into prose and settings, when the settings are
    /// this issue's: it has a `shelbi:id/*` label, and the block names no id or
    /// the one the label stands for ([`id_label`]). `None` for any other issue:
    /// its block, if it has one, is part of the text like the rest.
    fn own_text(&self) -> Option<(String, std::result::Result<ShelbiMeta, String>)> {
        self.id_labels().next()?;
        let (prose, meta) = split_shelbi_meta(self.body.as_deref().unwrap_or_default());
        if let Ok(ShelbiMeta { id: Some(id), .. }) = &meta {
            let label = id_label(id);
            if !self.labels.iter().any(|l| l.name == label) {
                return None;
            }
        }
        Some((prose, meta))
    }

    /// True for an issue that goes by its number and is under the board rules
    /// like any other on GitHub: it has no `shelbi:id/*` label, or its text
    /// names an id the label doesn't match. A status label alone doesn't make
    /// it Shelbi's: moving a card writes only that. A block that is there but
    /// doesn't parse still counts as the settings of a labeled issue, so a
    /// board rule never overrides a workflow it can't read.
    fn is_native(&self) -> bool {
        self.own_text().is_none()
    }

    /// True when GitHub reports the issue closed — the signal the incremental
    /// board merge uses to drop it from the open index (a closed issue always
    /// maps to a terminal `done`/`canceled` status).
    fn is_closed(&self) -> bool {
        self.state == "closed"
    }

    /// The issue's id, prose and settings, the one mapping every read uses.
    ///
    /// The `shelbi:id/*` label decides the id: its value, or the whole id the
    /// settings block carries when the label had to be shortened. An issue the
    /// label doesn't settle ([`GhIssue::is_native`]) goes by its number, with
    /// no settings and its text as it stands.
    ///
    /// A block that doesn't parse reads as no settings, so one hand edit never
    /// blanks the board or breaks a refresh tick (decision 6, 2026-09-14). The
    /// daemon re-reads the board every ~30s, so what is wrong with a block is
    /// logged once per `(number, message)`, and again after a clean read.
    fn read_text(&self) -> IssueText {
        let Some((prose, meta)) = self.own_text() else {
            let body = self.body.as_deref().unwrap_or_default();
            if scan_meta_block(body).last_complete.is_none() {
                forget_meta_warn(self.number);
            } else if should_warn_meta(self.number, "no matching id label") {
                tracing::warn!(
                    number = self.number,
                    "GitHub issue #{n} has a settings block but no `shelbi:id/*` label that \
                     matches it, so the block is not used. If Shelbi wrote it, give the issue \
                     the label `shelbi:id/{n}`",
                    n = self.number,
                );
            }
            return IssueText {
                id: self.number.to_string(),
                prose: body.trim().to_string(),
                meta: ShelbiMeta::default(),
            };
        };
        let label = self.id_labels().next().unwrap_or_default().to_string();
        match meta {
            Ok(meta) => {
                forget_meta_warn(self.number);
                IssueText { id: meta.id.clone().unwrap_or(label), prose, meta }
            }
            Err(detail) => {
                if should_warn_meta(self.number, &detail) {
                    tracing::warn!(
                        issue = %label,
                        number = self.number,
                        error = %detail,
                        "GitHub issue has a malformed shelbi metadata block; \
                         rendering it with empty metadata — fix the fenced block \
                         on github.com",
                    );
                }
                IssueText { id: label, prose, meta: ShelbiMeta::default() }
            }
        }
    }

    /// The prose and settings a write starts from. Refuses a labeled issue
    /// whose block doesn't parse rather than writing defaults over a hand edit.
    fn text_for_write(&self, id: &str) -> Result<(String, ShelbiMeta)> {
        match self.own_text() {
            Some((prose, meta)) => Ok((prose, meta.map_err(|detail| malformed_meta(id, detail))?)),
            None => Ok((self.body.as_deref().unwrap_or_default().trim().to_string(), ShelbiMeta::default())),
        }
    }

    /// The `shelbi:status/<id>` label value, if any.
    fn status_label(&self) -> Option<&str> {
        self.labels
            .iter()
            .find_map(|l| l.name.strip_prefix(STATUS_LABEL_PREFIX))
    }

    /// If this issue is **open on GitHub while still carrying a terminal
    /// `shelbi:status/*` label** — the shape a human makes by reopening a
    /// `done`/`canceled` issue on github.com, or by commenting one back open —
    /// return `(shelbi id, normalized terminal status id)`.
    ///
    /// [`GhIssue::column`] collapses such an issue onto `backlog`, erasing the
    /// stale terminal status downstream, so the reopen has to be captured here
    /// while the raw label is still in hand. The status id is normalized through
    /// [`Column::from_status_id`] so an aliased label (`completed`) is recorded
    /// as `done`. `None` for every other issue. Interpretation only: nothing
    /// here writes to GitHub (decision 7).
    fn reopened_terminal(&self) -> Option<(String, String)> {
        if self.is_closed() {
            return None;
        }
        let col = Column::from_status_id(self.status_label()?);
        if !is_terminal(&col) {
            return None;
        }
        Some((self.resolved_id(), col.into_string()))
    }

    /// Every label name that is NOT a `shelbi:status/*` label — the set to keep
    /// when swapping the status label on a move.
    fn non_status_labels(&self) -> Vec<String> {
        self.labels
            .iter()
            .filter(|l| !l.name.starts_with(STATUS_LABEL_PREFIX))
            .map(|l| l.name.clone())
            .collect()
    }

    /// This issue's id, as the board resolves it ([`GhIssue::read_text`]), so a
    /// number-first `get_raw` can verify a fetched issue against the requested
    /// id (and drop a stale cache/index mapping that no longer names it).
    fn resolved_id(&self) -> String {
        self.read_text().id
    }

    /// The issue's explicit `workflow:` from its metadata block, or `None`
    /// when the block omits it. This is the raw value *before* any default is
    /// applied: a caller that can reach the project config resolves the unset
    /// case through its `default_workflow:` (see
    /// [`GitHubStore::move_workflow_name`]), so the canonical `default` is only
    /// the last-resort fallback rather than the answer for every unset card.
    fn explicit_workflow(&self) -> Option<String> {
        self.read_text().meta.workflow
    }

    /// Map GitHub state + labels onto a shelbi [`Column`]. A closed issue is
    /// always terminal; an open issue takes its status label. An open issue
    /// with **no** `shelbi:status/*` label enters at `initial()` — the
    /// workflow's declared initial status, resolved with project context by the
    /// caller. An issue authored on github.com carries no status label, so
    /// defaulting it to `todo` pre-promoted it into the ready lane and skipped
    /// the user's triage step; it must land at the workflow's entry status
    /// instead (see [`GitHubStore::initial_status_column`]).
    ///
    /// `initial` is a closure, not a value, so only the unlabeled-open arm pays
    /// the workflow load: a labeled or closed issue (the common case) never
    /// touches the config.
    fn column(&self, initial: impl FnOnce() -> Column) -> Column {
        let closed = self.state == "closed";
        match self.status_label() {
            Some(id) => {
                let col = Column::from_status_id(id);
                if closed && !is_terminal(&col) {
                    // A closed issue overrides a stale non-terminal label so it
                    // can never render in an active lane. The status label stays
                    // the authority for a closed *terminal* label (the `else`
                    // arm), so a lagging `state_reason` never flips it back.
                    terminal_from_reason(self.state_reason.as_deref())
                } else if !closed && is_terminal(&col) {
                    // Symmetrically, an open issue overrides a stale terminal
                    // label — the shape a human makes by reopening a done issue
                    // on github.com. It reads as `backlog` for re-triage rather
                    // than staying in a terminal lane; the next Shelbi-initiated
                    // status move repairs the label.
                    Column::backlog()
                } else {
                    col
                }
            }
            None if closed => terminal_from_reason(self.state_reason.as_deref()),
            None => initial(),
        }
    }

    /// Full mapping onto an [`IssueFile`]: native fields plus the parsed fenced
    /// metadata block, with that block stripped from the body prose. The
    /// interpreted `column` is supplied by the caller (via
    /// [`GitHubStore::to_issue_file`]) so an unlabeled-open issue's initial
    /// status is resolved with project context rather than hardcoded here.
    fn into_issue_file(self, column: Column, repo: &str) -> IssueFile {
        let IssueText { id, prose, meta } = self.read_text();
        let home = github_home(repo, self.number);
        // GitHub's native assignee logins — the read-only ownership signal the Zen
        // scan gates on. Distinct from `Issue::assigned_to` (local workspace
        // routing), so it rides on the `IssueFile` wrapper and is never written
        // back to GitHub or into a task's frontmatter.
        let tracker_assignees: Vec<String> =
            self.assignees.into_iter().map(|u| u.login).collect();

        let task = Issue {
            id,
            title: self.title,
            column,
            priority: meta.priority.unwrap_or(0),
            // Workspace routing is ephemeral local state, never read from GitHub.
            assigned_to: None,
            workflow: meta.workflow,
            branch: meta.branch,
            pr: meta.pr,
            depends_on: meta.depends_on,
            prefers_machine: meta.prefers_machine,
            zen: meta.zen,
            launch: meta.launch,
            created_at: self.created_at,
            updated_at: self.updated_at,
            params: meta.params,
        };
        IssueFile {
            task,
            body: prose,
            tracker_assignees,
            home,
        }
    }
}

/// What an issue's labels and text say ([`GhIssue::read_text`]).
struct IssueText {
    id: String,
    prose: String,
    meta: ShelbiMeta,
}

/// One comment object from `GET /repos/{owner}/{repo}/issues/{n}/comments`.
#[derive(Debug, Deserialize)]
struct GhComment {
    id: i64,
    #[serde(default)]
    body: Option<String>,
    created_at: DateTime<Utc>,
    #[serde(default)]
    user: Option<GhUser>,
}

#[derive(Debug, Deserialize)]
struct GhUser {
    login: String,
}

impl GhComment {
    fn into_comment(self) -> IssueComment {
        IssueComment {
            id: self.id.to_string(),
            author: self.user.map(|u| u.login),
            created_at: self.created_at,
            // The single choke point every rendered comment passes through, so
            // the hidden shelbi marker is stripped here and reaches no caller.
            body: strip_comment_marker(&self.body.unwrap_or_default()),
        }
    }
}

/// A fresh hidden marker line for a comment shelbi is about to post
/// (`<!-- shelbi:comment/<16 lowercase hex> -->`). Lets a lost-response create
/// retry recognize its own already-posted comment so it never duplicates it.
pub(crate) fn comment_marker() -> String {
    format!("{COMMENT_MARKER_PREFIX}{:016x} -->", comment_marker_token())
}

/// A 64-bit token for a comment marker, unique enough that two markers never
/// collide within one issue's comment list. Seeded from the sub-second clock and
/// a process-lifetime counter, then run through a SplitMix64 finalizer (the same
/// time-seeded mix pattern [`crate::gh_retry`] uses for jitter) — no new
/// dependency, and no security requirement (a collision only ever risks a
/// missed reconcile, never a wrong match, because the caller also holds the exact
/// marker string it generated).
pub(crate) fn comment_marker_token() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut x = nanos
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(seq.wrapping_mul(0x2545_F491_4F6C_DD1D))
        .wrapping_add(0x1234_5678_9ABC_DEF0);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x
}

/// Remove any hidden `<!-- shelbi:comment/<hex> -->` marker line from a comment
/// body read back from GitHub. A body carrying no marker is returned unchanged
/// (byte-identical), so a human's comment is never reshaped; only a shelbi-posted
/// body — whose marker line, and the blank line separating it, are dropped — is
/// trimmed back to the text shelbi was asked to post.
pub(crate) fn strip_comment_marker(body: &str) -> String {
    if !body.contains(COMMENT_MARKER_PREFIX) {
        return body.to_string();
    }
    let kept: Vec<&str> = body
        .lines()
        .filter(|line| !is_comment_marker_line(line))
        .collect();
    kept.join("\n").trim_end().to_string()
}

/// Whether a single body line is a hidden shelbi comment marker.
fn is_comment_marker_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with(COMMENT_MARKER_PREFIX) && trimmed.ends_with("-->")
}

/// True for the terminal columns (`done` / `canceled`).
fn is_terminal(col: &Column) -> bool {
    *col == Column::done() || *col == Column::canceled()
}

/// The terminal column implied by a closed issue's `state_reason`:
/// `not_planned` → `canceled`, everything else → `done`.
fn terminal_from_reason(reason: Option<&str>) -> Column {
    match reason {
        Some("not_planned") => Column::canceled(),
        _ => Column::done(),
    }
}

/// The GitHub `state_reason` to close an issue with for a terminal target:
/// `canceled` → `not_planned`, `done` → `completed`. `None` for a non-terminal
/// column (which never closes the issue). Round-trips with
/// [`terminal_from_reason`] so a closed issue reads back to the same terminal.
fn terminal_reason(col: &Column) -> Option<&'static str> {
    if *col == Column::canceled() {
        Some("not_planned")
    } else if *col == Column::done() {
        Some("completed")
    } else {
        None
    }
}

/// Whether a state-changing move's `state_reason` reads as applied. A close
/// must carry the reason it asked for (`completed` / `not_planned`). A reopen
/// asks for none, and GitHub answers with `reopened` (older responses, and
/// GitHub Enterprise, send `null`), so either is a reopen that landed: the
/// state and the status label, checked before this, are what prove it.
fn reason_applied(desired: Option<&str>, applied: Option<&str>) -> bool {
    match desired {
        Some(want) => applied == Some(want),
        None => matches!(applied, None | Some("reopened")),
    }
}

/// The full `shelbi:status/<id>` label name for a column.
fn status_label_name(col: &Column) -> String {
    format!("{STATUS_LABEL_PREFIX}{}", col.as_str())
}

/// The `shelbi:id/<…>` anchor label for a shelbi id, kept within GitHub's
/// 50-char label cap.
///
/// A short id (`prefix + id <= 50`) is used verbatim, so a repo already
/// migrated under short ids keeps byte-identical anchors — no churn. A long id
/// is truncated to a [`ID_SLUG_BUDGET`]-byte slug plus a stable 8-hex-char hash
/// (`shelbi:id/<slug>-<hash8>`). The label stays a pure function of the id
/// (recomputable for the server-side `labels=` query without fetching), and two
/// ids sharing their first 31 bytes are disambiguated by the hash. When the
/// label is truncated the authoritative id no longer lives in the label, so the
/// caller carries it in the body metadata block (`ShelbiMeta::id`) for a
/// lossless read-back — see [`id_is_truncated`].
pub(crate) fn id_label(id: &str) -> String {
    if ID_LABEL_PREFIX.len() + id.len() <= GITHUB_LABEL_MAX {
        return format!("{ID_LABEL_PREFIX}{id}");
    }
    let slug = truncate_on_char_boundary(id, ID_SLUG_BUDGET);
    let hash = fnv1a64(id) as u32;
    format!("{ID_LABEL_PREFIX}{slug}-{hash:08x}")
}

/// True when [`id_label`] had to truncate — i.e. the anchor label is no longer
/// the full id and the id must be carried in the body metadata block instead.
fn id_is_truncated(id: &str) -> bool {
    ID_LABEL_PREFIX.len() + id.len() > GITHUB_LABEL_MAX
}

/// The longest prefix of `s` that fits in `max_bytes` without splitting a
/// multi-byte char. Ids are ASCII slugs today, but a char-boundary walk means a
/// hand-authored non-ASCII id truncates cleanly rather than panicking.
fn truncate_on_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// FNV-1a 64-bit hash of `id`. Hand-rolled (not
/// [`std::collections::hash_map::DefaultHasher`], which is explicitly *not*
/// stable across releases) so the same id yields the same anchor label in this
/// build and every future one — the property the round-trip depends on. The
/// caller renders the low 32 bits as 8 hex chars.
fn fnv1a64(id: &str) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET_BASIS;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// A stable label colour (6 hex digits, no `#`) for a managed shelbi label. The
/// stock status labels get distinct hues so the GitHub label list reads as a
/// board; the id anchor and any custom status share a neutral grey. Cosmetic
/// only — nothing keys off the colour.
fn label_color(name: &str) -> &'static str {
    match name {
        "shelbi:status/backlog" => "c5def5",
        "shelbi:status/todo" => "1d76db",
        "shelbi:status/in-progress" => "fbca04",
        "shelbi:status/review" => "d93f0b",
        "shelbi:status/done" => "0e8a16",
        "shelbi:status/canceled" => "6a737d",
        _ => "ededed",
    }
}

/// Build a [`ShelbiMeta`] from a creation spec, stamping the resolved priority.
fn meta_from_new(spec: &NewIssue, priority: u32) -> ShelbiMeta {
    ShelbiMeta {
        // Stamped by the caller (`add`) only when the anchor label is truncated.
        id: None,
        workflow: spec.workflow.clone(),
        branch: spec.branch.clone(),
        pr: spec.pr.clone(),
        depends_on: spec.depends_on.clone(),
        prefers_machine: spec.prefers_machine.clone(),
        priority: Some(priority),
        zen: spec.zen.clone(),
        launch: spec.launch.clone(),
        params: spec.params.clone(),
    }
}

/// The settings as the block's YAML, or `None` when nothing is set.
fn meta_yaml(meta: &ShelbiMeta) -> Option<String> {
    let yaml = yaml_serde::to_string(meta).unwrap_or_default();
    let yaml = yaml.trim();
    // yaml_serde renders a struct with every field skipped as `{}`.
    (!yaml.is_empty() && yaml != "{}").then(|| yaml.to_string())
}

/// Compose an issue body from human `prose` and shelbi `meta`, emitting the
/// fenced `<!-- shelbi:begin -->` … `<!-- shelbi:end -->` block that
/// [`split_shelbi_meta`] reads back. The inverse of that split, so a
/// read-modify-write round-trips: prose is preserved verbatim (trimmed), and an
/// all-empty `meta` emits no block at all rather than an empty fence.
fn build_body(prose: &str, meta: &ShelbiMeta) -> String {
    let prose = prose.trim();
    let Some(yaml) = meta_yaml(meta) else {
        return if prose.is_empty() {
            String::new()
        } else {
            format!("{prose}\n")
        };
    };
    let block = format!("{META_BEGIN}\n```yaml\n{yaml}\n```\n{META_END}\n");
    if prose.is_empty() {
        block
    } else {
        format!("{prose}\n\n{block}")
    }
}

/// Parse a single JSON object (a `gh api` write response) into `T`. Unlike
/// [`parse_jsonl`], the write endpoints return one object, not a `--jq '.[]'`
/// stream.
fn parse_json_object<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T> {
    serde_json::from_str(text.trim())
        .map_err(|e| Error::Other(format!("gh returned unparseable JSON: {e}")))
}

/// The shelbi-only fields carried in the fenced `<!-- shelbi:begin -->` block.
/// Every field is optional; unknown keys flatten into `params`, mirroring
/// [`Issue::params`] so a newer binary's fields survive an older read.
#[derive(Debug, Default, Deserialize, Serialize)]
struct ShelbiMeta {
    /// The authoritative shelbi id, carried here only when the `shelbi:id/*`
    /// anchor label had to be truncated to fit GitHub's 50-char cap (a short id
    /// round-trips through the label alone, so it is omitted). It counts only
    /// when the label is the one it shortens to — see [`GhIssue::read_text`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    /// The issue's pull-request record: number and URL, written once by
    /// `open_pr` ([`Issue::pr`]). The metadata block rather than GitHub's own
    /// PR link: a link exists only for a PR that says `Closes #n`, which would
    /// also close the issue on merge, behind the workflow's back. Parsed
    /// tolerantly like the frontmatter's: a hand-edited value must not turn the
    /// whole block "malformed", which refuses every write to the issue.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "shelbi_core::deserialize_issue_pr"
    )]
    pr: Option<IssuePr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prefers_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    priority: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zen: Option<IssueZenConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<IssueLaunchConfig>,
    #[serde(flatten, default)]
    params: BTreeMap<String, yaml_serde::Value>,
}

/// Split an issue body into `(prose, metadata)`: the fenced shelbi block is
/// removed from the returned prose and parsed as YAML into [`ShelbiMeta`]. The
/// metadata half is a `Result` so the two callers can diverge on a broken
/// hand-edit (decision 6, 2026-09-14): a body with **no** real block is ordinary
/// plain prose and yields `Ok(default)`; a body whose real block is present but
/// unrecoverable — unparseable inner YAML, or a real `begin` with no matching
/// `<!-- shelbi:end -->` — yields `Err(<parse detail>)`. Write paths `?` that
/// `Err` into [`Error::MalformedIssueMetadata`] rather than clobbering the
/// human's edit with defaults; read paths warn once and fall back to
/// [`ShelbiMeta::default`]. Prose is always returned intact, so a read still
/// renders the card.
///
/// Only a block in the exact shape [`build_body`] writes counts as "real": the
/// begin marker alone on its own line, immediately followed by a ```` ```yaml ````
/// fence, a closing ```` ``` ````, and the end marker alone on its own line right
/// after it. A marker *mentioned* in the prose — inline code, inside a fenced
/// code block, or mid-line — is not alone on a top-level line (or sits inside a
/// documentation fence we track and skip), so it is left in the prose untouched
/// and never parsed. When several real blocks exist, the **last** one wins, since
/// `build_body` always appends its block at the very end of the body; everything
/// else (including earlier real-looking blocks) stays in the prose verbatim.
fn split_shelbi_meta(body: &str) -> (String, std::result::Result<ShelbiMeta, String>) {
    let scan = scan_meta_block(body);
    if let Some((start, end, inner)) = scan.last_complete {
        // Prose = everything before the block + everything after it, trimmed so a
        // stripped trailing block doesn't leave a double blank gap.
        let prose = format!("{}{}", &body[..start], &body[end..]);
        return (prose.trim().to_string(), parse_meta_yaml(&inner));
    }
    if scan.saw_unterminated {
        // A real-block attempt (begin alone on its own line, immediately followed
        // by a ```yaml fence) that never completed. Leave the body untouched, but
        // report the failure so a write refuses rather than dropping the orphan
        // marker into the prose and emitting a second block after it.
        return (
            body.trim().to_string(),
            Err(format!(
                "`{META_BEGIN}` marker with no matching `{META_END}`"
            )),
        );
    }
    // No real block (and no broken attempt): ordinary plain prose, never a
    // failure — even if the prose quotes the markers.
    (body.trim().to_string(), Ok(ShelbiMeta::default()))
}

/// Outcome of scanning a body for the shelbi metadata block.
#[derive(Default)]
struct MetaScan {
    /// The byte span `[start, end)` of the last well-shaped block and its inner
    /// YAML (the text between the fences), when one was found.
    last_complete: Option<(usize, usize, String)>,
    /// A real-block attempt was found but never completed (no closing fence, or a
    /// closing fence with no end marker after it). Only consulted when no complete
    /// block exists — a complete block always wins.
    saw_unterminated: bool,
}

/// Line-scan `body` for the metadata block, fence-aware so marker mentions inside
/// a documentation code fence are skipped rather than parsed. Returns the span of
/// the **last** well-shaped block (begin / ```yaml / ``` / end), and whether any
/// real-block attempt was left unterminated. See [`split_shelbi_meta`].
fn scan_meta_block(body: &str) -> MetaScan {
    // State of the scan. Markers are only recognized at `Top` (fence depth 0);
    // `Doc` swallows an unrelated documentation code fence so a marker quoted
    // inside it is ignored. The block's own `begin` / `yaml` / `end` shape is
    // tracked by the remaining states.
    enum St {
        Top,
        Doc { fence: char, len: usize },
        SawBegin,
        InYaml { ystart: usize },
        SawClose { ystart: usize, yend: usize },
    }

    // Transition from a top-level line: open the block on a lone begin marker,
    // or enter a documentation fence. Everything else stays top-level prose.
    fn top_transition(t: &str) -> St {
        if t == META_BEGIN {
            St::SawBegin
        } else if let Some((fence, len)) = fence_open(t) {
            St::Doc { fence, len }
        } else {
            St::Top
        }
    }

    let mut scan = MetaScan::default();
    let mut st = St::Top;
    // Byte offset of the begin line of the block currently being parsed.
    let mut begin_byte = 0usize;
    let mut offset = 0usize;

    for raw in body.split_inclusive('\n') {
        let ls = offset;
        let le = offset + raw.len();
        offset = le;
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let t = line.trim();

        st = match st {
            St::Top => {
                let next = top_transition(t);
                if matches!(next, St::SawBegin) {
                    begin_byte = ls;
                }
                next
            }
            St::Doc { fence, len } => {
                if is_fence_close(t, fence, len) {
                    St::Top
                } else {
                    St::Doc { fence, len }
                }
            }
            St::SawBegin => {
                if t == "```yaml" {
                    St::InYaml { ystart: le }
                } else {
                    // Begin not immediately followed by a ```yaml fence: it is a
                    // prose mention, not a real block. Re-handle this line as
                    // top-level (it may itself start a block or a doc fence).
                    let next = top_transition(t);
                    if matches!(next, St::SawBegin) {
                        begin_byte = ls;
                    }
                    next
                }
            }
            St::InYaml { ystart } => {
                if is_fence_close(t, '`', 3) {
                    St::SawClose { ystart, yend: ls }
                } else {
                    St::InYaml { ystart }
                }
            }
            St::SawClose { ystart, yend } => {
                if t == META_END {
                    scan.last_complete = Some((begin_byte, le, body[ystart..yend].to_string()));
                    St::Top
                } else {
                    // Closing fence with no end marker right after it: a broken
                    // real block. Re-handle this line as top-level.
                    scan.saw_unterminated = true;
                    let next = top_transition(t);
                    if matches!(next, St::SawBegin) {
                        begin_byte = ls;
                    }
                    next
                }
            }
        };
    }

    // A block left mid-parse at EOF (begin + ```yaml never closed, or closed but
    // no end marker) is an unterminated real block. A lone begin with no ```yaml
    // (SawBegin) or an unterminated doc fence (Doc) is just prose.
    if matches!(st, St::InYaml { .. } | St::SawClose { .. }) {
        scan.saw_unterminated = true;
    }

    scan
}

/// If `t` opens a code fence, return its `(fence_char, run_length)`. A fence
/// opener is a run of at least three ```` ``` ```` or `~~~` at the line start;
/// an info string (e.g. `yaml`) may follow. Used to detect and skip
/// documentation fences so marker mentions inside them are not parsed.
fn fence_open(t: &str) -> Option<(char, usize)> {
    for fence in ['`', '~'] {
        let len = t.chars().take_while(|&c| c == fence).count();
        if len >= 3 {
            return Some((fence, len));
        }
    }
    None
}

/// Whether `t` closes a fence opened with `fence` × `len`: a line of nothing but
/// the same fence character, at least as long as the opener (CommonMark: a
/// closing fence carries no info string).
fn is_fence_close(t: &str, fence: char, len: usize) -> bool {
    let run = t.chars().count();
    run >= len && run >= 3 && t.chars().all(|c| c == fence)
}

/// The refusal of a write to an issue whose settings block can't be read: the
/// id names the issue to fix.
fn malformed_meta(id: &str, detail: String) -> Error {
    Error::MalformedIssueMetadata { id: id.to_string(), detail }
}

/// `text` with every settings block in it turned into plain text: the opening
/// marker is replaced, so the block still reads as written and is never taken
/// for the one about to be written after it. `Err` for a block that never ends,
/// which would swallow what follows.
fn retire_meta_blocks(text: &str) -> std::result::Result<String, String> {
    let mut text = text.to_string();
    loop {
        let scan = scan_meta_block(&text);
        let Some((start, end, _)) = scan.last_complete else {
            return if scan.saw_unterminated {
                Err(format!("`{META_BEGIN}` marker with no matching `{META_END}`"))
            } else {
                Ok(text)
            };
        };
        let block = text[start..end].replacen(META_BEGIN, META_RETIRED, 1);
        text.replace_range(start..end, &block);
    }
}

/// Parse the inner YAML of a shelbi block into [`ShelbiMeta`]. [`scan_meta_block`]
/// hands over the text already stripped of its ```` ```yaml ```` / ```` ``` ````
/// fences, but [`strip_code_fence`] is applied defensively so a stray fence line
/// never leaks into the YAML. Returns `Err(<yaml_serde message>)` on a parse
/// failure so the caller can surface the reason — a write refuses, a read warns
/// and falls back to defaults. An empty block is a clean default, not a failure.
fn parse_meta_yaml(inner: &str) -> std::result::Result<ShelbiMeta, String> {
    let yaml = strip_code_fence(inner);
    if yaml.trim().is_empty() {
        return Ok(ShelbiMeta::default());
    }
    yaml_serde::from_str(&yaml).map_err(|e| e.to_string())
}

/// Strip a leading ```` ```yaml ```` / ```` ``` ```` fence and its closing
/// ```` ``` ```` from a block, returning the inner YAML. Lines outside a fence
/// are kept, so a block written without a fence still parses as raw YAML.
fn strip_code_fence(inner: &str) -> String {
    let trimmed = inner.trim();
    let mut lines: Vec<&str> = trimmed.lines().collect();
    if lines.first().is_some_and(|l| l.trim_start().starts_with("```")) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim() == "```") {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) use crate::tracker_sim::github::rest_to_graphql;

    /// Build a store whose `gh` runner dispatches on the endpoint path in the
    /// args, returning canned JSONL. `issues_json` answers the issues endpoint;
    /// `comments_json` answers any `/comments` endpoint. A GraphQL call (the
    /// reworked `get`/`fetch`/`search` path) is answered from `issues_json`
    /// reshaped by [`rest_to_graphql`].
    fn store_with(
        issues_json: &'static str,
        comments_json: &'static str,
    ) -> GitHubStore {
        GitHubStore::with_runner("owner/repo", move |args| {
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, issues_json));
            }
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if path.contains("/comments") {
                Ok(comments_json.to_string())
            } else {
                Ok(issues_json.to_string())
            }
        })
    }

    #[test]
    fn a_failure_reads_in_a_persons_words() {
        let parked = rate_limited_park_error("gh", &["api", "graphql"], 1_700_000_500);
        let at = DateTime::from_timestamp(1_700_000_500, 0)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string();
        assert_eq!(gh_failure_reason(&parked), format!("GitHub's rate limit is spent until {at}"));
        let dead = unreachable_park_error("gh", &["api", "graphql"], 1_700_000_500);
        assert_eq!(gh_failure_reason(&dead), "Can't reach GitHub");
        let refused = Error::Command {
            cmd: "gh api graphql".to_string(),
            status: "exit status: 1".to_string(),
            stderr: "\ngh: Pull request review thread line must be part of the diff\n".to_string(),
        };
        assert_eq!(gh_failure_reason(&refused), "Pull request review thread line must be part of the diff");
        let no_login = Error::MissingIssueTrackerAuth {
            backend: "github",
            checked: String::new(),
            token_file: "t".to_string(),
            fix: String::new(),
        };
        assert_eq!(gh_failure_reason(&no_login), "No GitHub login here: run gh auth login");
        assert_eq!(gh_failure_reason(&Error::GhNotFound), "Couldn't find gh, the GitHub CLI");
    }

    #[test]
    fn the_diff_views_read_is_named_in_the_request_log() {
        assert_eq!(graphql_caller(&["api", "graphql", "-f", "query=query ShelbiDiffPr($n: Int!) { x }"]), "diff-pr");
    }

    #[test]
    fn rate_limited_park_error_round_trips_through_the_shared_classifiers() {
        // The short-circuit error a parked read returns must be indistinguishable
        // to every downstream classifier from the live 403 it stands in for:
        // classified as a rate limit, and carrying the reset it is parked until.
        let err = rate_limited_park_error("gh", &["api", "repos/owner/repo/issues"], 1_700_000_500);
        assert!(
            crate::gh_retry::is_rate_limit_error(&err),
            "a parked read must classify as rate-limited"
        );
        assert_eq!(
            crate::gh_retry::rate_limit_reset_epoch(&err, 1_700_000_000),
            Some(1_700_000_500),
            "the reset epoch must be recoverable from the parked error"
        );
    }

    #[test]
    fn http_response_body_splits_off_the_header_block() {
        // CRLF-separated (real gh --include output).
        assert_eq!(
            http_response_body("HTTP/2.0 200 OK\r\nx-ratelimit-reset: 5\r\n\r\n{\"ok\":true}"),
            "{\"ok\":true}"
        );
        // LF-separated.
        assert_eq!(
            http_response_body("HTTP/2.0 200 OK\nx-ratelimit-reset: 5\n\n{\"ok\":true}"),
            "{\"ok\":true}"
        );
        // No header block (a plain body): returned unchanged so it still parses.
        assert_eq!(http_response_body("{\"ok\":true}"), "{\"ok\":true}");
    }

    #[test]
    fn rate_limit_probe_parses_the_core_reset_from_the_body() {
        let body = r#"{"resources":{"core":{"limit":5000,"remaining":0,"reset":1700000123},"graphql":{"remaining":42}}}"#;
        let probe: RateLimitProbe = serde_json::from_str(body).unwrap();
        assert_eq!(probe.resources.core.reset, Some(1_700_000_123));
    }

    #[test]
    fn list_maps_labels_body_and_orders_the_board() {
        let _home = HomeGuard::new("list-maps-labels");
        // Two issues: one in-progress with a full metadata block, one closed.
        let issues = r#"{"number":7,"title":"Do the thing","body":"Prose here.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\nbranch: jlong/do-thing\ndepends_on: [other]\nprefers_machine: hub\npriority: 3\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/do-thing"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}
{"number":4,"title":"Old task","body":"done body","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/old-task"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");

        let board = store.list().unwrap();
        assert_eq!(board.len(), 2);

        // Board order: in-progress sorts before done.
        assert_eq!(board[0].task.id, "do-thing");
        assert_eq!(board[1].task.id, "old-task");

        let first = &board[0];
        assert_eq!(first.task.column, Column::in_progress());
        assert_eq!(first.task.title, "Do the thing");
        assert_eq!(first.task.workflow.as_deref(), Some("app"));
        assert_eq!(first.task.branch.as_deref(), Some("jlong/do-thing"));
        assert_eq!(first.task.depends_on, vec!["other".to_string()]);
        assert_eq!(first.task.prefers_machine.as_deref(), Some("hub"));
        assert_eq!(first.task.priority, 3);
        // Assignment is never read from GitHub.
        assert_eq!(first.task.assigned_to, None);
        // The fenced block is stripped from the prose.
        assert_eq!(first.body, "Prose here.");
        assert!(!first.body.contains("shelbi:begin"));

        // Closed + completed → done.
        assert_eq!(board[1].task.column, Column::done());
    }

    #[test]
    fn list_maps_rest_assignees_onto_tracker_assignees() {
        let _home = HomeGuard::new("rest-assignees");
        // GitHub's REST issues endpoint returns `assignees: [{login, …}]`; the
        // mapping lifts the logins onto `IssueFile::tracker_assignees` (the Zen
        // ownership signal) while leaving `assigned_to` (local routing) untouched.
        let issues = r#"{"number":7,"title":"Mine","body":"","state":"open","assignees":[{"login":"octocat"},{"login":"hubot"}],"labels":[{"name":"shelbi:id/mine"},{"name":"shelbi:status/backlog"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}
{"number":8,"title":"Nobody","body":"","state":"open","assignees":[],"labels":[{"name":"shelbi:id/nobody"},{"name":"shelbi:status/backlog"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");

        let board = store.list().unwrap();
        let mine = board.iter().find(|tf| tf.task.id == "mine").expect("mine");
        assert_eq!(mine.tracker_assignees, vec!["octocat".to_string(), "hubot".to_string()]);
        // Tracker assignees are never confused with local workspace routing.
        assert_eq!(mine.task.assigned_to, None);
        let nobody = board.iter().find(|tf| tf.task.id == "nobody").expect("nobody");
        assert!(nobody.tracker_assignees.is_empty());
    }

    #[test]
    fn closed_not_planned_is_canceled_and_overrides_a_stale_label() {
        let _home = HomeGuard::new("closed-not-planned");
        // Closed with a stale non-terminal status label → terminal wins.
        let issues = r#"{"number":9,"title":"Abandoned","body":"","state":"closed","state_reason":"not_planned","labels":[{"name":"shelbi:id/abandoned"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");
        let board = store.list().unwrap();
        assert_eq!(board[0].task.column, Column::canceled());
    }

    #[test]
    fn open_issue_without_status_label_enters_at_the_workflow_initial_status() {
        let _home = HomeGuard::new("open-issue-without");
        // An open issue with no `shelbi:status/*` label (a github.com-authored
        // card) enters at the workflow's initial status, not a hardcoded `todo`
        // that would skip triage. With no project config on disk the workflow
        // resolution falls back to the built-in default, whose initial status is
        // `backlog` — still triage, never the pre-promoted `todo`.
        let issues = r#"{"number":1,"title":"Fresh","body":"hi","state":"open","labels":[{"name":"shelbi:id/fresh"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");
        let board = store.list().unwrap();
        assert_eq!(board[0].task.column, Column::backlog());
        assert_ne!(board[0].task.column, Column::todo());
    }

    #[test]
    fn issue_without_id_label_falls_back_to_number() {
        let _home = HomeGuard::new("issue-without-id");
        let issues = r#"{"number":42,"title":"Unmigrated","body":"body","state":"open","labels":[],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");
        let board = store.list().unwrap();
        assert_eq!(board[0].task.id, "42");
    }

    #[test]
    fn pull_requests_are_filtered_out() {
        let _home = HomeGuard::new("pull-requests-are");
        let issues = r#"{"number":1,"title":"A real issue","body":"","state":"open","labels":[{"name":"shelbi:id/real"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}
{"number":2,"title":"A PR","body":"","state":"open","labels":[],"pull_request":{"url":"https://x"},"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");
        let board = store.list().unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].task.id, "real");
    }

    /// A store whose `gh` runner records every call (space-joined) and answers
    /// any issues query with `issues_json`. Returns the store and the shared
    /// call log so a test can assert the exact `-f state=…` each read path
    /// sends.
    fn recording_reader(
        issues_json: &'static str,
    ) -> (GitHubStore, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, issues_json));
            }
            Ok(issues_json.to_string())
        });
        (store, calls)
    }

    /// The `gh api` issues-list calls recorded so far (a GET on the issues
    /// endpoint, excluding per-issue comment fetches).
    fn issues_list_calls(calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("repos/owner/repo/issues") && !c.contains("/comments"))
            .cloned()
            .collect()
    }

    #[test]
    fn list_in_status_requests_state_open_for_non_terminal() {
        let _home = HomeGuard::new("list-in-status");
        // Every non-terminal status is served from the open issues alone — one
        // `state=open` list call, never the six-page `state=all` history.
        for col in [
            Column::backlog(),
            Column::todo(),
            Column::in_progress(),
            Column::review(),
        ] {
            let (store, calls) = recording_reader("");
            store.list_in_status(&col).unwrap();
            let list_calls = issues_list_calls(&calls);
            assert_eq!(list_calls.len(), 1, "{col}: exactly one list call");
            let call = &list_calls[0];
            assert!(call.contains("state=open"), "{col}: {call}");
            assert!(!call.contains("state=all"), "{col} must not sweep all: {call}");
            assert!(
                !call.contains("state=closed"),
                "{col} must not request closed: {call}"
            );
        }
    }

    #[test]
    fn list_in_status_requests_state_closed_for_terminal() {
        let _home = HomeGuard::new("list-in-status");
        // The terminal lanes (`done`/`canceled`) are history — they read the
        // closed issues, never `state=all`, never `state=open`.
        for col in [Column::done(), Column::canceled()] {
            let (store, calls) = recording_reader("");
            store.list_in_status(&col).unwrap();
            let list_calls = issues_list_calls(&calls);
            assert_eq!(list_calls.len(), 1, "{col}: exactly one list call");
            let call = &list_calls[0];
            assert!(call.contains("state=closed"), "{col}: {call}");
            assert!(!call.contains("state=all"), "{col} must not sweep all: {call}");
            assert!(
                !call.contains("state=open"),
                "{col} must not request open: {call}"
            );
        }
    }

    #[test]
    fn list_open_requests_state_open() {
        let _home = HomeGuard::new("list-open-requests");
        let (store, calls) = recording_reader("");
        store.list_open().unwrap();
        let list_calls = issues_list_calls(&calls);
        assert_eq!(list_calls.len(), 1);
        assert!(list_calls[0].contains("state=open"), "{}", list_calls[0]);
        assert!(!list_calls[0].contains("state=all"), "{}", list_calls[0]);
    }

    #[test]
    fn list_keeps_the_full_state_all_sweep() {
        let _home = HomeGuard::new("list-keeps-the");
        // `list` still carries its full-history contract for migrate / reconcile
        // callers — the one path that requests every issue.
        let (store, calls) = recording_reader("");
        store.list().unwrap();
        let list_calls = issues_list_calls(&calls);
        assert_eq!(list_calls.len(), 1);
        assert!(list_calls[0].contains("state=all"), "{}", list_calls[0]);
    }

    /// The home every GitHub read stamps on `owner/repo#<n>`.
    fn gh_home(n: i64) -> crate::IssueHome {
        crate::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some(format!("#{n}")),
            url: Some(format!("https://github.com/owner/repo/issues/{n}")),
            rank: None,
        }
    }

    #[test]
    fn every_read_path_says_the_issue_lives_on_github_with_its_number_and_url() {
        let _home = HomeGuard::new("home-every-read");
        let issues = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let store = store_with(issues, "");
        let reads: Vec<(&str, Vec<IssueFile>)> = vec![
            ("list", store.list().unwrap()),
            ("list_open", store.list_open().unwrap()),
            ("list_in_status", store.list_in_status(&Column::todo()).unwrap()),
            ("list_state", store.list_state().unwrap().into_issues()),
            ("get", store.get("t").unwrap().into_iter().collect()),
            ("fetch_many", store.fetch_many(&["t"]).unwrap()),
            ("fetch_many_partial", store.fetch_many_partial(&["t"]).unwrap().0),
        ];
        for (path, read) in reads {
            assert_eq!(read.len(), 1, "{path}");
            assert_eq!(read[0].home, gh_home(7), "{path}");
        }

        let older = Cursor::at("2026-08-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap());
        let (changes, _) = store.poll_changes(&older).unwrap();
        let upserted: Vec<&IssueFile> = changes
            .iter()
            .filter_map(|c| match c {
                IssueChange::Upserted(tf) => Some(&**tf),
                _ => None,
            })
            .collect();
        assert_eq!(upserted.len(), 1);
        assert_eq!(upserted[0].home, gh_home(7), "poll_changes");
    }

    #[test]
    fn get_returns_the_matching_issue_and_none_for_missing() {
        let _home = HomeGuard::new("get-returns-the");
        let issues = r#"{"number":7,"title":"Do the thing","body":"prose","state":"open","labels":[{"name":"shelbi:id/do-thing"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The runner returns the issue for any issues query; for the "missing"
        // case we return an empty result. GraphQL reads (the reworked `get`) are
        // reshaped from the same JSON.
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            let has_missing = args.iter().any(|a| a.contains("shelbi:id/missing"));
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, if has_missing { "" } else { issues }));
            }
            if has_missing {
                Ok(String::new())
            } else {
                Ok(issues.to_string())
            }
        });

        let got = store.get("do-thing").unwrap().expect("issue exists");
        assert_eq!(got.task.id, "do-thing");
        assert_eq!(got.task.column, Column::review());
        assert_eq!(got.body, "prose");

        assert!(store.get("missing").unwrap().is_none());
    }

    #[test]
    fn a_github_board_migrates_onto_linear_with_its_comments() {
        use crate::linear_store::tests::Sim;
        use crate::{apply_issue_migration, plan_issue_migration_mapped, LinearStore, MigrationControls};
        let _home = HomeGuard::new("gh-to-linear");
        std::fs::create_dir_all(crate::project_dir("p").unwrap()).unwrap();
        crate::linear_store::clear_linear_caches_for_test();
        let issues = r#"{"number":7,"title":"Login fails","body":"Steps to reproduce.","state":"open","labels":[{"name":"shelbi:id/login-fails"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}
{"number":8,"title":"Old idea","body":"Never mind.","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/old-idea"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let comments = r#"{"id":100,"body":"Repro'd on main.","created_at":"2026-08-01T01:00:00Z","user":{"login":"alice"}}"#;
        // A label search (`labels=shelbi:id/<id>`) answers only its issue.
        let from = GitHubStore::with_runner("owner/repo", move |args| {
            let label = args.iter().find_map(|a| a.strip_prefix("labels=")).map(|l| format!("\"{l}\""));
            let matching: String = issues
                .lines()
                .filter(|l| label.as_ref().is_none_or(|lb| l.contains(lb.as_str())))
                .collect::<Vec<_>>()
                .join("\n");
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, &matching));
            }
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            Ok(if path.contains("/comments") { comments.to_string() } else { matching })
        });
        let sim = Sim::new();
        let to = LinearStore::with_client("p", shelbi_core::LinearConnection::for_team("ENG"), sim.client());

        let targets = to.status_columns().unwrap();
        let plan = plan_issue_migration_mapped(&from, &to, Some(&targets), &|c: &Column| c.category()).unwrap();
        let mut ids: Vec<&str> = plan.to_migrate.iter().map(|tf| tf.task.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["login-fails", "old-idea"]);
        assert!(sim.w().issues.is_empty(), "the plan is a dry run");

        let mut noop = |_: usize, _: usize, _: &Issue| {};
        let mut controls = MigrationControls::silent(&mut noop);
        controls.comments_from = Some(&from);
        apply_issue_migration(&to, &plan, &mut controls).unwrap();

        let board = to.list().unwrap();
        let login = board.iter().find(|tf| tf.task.id == "login-fails").expect("migrated");
        assert_eq!(login.task.title, "Login fails");
        assert!(login.body.contains("Steps to reproduce."), "{:?}", login.body);
        assert_eq!(login.task.column.as_str(), "in-review", "review → the team's review state");
        let old = board.iter().find(|tf| tf.task.id == "old-idea").expect("migrated");
        assert_eq!(old.task.column, Column::done(), "closed history lands closed");
        let copied = to.list_comments("login-fails").unwrap();
        assert_eq!(copied.len(), 1);
        assert!(copied[0].body.starts_with("> Migrated comment by @alice"), "{:?}", copied[0].body);
        assert!(copied[0].body.ends_with("Repro'd on main."), "{:?}", copied[0].body);

        // Re-running finds both by their Shelbi ids.
        let replan = plan_issue_migration_mapped(&from, &to, Some(&targets), &|c: &Column| c.category()).unwrap();
        assert!(replan.is_empty(), "{:?}", replan.to_migrate);
    }

    #[test]
    fn list_comments_reads_live_and_orders_by_creation() {
        let _home = HomeGuard::new("list-comments-live");
        let issues = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let comments = r#"{"id":100,"body":"first","created_at":"2026-08-01T01:00:00Z","user":{"login":"alice"}}
{"id":101,"body":"second","created_at":"2026-08-01T02:00:00Z","user":{"login":"bob"}}"#;
        let store = store_with(issues, comments);

        let got = store.list_comments("t").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].body, "first");
        assert_eq!(got[0].author.as_deref(), Some("alice"));
        assert_eq!(got[0].id, "100");
        assert_eq!(got[1].body, "second");
        assert_eq!(got[1].author.as_deref(), Some("bob"));
    }

    #[test]
    fn list_comments_for_missing_issue_is_empty() {
        let _home = HomeGuard::new("list-comments-missing");
        let store = GitHubStore::with_runner("owner/repo", |_args| Ok(String::new()));
        assert!(store.list_comments("nope").unwrap().is_empty());
    }

    #[test]
    fn unreachable_tracker_surfaces_a_command_error_not_stale_data() {
        let _home = HomeGuard::new("unreachable-tracker");
        let store = GitHubStore::with_runner("owner/repo", |args| {
            Err(Error::Command {
                cmd: format!("gh {}", args.join(" ")),
                status: "exit status: 1".to_string(),
                stderr: "could not resolve host: api.github.com".to_string(),
            })
        });
        let err = store.list().unwrap_err();
        match err {
            Error::Command { stderr, .. } => assert!(stderr.contains("could not resolve host")),
            other => panic!("expected Error::Command, got {other:?}"),
        }
    }

    #[test]
    fn body_without_a_meta_block_is_all_prose() {
        // No `<!-- shelbi:begin -->` marker at all: ordinary plain prose, a clean
        // `Ok(default)` — never a failure, never a warning.
        let (prose, meta) = split_shelbi_meta("Just a plain description.\n");
        assert_eq!(prose, "Just a plain description.");
        let meta = meta.expect("plain prose is not a parse failure");
        assert!(meta.workflow.is_none());
        assert_eq!(meta.priority, None);
    }

    #[test]
    fn malformed_meta_block_reads_as_absent_metadata() {
        // Under decision 6 an unrecoverable block is no longer silently absent:
        // the prose is returned intact (so a read still renders the card), but the
        // metadata half is an `Err` a write refuses on. Both unrecoverable shapes
        // qualify — unparseable inner YAML, and an unterminated `begin` marker.
        let unterminated = "Prose\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\n";
        let (prose, meta) = split_shelbi_meta(unterminated);
        assert!(prose.contains("Prose"));
        let err = meta.expect_err("an unterminated marker must surface a parse error");
        assert!(
            err.contains(META_END),
            "the detail names the missing end marker: {err}"
        );

        let bad_yaml =
            "Prose\n\n<!-- shelbi:begin -->\n```yaml\n: not valid: : :\n```\n<!-- shelbi:end -->";
        let (prose, meta) = split_shelbi_meta(bad_yaml);
        assert!(prose.contains("Prose"));
        assert!(
            meta.is_err(),
            "unparseable inner YAML must surface a parse error"
        );
    }

    #[test]
    fn meta_block_carries_unknown_keys_into_params() {
        let body = "P\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\nfeature: auth-rewrite\n```\n<!-- shelbi:end -->";
        let (_prose, meta) = split_shelbi_meta(body);
        let meta = meta.expect("a well-formed block parses");
        assert_eq!(meta.workflow.as_deref(), Some("app"));
        assert_eq!(
            meta.params.get("feature").and_then(|v| v.as_str()),
            Some("auth-rewrite")
        );
    }

    #[test]
    fn meta_block_carries_the_review_path() {
        let body = "P\n\n<!-- shelbi:begin -->\n```yaml\nreview_path: /settings?tab=billing#plan\n```\n<!-- shelbi:end -->";
        let (_prose, meta) = split_shelbi_meta(body);
        let meta = meta.expect("a well-formed block parses");
        assert_eq!(
            meta.params
                .get(shelbi_core::ISSUE_REVIEW_PATH_KEY)
                .and_then(|v| v.as_str()),
            Some("/settings?tab=billing#plan")
        );
    }

    #[test]
    fn prose_quoting_the_markers_parses_the_real_trailing_block() {
        // The #1385 shape: a bullet quotes both markers in inline code, then the
        // real block Shelbi appends at the end carries `workflow` + `depends_on`.
        // The inline mentions are not alone on a top-level line, so the real
        // trailing block parses cleanly with no warning (decision: match only
        // `build_body`'s exact shape, take the last block).
        let body = "Docs for the GitHub integration.\n\n\
             - Shelbi wraps metadata between `<!-- shelbi:begin -->` and \
             `<!-- shelbi:end -->`.\n\n\
             <!-- shelbi:begin -->\n```yaml\nworkflow: task\ndepends_on:\n\
             - other-task\n```\n<!-- shelbi:end -->\n";
        let (prose, meta) = split_shelbi_meta(body);
        let meta = meta.expect("the real trailing block parses with no warning");
        assert_eq!(meta.workflow.as_deref(), Some("task"));
        assert_eq!(meta.depends_on, vec!["other-task".to_string()]);
        // The inline-code mentions stay in the prose, markers and all.
        assert!(prose.contains("`<!-- shelbi:begin -->`"));
        assert!(prose.contains("`<!-- shelbi:end -->`"));
        // The real block is stripped: the only occurrence of a bare begin marker
        // line left in the prose would be the mention, which is inline, not bare.
        assert!(!prose.contains("\n<!-- shelbi:begin -->\n"));

        // A read-modify-write round-trips: writing the (unchanged) prose + meta
        // back leaves the quoted markers intact and emits exactly one real block.
        let rewritten = build_body(&prose, &meta);
        assert!(rewritten.contains("`<!-- shelbi:begin -->`"));
        assert!(rewritten.contains("`<!-- shelbi:end -->`"));
        assert_eq!(
            rewritten.matches("\n```yaml\n").count(),
            1,
            "exactly one real block is re-emitted, not a duplicate"
        );
        let (_prose2, meta2) = split_shelbi_meta(&rewritten);
        let meta2 = meta2.expect("the rewritten body still round-trips");
        assert_eq!(meta2.workflow.as_deref(), Some("task"));
        assert_eq!(meta2.depends_on, vec!["other-task".to_string()]);
    }

    #[test]
    fn markers_inside_a_documentation_fence_are_left_in_the_prose() {
        // A fenced code block (4-backtick outer, so the inner ```yaml does not
        // close it) demonstrates the block shape, and a real block follows. The
        // fenced example is skipped — markers inside a doc fence are never parsed —
        // and the real trailing block wins.
        let body = "Here is what Shelbi writes:\n\n\
             ````\n<!-- shelbi:begin -->\n```yaml\nworkflow: example\n```\n\
             <!-- shelbi:end -->\n````\n\n\
             <!-- shelbi:begin -->\n```yaml\nworkflow: real\n```\n<!-- shelbi:end -->\n";
        let (prose, meta) = split_shelbi_meta(body);
        let meta = meta.expect("the real block after the doc fence parses");
        assert_eq!(meta.workflow.as_deref(), Some("real"));
        // The documented example (including its markers) stays in the prose.
        assert!(prose.contains("workflow: example"));
        assert!(prose.contains("````"));

        // Mid-line mention: a marker embedded in a sentence is likewise prose.
        let midline = "The begin marker <!-- shelbi:begin --> starts the block.\n\n\
             <!-- shelbi:begin -->\n```yaml\nworkflow: mid\n```\n<!-- shelbi:end -->\n";
        let (prose, meta) = split_shelbi_meta(midline);
        let meta = meta.expect("the real block parses despite the mid-line mention");
        assert_eq!(meta.workflow.as_deref(), Some("mid"));
        assert!(prose.contains("The begin marker <!-- shelbi:begin --> starts"));
    }

    #[test]
    fn several_real_blocks_take_the_last_one() {
        // `build_body` always appends its block at the very end, so when more than
        // one well-shaped block exists the last one is authoritative; earlier ones
        // stay in the prose verbatim.
        let body = "<!-- shelbi:begin -->\n```yaml\nworkflow: stale\n```\n\
             <!-- shelbi:end -->\n\nMore prose.\n\n\
             <!-- shelbi:begin -->\n```yaml\nworkflow: current\n```\n<!-- shelbi:end -->\n";
        let (prose, meta) = split_shelbi_meta(body);
        let meta = meta.expect("a body with two blocks parses the last");
        assert_eq!(meta.workflow.as_deref(), Some("current"));
        // The earlier block is not re-parsed, but its text survives in the prose.
        assert!(prose.contains("workflow: stale"));
    }

    #[test]
    fn poll_changes_watermark_surfaces_later_edits_and_comments() {
        let _home = HomeGuard::new("poll-changes-watermark");
        // Issue updated_at 2026-08-02; a first poll from start reports nothing
        // and sets the high-water mark there.
        let issues = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let store = store_with(issues, "[]");

        let (changes, cursor) = store.poll_changes(&Cursor::start()).unwrap();
        assert!(changes.is_empty());
        assert_eq!(
            cursor.watermark(),
            Some("2026-08-02T00:00:00Z".parse::<DateTime<Utc>>().unwrap())
        );

        // Now poll against an *older* cursor: the issue's updated_at is past it,
        // so it surfaces as an upsert, and its post-cursor comment as CommentAdded.
        let older = Cursor::at("2026-08-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap());
        let comments = r#"{"id":100,"body":"new comment","created_at":"2026-08-01T18:00:00Z","user":{"login":"alice"}}"#;
        let store = store_with(issues, comments);
        let (changes, _cursor) = store.poll_changes(&older).unwrap();

        let upserts = changes
            .iter()
            .filter(|c| matches!(c, IssueChange::Upserted(_)))
            .count();
        let comment_adds: Vec<_> = changes
            .iter()
            .filter_map(|c| match c {
                IssueChange::CommentAdded { issue_id, comment } => Some((issue_id, comment)),
                _ => None,
            })
            .collect();
        assert_eq!(upserts, 1);
        assert_eq!(comment_adds.len(), 1);
        assert_eq!(comment_adds[0].0, "t");
        assert_eq!(comment_adds[0].1.body, "new comment");
    }

    #[test]
    fn poll_changes_scopes_the_query_with_the_since_watermark() {
        let _home = HomeGuard::new("poll-changes-scopes");
        // A recording runner captures every `gh` call so we can assert the
        // `since=` watermark is (a) absent on a cold first poll and (b) present
        // on both the issues query and the per-touched-issue comments query on a
        // warm poll — the rate-limit-respecting `since=` scoping (plan D3).
        let issues = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let comments = r#"{"id":100,"body":"new comment","created_at":"2026-08-01T18:00:00Z","user":{"login":"alice"}}"#;
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            Ok(if path.contains("/comments") { comments } else { issues }.to_string())
        });

        // Cold poll: no watermark, so no `since=` scoping — the whole board is
        // listed once to seed the high-water mark.
        let (_changes, cursor) = store.poll_changes(&Cursor::start()).unwrap();
        {
            let calls = calls.lock().unwrap();
            let issues_call = calls
                .iter()
                .find(|c| c.contains("repos/owner/repo/issues") && !c.contains("/comments"))
                .expect("issues list call");
            assert!(!issues_call.contains("since="), "cold poll must not scope: {issues_call}");
        }

        // Warm poll against an older cursor: the issue's updated_at (2026-08-02)
        // is past it, so it surfaces — and both the issues query and the comments
        // query carry the exact `since=<watermark>` param.
        calls.lock().unwrap().clear();
        let older = Cursor::at("2026-08-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap());
        let (_changes, _next) = store.poll_changes(&older).unwrap();
        let calls = calls.lock().unwrap();
        let issues_call = calls
            .iter()
            .find(|c| c.contains("repos/owner/repo/issues") && !c.contains("/comments"))
            .expect("issues list call");
        assert!(
            issues_call.contains("since=2026-08-01T12:00:00+00:00"),
            "warm poll must scope issues: {issues_call}"
        );
        let comments_call = calls
            .iter()
            .find(|c| c.contains("/comments"))
            .expect("comments call");
        assert!(
            comments_call.contains("since=2026-08-01T12:00:00+00:00"),
            "warm poll must scope comments: {comments_call}"
        );

        // The cursor advanced to the issue's updated_at high-water mark.
        assert_eq!(
            cursor.watermark(),
            Some("2026-08-02T00:00:00Z".parse::<DateTime<Utc>>().unwrap())
        );
    }

    // --- write path ----------------------------------------------------------

    type Calls = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// A store whose `gh` runner records every call (space-joined) and answers
    /// reads from canned JSON: `by_id_json` for a `get`-by-id lookup (an issues
    /// GET carrying a `labels=shelbi:id/…` filter), `list_json` for a plain
    /// issues list, `labels_json` for a `GET .../labels`, `[]` for comments.
    /// Every mutating call (`POST` / `PATCH` / `PUT`) echoes `write_json`.
    fn recording_store(
        by_id_json: &'static str,
        list_json: &'static str,
        labels_json: &'static str,
        write_json: &'static str,
    ) -> (GitHubStore, Calls) {
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            // The id→number resolution half (`search_number` / `get_raw_by_number`)
            // stays GraphQL; answer it from the same single-issue JSON the REST
            // `get_raw` path returns.
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, by_id_json));
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                return Ok(write_json.to_string());
            }
            let path = args
                .iter()
                .find(|a| a.contains("repos/"))
                .copied()
                .unwrap_or("");
            if path.ends_with("/labels") {
                return Ok(labels_json.to_string());
            }
            if path.contains("/comments") {
                return Ok(String::new());
            }
            // `get`'s REST single-issue conditional GET (`.../issues/<n>`, a bare
            // number, no `labels=` filter): answer with the single issue.
            let segs: Vec<&str> = path.split('/').collect();
            let is_single_issue = segs.len() >= 2
                && segs[segs.len() - 2] == "issues"
                && !segs[segs.len() - 1].is_empty()
                && segs[segs.len() - 1].bytes().all(|b| b.is_ascii_digit());
            if is_single_issue {
                return Ok(by_id_json.to_string());
            }
            let by_id = args.iter().any(|a| a.contains("labels=shelbi:id/"));
            Ok(if by_id { by_id_json } else { list_json }.to_string())
        });
        (store, calls)
    }

    /// Seed a global project YAML for `test-project` (the name every
    /// `recording_store` binds to) under the active `SHELBI_HOME`, so
    /// `move_workflow_name`'s `load_project` can resolve `default_workflow:`.
    /// When `default_workflow` is `Some`, scaffold that workflow too — else
    /// `load_project` rejects a configured default whose YAML is missing.
    fn seed_test_project(default_workflow: Option<&str>) {
        let dir = crate::projects_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let dw = default_workflow
            .map(|w| format!("default_workflow: {w}\n"))
            .unwrap_or_default();
        let yaml = format!(
            "repo: /tmp/test-project\n\
             {dw}\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: hub\n    kind: local\n    work_dir: /tmp\n"
        );
        std::fs::write(dir.join("test-project.yaml"), yaml).unwrap();
        if let Some(w) = default_workflow {
            let path = crate::workflow_path("test-project", w).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let wf_yaml = shelbi_core::scaffold::default_workflow_yaml()
                .unwrap()
                .replacen("name: default", &format!("name: {w}"), 1);
            std::fs::write(path, wf_yaml).unwrap();
        }
    }

    /// Every call that swaps a status label or opens/closes the issue. Used by
    /// the terminal / reopen assertions.
    fn call_containing<'a>(calls: &'a [String], needles: &[&str]) -> Option<&'a String> {
        calls
            .iter()
            .find(|c| needles.iter().all(|n| c.contains(n)))
    }

    #[test]
    fn add_creates_issue_with_anchor_labels_and_meta_block() {
        let _home = HomeGuard::new("add-creates-issue");
        // Fresh repo: the id lookup and the column list are both empty, and no
        // labels exist yet.
        let created = r#"{"number":10,"title":"Do the thing","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let (store, calls) = recording_store("", "", "", created);

        let mut spec = NewIssue::new("do-thing", "Do the thing", Column::todo(), "Prose body");
        spec.workflow = Some("app".into());
        spec.branch = Some("jlong/do-thing".into());
        let issue = store.add(spec).unwrap();
        assert_eq!(issue.id, "do-thing");
        assert_eq!(issue.priority, 0); // appended to an empty column
        assert_eq!(
            issue.created_at,
            "2026-08-03T00:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );

        let calls = calls.lock().unwrap();
        // The status label set is auto-created (todo among the stock set).
        assert!(call_containing(
            &calls,
            &["-X POST", "repos/owner/repo/labels", "name=shelbi:status/todo"]
        )
        .is_some());
        // The create carries both anchor labels and a metadata block.
        let create = call_containing(&calls, &["-X POST", "repos/owner/repo/issues", "title=Do the thing"])
            .expect("issue create POST");
        assert!(create.contains("labels[]=shelbi:id/do-thing"));
        assert!(create.contains("labels[]=shelbi:status/todo"));
        assert!(create.contains("workflow: app"));
        assert!(create.contains("branch: jlong/do-thing"));
        assert!(create.contains("priority: 0"));
        assert!(create.contains("Prose body"));
        assert!(create.contains(META_BEGIN));
    }

    #[test]
    fn add_assigns_the_new_issue_to_the_authenticated_user() {
        let _home = HomeGuard::new("add-assigns-viewer");
        // No board index yet (fresh project), so the create resolves the login via
        // a live `gh api user` read and sends it as `assignees[]`, keeping the work
        // Shelbi files Zen-eligible.
        let created = r#"{"number":10,"title":"Do the thing","body":"","state":"open","labels":[],"assignees":[{"login":"octocat"}],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let joined = args.join(" ");
            // The authenticated-user identity read (`gh api user --jq .login`).
            if args.contains(&"user") && !joined.contains("repos/") {
                return Ok("octocat\n".to_string());
            }
            // The dup-check id search finds no existing issue.
            if args.contains(&"graphql") {
                return Ok(
                    r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#.to_string(),
                );
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                // The create POST (and label-create POSTs) echo the created issue.
                return Ok(created.to_string());
            }
            // All GET reads (column list, labels) come back empty.
            Ok(String::new())
        });

        let spec = NewIssue::new("do-thing", "Do the thing", Column::todo(), "Prose body");
        store.add(spec).unwrap();

        let calls = calls.lock().unwrap();
        // `gh api user` was consulted for the login.
        assert!(
            call_containing(&calls, &["api", "user"]).is_some(),
            "expected a `gh api user` identity read: {calls:?}"
        );
        // The create POST carries the viewer login as a native assignee.
        let create =
            call_containing(&calls, &["-X POST", "repos/owner/repo/issues", "title=Do the thing"])
                .expect("issue create POST");
        assert!(
            create.contains("assignees[]=octocat"),
            "create POST must assign the authenticated user: {create}"
        );
    }

    // ---- tracker ownership: the shared dispatch gate over a fake GitHub ----

    /// A `github` tracker config for the ownership tests.
    fn ownership_cfg() -> shelbi_core::IssueTrackerConfig {
        shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        }
    }

    /// A fake GitHub serving one issue (`issue`, REST-shaped), authenticated as
    /// `login` (empty = unresolvable), whose add-assignees POST answers
    /// `after_claim`. Records every call.
    fn ownership_store(
        issue: &'static str,
        login: &'static str,
        after_claim: &'static str,
    ) -> (GitHubStore, Calls) {
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            let joined = args.join(" ");
            rec.lock().unwrap().push(joined.clone());
            if args.contains(&"user") && !joined.contains("repos/") {
                return Ok(format!("{login}\n"));
            }
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, issue));
            }
            if joined.contains("/assignees") {
                return Ok(after_claim.to_string());
            }
            Ok(issue.to_string())
        });
        (store, calls)
    }

    const MINE: &str = r#"{"number":7,"title":"Mine","body":"","state":"open","assignees":[{"login":"octocat"}],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
    const THEIRS: &str = r#"{"number":7,"title":"Theirs","body":"","state":"open","assignees":[{"login":"alice"}],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
    const NOBODYS: &str = r#"{"number":7,"title":"Nobody's","body":"","state":"open","assignees":[],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
    const CLAIMED: &str = r#"{"number":7,"title":"Theirs","body":"","state":"open","assignees":[{"login":"alice"},{"login":"octocat"}],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;

    fn gate_for(issue: &'static str, login: &'static str, take: bool) -> (std::result::Result<crate::ownership::Claim, String>, Vec<String>) {
        let (store, calls) = ownership_store(issue, login, CLAIMED);
        let tf = store.get("t").unwrap().expect("issue t");
        let out = crate::ownership::ensure_owned_for_dispatch("gp", &ownership_cfg(), &store, &tf, take);
        let calls = calls.lock().unwrap().clone();
        (out, calls)
    }

    #[test]
    fn dispatch_gate_passes_the_users_own_issue() {
        let _home = HomeGuard::new("own-gate-mine");
        let (out, calls) = gate_for(MINE, "octocat", false);
        assert_eq!(out, Ok(crate::ownership::Claim::AlreadyMine));
        assert!(call_containing(&calls, &["/assignees"]).is_none(), "no claim write: {calls:?}");
    }

    #[test]
    fn dispatch_gate_refuses_someone_elses_issue_naming_the_assignee() {
        let _home = HomeGuard::new("own-gate-theirs");
        let (out, calls) = gate_for(THEIRS, "octocat", false);
        let err = out.unwrap_err();
        assert!(err.contains("assigned to @alice"), "{err}");
        assert!(err.contains("not to you (@octocat)"), "{err}");
        assert!(err.contains("shelbi issue start t --take"), "{err}");
        assert!(call_containing(&calls, &["/assignees"]).is_none(), "never claims unasked: {calls:?}");
    }

    #[test]
    fn dispatch_gate_refuses_an_unassigned_issue() {
        let _home = HomeGuard::new("own-gate-nobody");
        let err = gate_for(NOBODYS, "octocat", false).0.unwrap_err();
        assert!(err.contains("not assigned to anyone"), "{err}");
    }

    #[test]
    fn dispatch_gate_fails_closed_when_the_login_is_unknown() {
        let _home = HomeGuard::new("own-gate-nologin");
        // Even the issue assigned to `octocat` is refused: with no resolvable
        // login there's no proving it is the user's.
        let err = gate_for(MINE, "", false).0.unwrap_err();
        assert!(err.contains("login could not be resolved"), "{err}");
        // And `--take` can't claim it either.
        let err = gate_for(NOBODYS, "", true).0.unwrap_err();
        assert!(err.contains("can't take"), "{err}");
    }

    fn gate_with_rules(
        issue: &'static str,
        rules: shelbi_core::AgentRules,
    ) -> (std::result::Result<crate::ownership::Claim, String>, Vec<String>) {
        let (store, calls) = ownership_store(issue, "octocat", CLAIMED);
        let tf = store.get("t").unwrap().expect("issue t");
        let cfg = shelbi_core::IssueTrackerConfig { agent_rules: rules, ..ownership_cfg() };
        let out = crate::ownership::ensure_owned_for_dispatch("gp", &cfg, &store, &tf, false);
        let calls = calls.lock().unwrap().clone();
        (out, calls)
    }

    #[test]
    fn assigned_only_on_refuses_an_unassigned_issue_naming_the_rule() {
        let _home = HomeGuard::new("own-rule-on");
        let (out, calls) = gate_with_rules(NOBODYS, shelbi_core::AgentRules::default());
        let err = out.unwrap_err();
        assert!(err.contains("not assigned to anyone"), "{err}");
        assert!(err.contains("\"Only work on issues assigned to me\""), "{err}");
        assert!(call_containing(&calls, &["/assignees"]).is_none(), "{calls:?}");
        // A teammate's refusal isn't about the rule.
        let err = gate_with_rules(THEIRS, shelbi_core::AgentRules::default()).0.unwrap_err();
        assert!(!err.contains("agent rule"), "{err}");
    }

    #[test]
    fn assigned_only_off_claims_an_unassigned_issue_on_start_but_not_a_teammates() {
        let _home = HomeGuard::new("own-rule-off");
        let off = shelbi_core::AgentRules { assigned_only: false, ..Default::default() };
        let (out, calls) = gate_with_rules(NOBODYS, off);
        assert_eq!(out, Ok(crate::ownership::Claim::Took { login: "octocat".into() }));
        let claim = call_containing(&calls, &["-X POST", "repos/owner/repo/issues/7/assignees"])
            .expect("starting it assigns it");
        assert!(claim.contains("assignees[]=octocat"), "{claim}");
        // A teammate's issue is still refused, and never claimed.
        let (out, calls) = gate_with_rules(THEIRS, off);
        assert!(out.unwrap_err().contains("assigned to @alice"));
        assert!(call_containing(&calls, &["/assignees"]).is_none(), "{calls:?}");
        // The user's own passes untouched.
        assert_eq!(gate_with_rules(MINE, off).0, Ok(crate::ownership::Claim::AlreadyMine));
    }

    #[test]
    fn take_assigns_the_issue_to_the_user_then_passes() {
        let _home = HomeGuard::new("own-gate-take");
        let (out, calls) = gate_for(THEIRS, "octocat", true);
        assert_eq!(out, Ok(crate::ownership::Claim::Took { login: "octocat".into() }));
        let claim = call_containing(&calls, &["-X POST", "repos/owner/repo/issues/7/assignees"])
            .expect("add-assignees POST");
        assert!(claim.contains("assignees[]=octocat"), "{claim}");
    }

    #[test]
    fn take_refused_by_the_tracker_starts_nothing() {
        let _home = HomeGuard::new("own-gate-take-refused");
        // GitHub drops an assignee the account may not assign: the POST answers
        // the issue unchanged, so the take fails instead of starting it.
        let (store, _calls) = ownership_store(NOBODYS, "octocat", NOBODYS);
        let tf = store.get("t").unwrap().unwrap();
        let err =
            crate::ownership::ensure_owned_for_dispatch("gp", &ownership_cfg(), &store, &tf, true)
                .unwrap_err();
        assert!(err.contains("did not assign `t` to @octocat"), "{err}");
    }

    #[test]
    fn create_warns_when_the_tracker_drops_the_assignee() {
        let _home = HomeGuard::new("own-create-dropped");
        // The create sends `assignees[]=octocat`, but GitHub answers with no
        // assignee (the account can't assign): the create lands, and the
        // shared creation check produces a warning naming the claim.
        let created = r#"{"number":10,"title":"T","body":"","state":"open","labels":[],"assignees":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            let joined = args.join(" ");
            if args.contains(&"user") && !joined.contains("repos/") {
                return Ok("octocat\n".to_string());
            }
            if args.contains(&"graphql") {
                return Ok(
                    r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#.to_string(),
                );
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                return Ok(created.to_string());
            }
            Ok(String::new())
        });
        let added = store
            .add_with_assignees(NewIssue::new("do-thing", "T", Column::todo(), "b"))
            .expect("the create still succeeds");
        let (issue, assignees) = (added.issue, added.tracker_assignees);
        assert!(assignees.is_empty());
        let warning =
            crate::ownership::creation_warning(&ownership_cfg(), &store, &issue.id, &assignees)
                .expect("a warning");
        assert!(warning.contains("did not assign it to @octocat"), "{warning}");
        assert!(warning.contains("--take"), "{warning}");
        // An issue that did land assigned to the user needs no warning.
        assert!(crate::ownership::creation_warning(
            &ownership_cfg(),
            &store,
            &issue.id,
            &["octocat".to_string()]
        )
        .is_none());
    }

    #[test]
    fn event_owner_tokens_come_from_the_board_index() {
        let home = HomeGuard::new("own-event-token");
        let projects = crate::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("gp.yaml"),
            "name: gp\nrepo: /tmp/gp\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/gp\n\
             workspaces:\n  - { name: dev, machine: local, runner: claude }\n\
             issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n",
        )
        .unwrap();
        let card = |id: &str, assignees: &[&str]| {
            let mut tf = idx_issue(id, "todo", "2026-01-01T00:00:00Z");
            tf.tracker_assignees = assignees.iter().map(|s| s.to_string()).collect();
            // As every store stamps what it read from the tracker.
            tf.home = crate::IssueHome::Tracker {
                backend: shelbi_core::IssueTrackerBackend::Github,
                identifier: None,
                url: None,
                rank: None,
            };
            tf
        };
        let index = crate::BoardIndex {
            settings: Default::default(),
            board: vec![card("mine", &["octocat"]), card("theirs", &["alice", "bob"]), card("nobody", &[])],
            numbers: std::collections::BTreeMap::new(),
            fetched_at: chrono::Utc::now().to_rfc3339(),
            stale: false,
            remaining: None,
            reset: None,
            rest_fallback: false,
            interval_secs: None,
            repo: Some(crate::github_board_repo("owner/repo")),
            schema_version: crate::BOARD_INDEX_SCHEMA_VERSION,
            last_cold_read: None,
            viewer_login: Some("octocat".into()),
            rules_fingerprint: None,
            matched: Default::default(),
            held: Default::default(),
            left: Default::default(),
            rule_notices: Vec::new(),
            rules: Vec::new(),
            rules_resolution: None,
            facts: Default::default(),
            read_strategy: None,
            shared_ids: Default::default(),
        };
        crate::write_board_index("gp", &index).unwrap();
        let token = |id| crate::ownership::event_owner_token("gp", id);
        assert_eq!(token("mine").as_deref(), Some("me"));
        assert_eq!(token("theirs").as_deref(), Some("other:alice,bob"));
        assert_eq!(token("nobody").as_deref(), Some("unassigned"));
        // An issue the open index doesn't carry gets no token.
        assert_eq!(token("missing"), None);
        // Nor does a local issue (kept off the tracker): it is always the
        // user's, which a line with no `owner=` already says.
        std::fs::create_dir_all(crate::project_dir("gp").unwrap()).unwrap();
        crate::save_task("gp", &idx_issue("scratch", "todo", "2026-01-01T00:00:00Z").task, "").unwrap();
        assert_eq!(token("scratch"), None);

        // With "Only work on issues assigned to me" off, an unassigned line
        // says starting it claims it; `owner=` itself is unchanged.
        let yaml = std::fs::read_to_string(projects.join("gp.yaml")).unwrap();
        std::fs::write(projects.join("gp.yaml"), format!("{yaml}  agent_rules:\n    assigned_only: false\n"))
            .unwrap();
        assert_eq!(token("nobody").as_deref(), Some("unassigned claim=on_start"));
        assert_eq!(token("mine").as_deref(), Some("me"));
        assert_eq!(token("theirs").as_deref(), Some("other:alice,bob"));
        assert_eq!(
            crate::ownership::gate_from_index("gp", &ownership_cfg()).unwrap(),
            crate::OwnershipGate::RequireAssignee("octocat".into())
        );
        drop(home);
    }

    #[test]
    fn add_creates_unassigned_when_the_login_cannot_be_resolved() {
        let _home = HomeGuard::new("add-no-login");
        // No board index and `gh api user` returns nothing (unauthenticated /
        // offline): the create still lands, just without an assignee — it simply
        // won't be Zen-eligible until assigned. Never fail the create over this.
        let created = r#"{"number":10,"title":"T","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let joined = args.join(" ");
            if args.contains(&"user") && !joined.contains("repos/") {
                return Ok(String::new()); // no identity resolvable
            }
            if args.contains(&"graphql") {
                return Ok(
                    r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#.to_string(),
                );
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                return Ok(created.to_string());
            }
            Ok(String::new())
        });

        let spec = NewIssue::new("do-thing", "Do the thing", Column::todo(), "Prose body");
        // The create succeeds despite the unresolved login.
        store.add(spec).expect("create should not fail when the login is unresolvable");

        let calls = calls.lock().unwrap();
        let create =
            call_containing(&calls, &["-X POST", "repos/owner/repo/issues", "title=Do the thing"])
                .expect("issue create POST");
        assert!(
            !create.contains("assignees[]="),
            "no assignee should be sent when the login is unresolvable: {create}"
        );
    }

    #[test]
    fn add_retries_a_secondary_rate_limit_on_the_create_and_completes() {
        let _home = HomeGuard::new("add-retries-a");
        // The issue-create POST is rate-limited once (403 secondary limit with a
        // Retry-After), then succeeds. With a no-wait retry policy the `add`
        // still lands, exercising the store's retry seam end to end.
        use std::sync::atomic::{AtomicU32, Ordering};
        let created = r#"{"number":10,"title":"T","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let create_posts = std::sync::Arc::new(AtomicU32::new(0));
        let counter = create_posts.clone();
        let sleep: std::sync::Arc<dyn Fn(std::time::Duration) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let notify: std::sync::Arc<dyn Fn(&crate::gh_retry::RetryNotice) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let policy = crate::gh_retry::RetryPolicy::for_test(5, sleep, notify);
        let store = GitHubStore::with_runner_and_policy("owner/repo", policy, move |args| {
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if method == "POST" && path.ends_with("/issues") {
                // First create attempt is throttled; the retry succeeds.
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "HTTP 403: You have exceeded a secondary rate limit.\nRetry-After: 1".into(),
                    });
                }
                return Ok(created.to_string());
            }
            if method != "GET" {
                return Ok("{}".to_string());
            }
            // All reads (dup check, column list, labels) come back empty.
            Ok(String::new())
        });

        let issue = store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .unwrap();
        assert_eq!(issue.id, "do-thing");
        assert_eq!(create_posts.load(Ordering::SeqCst), 2, "create was retried once");
    }

    #[test]
    fn add_does_not_retry_a_terminal_validation_error_on_the_create() {
        let _home = HomeGuard::new("add-does-not");
        // A 422 validation failure on the create is terminal — `add` fails after
        // exactly one create attempt, never spinning on a permanent error.
        use std::sync::atomic::{AtomicU32, Ordering};
        let create_posts = std::sync::Arc::new(AtomicU32::new(0));
        let counter = create_posts.clone();
        let sleep: std::sync::Arc<dyn Fn(std::time::Duration) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let notify: std::sync::Arc<dyn Fn(&crate::gh_retry::RetryNotice) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let policy = crate::gh_retry::RetryPolicy::for_test(5, sleep, notify);
        let store = GitHubStore::with_runner_and_policy("owner/repo", policy, move |args| {
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if method == "POST" && path.ends_with("/issues") {
                counter.fetch_add(1, Ordering::SeqCst);
                return Err(Error::Command {
                    cmd: "gh api ...".into(),
                    status: "exit status: 1".into(),
                    stderr: "HTTP 422: Validation Failed\ninvalid field".into(),
                });
            }
            if method != "GET" {
                return Ok("{}".to_string());
            }
            Ok(String::new())
        });

        assert!(store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .is_err());
        assert_eq!(create_posts.load(Ordering::SeqCst), 1, "no retry on a 422");
    }

    /// The full label set a fresh `add("do-thing", todo)` needs, as JSONL, so the
    /// label bootstrap issues no `POST .../labels` and the create tests can count
    /// the create POST alone.
    const CREATE_TEST_LABELS: &str = r#"{"name":"shelbi:id/do-thing"}
{"name":"shelbi:status/backlog"}
{"name":"shelbi:status/todo"}
{"name":"shelbi:status/in-progress"}
{"name":"shelbi:status/review"}
{"name":"shelbi:status/done"}
{"name":"shelbi:status/canceled"}"#;

    /// A `(read, write, create)` policy triple wired the way `new()` routes them,
    /// with no real waiting: reads and creates fail fast (one attempt), writes
    /// retry. The create policy classifies an unknown outcome as terminal.
    fn create_test_policies() -> (
        crate::gh_retry::RetryPolicy,
        crate::gh_retry::RetryPolicy,
        crate::gh_retry::RetryPolicy,
    ) {
        let noop_sleep: std::sync::Arc<dyn Fn(std::time::Duration) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let notify: std::sync::Arc<dyn Fn(&crate::gh_retry::RetryNotice) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let read = crate::gh_retry::RetryPolicy::for_test_reads(1, noop_sleep.clone(), notify.clone());
        let write = crate::gh_retry::RetryPolicy::for_test(5, noop_sleep.clone(), notify.clone());
        let create = crate::gh_retry::RetryPolicy::for_test_creates(5, noop_sleep, notify);
        (read, write, create)
    }

    #[test]
    fn add_does_not_replay_a_create_on_a_connection_error_and_surfaces_unknown_outcome() {
        let _home = HomeGuard::new("add-create-conn-unknown");
        // A connection-level failure on the issue-create POST is a genuinely
        // unknown outcome: the create is attempted exactly once (never replayed),
        // and when the reconcile read shows the write did not land the caller sees
        // a typed unknown-outcome error naming `shelbi issue show <id>`.
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let posts = std::sync::Arc::new(AtomicU32::new(0));
        let posted = std::sync::Arc::new(AtomicBool::new(false));
        let (pc, pf) = (posts.clone(), posted.clone());
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
                if path.ends_with("/labels") {
                    return Ok(if method == "GET" { CREATE_TEST_LABELS } else { "{}" }.to_string());
                }
                if method == "POST" && path.ends_with("/issues") {
                    pc.fetch_add(1, Ordering::SeqCst);
                    pf.store(true, Ordering::SeqCst);
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "error connecting to api.github.com:443".into(),
                    });
                }
                // Every read (dup check, priority list, reconcile label search)
                // comes back empty → the create is seen as not landed.
                Ok(String::new())
            },
        );

        let err = store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .unwrap_err();
        assert_eq!(posts.load(Ordering::SeqCst), 1, "create attempted exactly once, never replayed");
        assert!(err.is_unknown_write_outcome(), "typed unknown-outcome, not Command: {err:?}");
        assert!(!matches!(err, Error::Command { .. }));
        let msg = err.to_string();
        assert!(msg.contains("shelbi issue show do-thing"), "names the recovery command: {msg}");
        assert!(msg.contains("may or may not"), "states the outcome is unknown: {msg}");
    }

    #[test]
    fn add_reconciles_a_landed_create_after_an_unknown_outcome() {
        let _home = HomeGuard::new("add-create-landed");
        // An HTTP 502 after the request went out is an unknown outcome, but the
        // reconcile read finds the `shelbi:id/*`-anchored issue → the create is
        // treated as having landed and `add` returns it, with no second POST.
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let posts = std::sync::Arc::new(AtomicU32::new(0));
        let posted = std::sync::Arc::new(AtomicBool::new(false));
        let (pc, pf) = (posts.clone(), posted.clone());
        let landed = r#"{"number":42,"title":"Do the thing","body":"","state":"open","labels":[{"name":"shelbi:id/do-thing"}],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
                if path.ends_with("/labels") {
                    return Ok(if method == "GET" { CREATE_TEST_LABELS } else { "{}" }.to_string());
                }
                if method == "POST" && path.ends_with("/issues") {
                    pc.fetch_add(1, Ordering::SeqCst);
                    pf.store(true, Ordering::SeqCst);
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "HTTP 502: Bad Gateway".into(),
                    });
                }
                // The reconcile id-label search finds the issue once the POST has
                // (unknowably) landed; every earlier read is empty.
                let is_id_search = args.iter().any(|a| a.contains("labels=shelbi:id/"));
                if is_id_search && pf.load(Ordering::SeqCst) {
                    return Ok(landed.to_string());
                }
                Ok(String::new())
            },
        );

        let issue = store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .expect("reconcile found the landed create");
        assert_eq!(issue.id, "do-thing");
        assert_eq!(posts.load(Ordering::SeqCst), 1, "no second create attempt");
    }

    #[test]
    fn add_returns_unknown_outcome_when_the_reconcile_read_also_fails() {
        let _home = HomeGuard::new("add-create-reconcile-fails");
        // The create's outcome is unknown AND the single reconcile read itself
        // fails, so the question stays unsettled: a typed unknown-outcome error,
        // still after exactly one create POST.
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let posts = std::sync::Arc::new(AtomicU32::new(0));
        let posted = std::sync::Arc::new(AtomicBool::new(false));
        let (pc, pf) = (posts.clone(), posted.clone());
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
                if path.ends_with("/labels") {
                    return Ok(if method == "GET" { CREATE_TEST_LABELS } else { "{}" }.to_string());
                }
                if method == "POST" && path.ends_with("/issues") {
                    pc.fetch_add(1, Ordering::SeqCst);
                    pf.store(true, Ordering::SeqCst);
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "error connecting to api.github.com:443".into(),
                    });
                }
                let is_id_search = args.iter().any(|a| a.contains("labels=shelbi:id/"));
                if is_id_search && pf.load(Ordering::SeqCst) {
                    // The reconcile read fails too.
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "error connecting to api.github.com:443".into(),
                    });
                }
                Ok(String::new())
            },
        );

        let err = store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .unwrap_err();
        assert_eq!(posts.load(Ordering::SeqCst), 1, "create attempted exactly once");
        assert!(err.is_unknown_write_outcome(), "unsettled reconcile → unknown-outcome: {err:?}");
    }

    #[test]
    fn a_transient_patch_still_retries_under_the_write_policy() {
        let _home = HomeGuard::new("patch-retries");
        // A replay-safe desired-state write (a `PATCH`, here `set_state`) that
        // fails transiently still retries under the production write policy — the
        // create knob touches only the two replay-unsafe creates. Routed through
        // the same three-policy set `new()` uses, so a misroute onto the create
        // policy (which would surface unknown-outcome after one attempt) fails it.
        use std::sync::atomic::{AtomicU32, Ordering};
        let patches = std::sync::Arc::new(AtomicU32::new(0));
        let pc = patches.clone();
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                if method == "PATCH" {
                    if pc.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Err(Error::Command {
                            cmd: "gh api ...".into(),
                            status: "exit status: 1".into(),
                            stderr: "HTTP 502: Bad Gateway".into(),
                        });
                    }
                    return Ok("{}".to_string());
                }
                Ok(String::new())
            },
        );
        store.set_state(10, "closed", Some("completed")).unwrap();
        assert_eq!(patches.load(Ordering::SeqCst), 2, "the PATCH retried once and completed");
    }

    #[test]
    fn list_under_the_primary_rate_limit_fails_fast_without_retrying() {
        let _home = HomeGuard::new("list-primary-rate-limit");
        // A read (`GET`) under the exhausted primary limit — `API rate limit
        // exceeded`, which `gh` reports with no Retry-After — must return Err
        // after exactly one attempt and never sleep, so a board read is never
        // blocked for minutes behind backoff.
        use std::sync::atomic::{AtomicU32, Ordering};
        let get_calls = std::sync::Arc::new(AtomicU32::new(0));
        let counter = get_calls.clone();
        let slept = std::sync::Arc::new(AtomicU32::new(0));
        let sleep_counter = slept.clone();
        let read_sleep: std::sync::Arc<dyn Fn(std::time::Duration) + Send + Sync> =
            std::sync::Arc::new(move |_| {
                sleep_counter.fetch_add(1, Ordering::SeqCst);
            });
        let notify: std::sync::Arc<dyn Fn(&crate::gh_retry::RetryNotice) + Send + Sync> =
            std::sync::Arc::new(|_| {});
        let read_policy = crate::gh_retry::RetryPolicy::for_test_reads(2, read_sleep, notify.clone());
        let write_policy =
            crate::gh_retry::RetryPolicy::for_test(5, std::sync::Arc::new(|_| {}), notify.clone());
        let create_policy =
            crate::gh_retry::RetryPolicy::for_test_creates(5, std::sync::Arc::new(|_| {}), notify);
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read_policy,
            write_policy,
            create_policy,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                assert_eq!(method, "GET", "list issues only a GET");
                counter.fetch_add(1, Ordering::SeqCst);
                Err(Error::Command {
                    cmd: "gh api ...".into(),
                    status: "exit status: 1".into(),
                    stderr: "HTTP 403: API rate limit exceeded for user ID 1.".into(),
                })
            },
        );

        assert!(store.list().is_err());
        assert_eq!(get_calls.load(Ordering::SeqCst), 1, "read is not retried");
        assert_eq!(slept.load(Ordering::SeqCst), 0, "read never sleeps on a hintless limit");
    }

    #[test]
    fn add_rejects_a_duplicate_id() {
        let _home = HomeGuard::new("add-rejects-dup");
        let existing = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/do-thing"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(existing, existing, "", "{}");
        assert!(store
            .add(NewIssue::new("do-thing", "T", Column::todo(), "b"))
            .is_err());
    }

    #[test]
    fn add_into_a_terminal_status_closes_the_issue() {
        let _home = HomeGuard::new("add-into-a");
        let created = r#"{"number":11,"title":"Done thing","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let (store, calls) = recording_store("", "", "", created);
        store
            .add(NewIssue::new("done-thing", "Done thing", Column::done(), "b"))
            .unwrap();
        let calls = calls.lock().unwrap();
        assert!(call_containing(
            &calls,
            &["-X PATCH", "repos/owner/repo/issues/11", "state=closed", "state_reason=completed"]
        )
        .is_some());
    }

    #[test]
    fn move_status_swaps_the_label_and_closes_on_a_terminal_target() {
        let _home = HomeGuard::new("move-swaps");
        // In-progress issue with a workflow in its meta block.
        let issue = r#"{"number":7,"title":"T","body":"P\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // What the verified PATCH returns: label swapped to done, issue closed
        // as completed, id anchor preserved.
        let after = r#"{"number":7,"title":"T","body":"P","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);

        let mv = store
            .move_status("t", &Column::done(), "accept")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.from, Column::in_progress());
        assert_eq!(mv.to, Column::done());
        assert_eq!(mv.workflow, "app");

        let calls = calls.lock().unwrap();
        // One verified PATCH carries the full label set, state, and reason — not
        // the old label-then-state pair.
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("PATCH issue");
        // New status applied, old status dropped, id anchor preserved.
        assert!(patch.contains("labels[]=shelbi:status/done"));
        assert!(patch.contains("labels[]=shelbi:id/t"));
        assert!(!patch.contains("shelbi:status/in-progress"));
        // Terminal target closes the issue as completed.
        assert!(patch.contains("state=closed"));
        assert!(patch.contains("state_reason=completed"));
        // No separate label PUT anywhere in the move path.
        assert!(call_containing(&calls, &["-X PUT", "/labels"]).is_none());
    }

    #[test]
    fn move_status_resolves_unset_workflow_through_project_default() {
        // A card that omits `workflow:` must pick up the project's configured
        // `default_workflow:` (here `app`) in the emitted `StatusMove`, not the
        // canonical `default` — otherwise its move events would drop the app
        // workflow's Zen local checks from the merge gate.
        let _home = HomeGuard::new("move-wf-project-default");
        seed_test_project(Some("app"));
        let issue = r#"{"number":7,"title":"T","body":"P (no workflow field)","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/backlog"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"P (no workflow field)","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);

        let mv = store
            .move_status("t", &Column::todo(), "orchestrator:zen-promote")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.workflow, "app");
    }

    #[test]
    fn move_status_unset_workflow_falls_back_to_canonical_default_without_project_default() {
        // With no project `default_workflow:` configured, an unset card still
        // resolves to the canonical `default` — the historical fallback.
        let _home = HomeGuard::new("move-wf-canonical-default");
        seed_test_project(None);
        let issue = r#"{"number":7,"title":"T","body":"P (no workflow field)","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/backlog"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"P (no workflow field)","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);

        let mv = store
            .move_status("t", &Column::todo(), "orchestrator:zen-promote")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.workflow, shelbi_core::DEFAULT_WORKFLOW_NAME);
    }

    #[test]
    fn move_status_explicit_workflow_wins_over_project_default() {
        // An explicit `workflow:` on the card is authoritative even when the
        // project configures a different default — the move records the card's
        // own workflow, unchanged.
        let _home = HomeGuard::new("move-wf-explicit");
        seed_test_project(Some("app"));
        let issue = r#"{"number":7,"title":"T","body":"P\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: site\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/backlog"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"P","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);

        let mv = store
            .move_status("t", &Column::todo(), "orchestrator:zen-promote")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.workflow, "site");
    }

    #[test]
    fn move_status_is_a_noop_when_already_in_the_target() {
        let _home = HomeGuard::new("move-noop");
        // Label and state both already match the destination (review, open), so
        // the move is skipped with zero mutating requests.
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", "{}");
        assert!(store.move_status("t", &Column::review(), "again").unwrap().is_none());
        // No mutating request of any kind — not a label swap, not a state PATCH.
        let calls = calls.lock().unwrap();
        assert!(!calls
            .iter()
            .any(|c| c.contains("-X PUT") || c.contains("-X PATCH") || c.contains("-X POST")));
    }

    #[test]
    fn move_status_reopens_a_closed_issue_for_a_non_terminal_target() {
        let _home = HomeGuard::new("move-reopen");
        // A closed (done) issue moved back into an active lane must reopen.
        let issue = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The verified PATCH reopens the issue and swaps in the in-progress label.
        let after = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);
        let mv = store
            .move_status("t", &Column::in_progress(), "reopen")
            .unwrap()
            .expect("moved");
        assert_eq!(mv.from, Column::done());
        assert_eq!(mv.to, Column::in_progress());
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "state=open"]).expect("reopen PATCH");
        assert!(patch.contains("labels[]=shelbi:status/in-progress"));
    }

    /// GitHub answers a reopen with `state_reason: "reopened"`. That is the
    /// reopen succeeding, not a failed move: moving a done issue back to todo on
    /// purpose used to error with "state_reason is `Some(\"reopened\")`,
    /// expected `None`" after the PATCH had already reopened it.
    #[test]
    fn move_status_accepts_reopened_as_the_reason_for_a_reopen() {
        let _home = HomeGuard::new("move-reopen-reason");
        let issue = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"open","state_reason":"reopened","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);
        let mv = store
            .move_status("t", &Column::todo(), "user:move")
            .unwrap()
            .expect("moved");
        assert_eq!(mv.from, Column::done());
        assert_eq!(mv.to, Column::todo());
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "state=open"]).expect("reopen PATCH");
        assert!(!patch.contains("state_reason"), "a reopen sends no reason: {patch}");
    }

    #[test]
    fn reason_applied_wants_the_close_reason_and_takes_reopened_for_a_reopen() {
        assert!(reason_applied(Some("completed"), Some("completed")));
        assert!(!reason_applied(Some("completed"), Some("not_planned")));
        assert!(!reason_applied(Some("completed"), None));
        assert!(reason_applied(None, None));
        assert!(reason_applied(None, Some("reopened")));
        // An issue still reading as closed-for-a-reason after a reopen was not
        // reopened; the state check catches it first, and this agrees.
        assert!(!reason_applied(None, Some("completed")));
    }

    #[test]
    fn cancel_closes_the_issue_as_not_planned() {
        let _home = HomeGuard::new("cancel-closes-the");
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"not_planned","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/canceled"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);
        let mv = store.cancel("t", "obsolete").unwrap().expect("moved");
        assert_eq!(mv.to, Column::canceled());
        assert!(call_containing(
            &calls.lock().unwrap(),
            &["-X PATCH", "state=closed", "state_reason=not_planned"]
        )
        .is_some());
    }

    #[test]
    fn move_between_terminals_is_one_patch_and_tolerates_a_lagging_reason() {
        let _home = HomeGuard::new("move-between-terminals");
        // Decision 8: a terminal-to-terminal move (`done` → `canceled`) is one
        // PATCH with the status label as the authority, never a reopen/close
        // pair. The issue is already closed, so GitHub keeps it closed and
        // ignores the new `state_reason`, returning the *old* `completed`. The
        // move must still succeed — `state_reason` is verified only when the
        // state actually changes.
        let issue = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // GitHub swapped the label but left the reason at its old value.
        let after = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/canceled"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);
        let mv = store
            .move_status("t", &Column::canceled(), "cancel")
            .unwrap()
            .expect("moved");
        assert_eq!(mv.from, Column::done());
        assert_eq!(mv.to, Column::canceled());
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("PATCH issue");
        assert!(patch.contains("labels[]=shelbi:status/canceled"));
        assert!(patch.contains("state=closed"));
        assert!(patch.contains("state_reason=not_planned"));
        // Never reopened as part of the move — no transient open+terminal window.
        assert!(!calls.iter().any(|c| c.contains("state=open")));
    }

    #[test]
    fn move_errors_when_github_drops_the_destination_label() {
        let _home = HomeGuard::new("move-drops-label");
        // A silently dropped field (a token without label permission) must be an
        // error, not a success. The PATCH response omits the destination label.
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);
        let err = store
            .move_status("t", &Column::in_progress(), "start")
            .expect_err("dropped label must error");
        let msg = err.to_string();
        assert!(msg.contains("`t`"), "names the issue: {msg}");
        assert!(msg.contains("owner/repo"), "names the repo: {msg}");
        assert!(
            msg.contains("shelbi:status/*"),
            "names the disagreeing field: {msg}"
        );
    }

    #[test]
    fn move_errors_when_github_returns_two_status_labels() {
        let _home = HomeGuard::new("move-two-labels");
        // Two `shelbi:status/*` labels is an ambiguous, unverified state.
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);
        let err = store
            .move_status("t", &Column::in_progress(), "start")
            .expect_err("two status labels must error");
        let msg = err.to_string();
        assert!(msg.contains("`t`") && msg.contains("owner/repo"), "{msg}");
        assert!(msg.contains("shelbi:status/*"), "{msg}");
    }

    #[test]
    fn move_retries_a_half_applied_terminal_move() {
        let _home = HomeGuard::new("move-retries-half-applied");
        // The failure this task exists to fix: the label swap landed
        // (`shelbi:status/done`) but the closing PATCH did not, so the issue is
        // still open on GitHub. It now reads as `backlog`, and re-running
        // `move --to done` issues the closing PATCH instead of returning early
        // because the interpreted column already equalled the destination.
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);
        let mv = store
            .move_status("t", &Column::done(), "accept")
            .unwrap()
            .expect("moved");
        // The card was rendering in backlog, so the recorded edge is backlog -> done.
        assert_eq!(mv.from, Column::backlog());
        assert_eq!(mv.to, Column::done());
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("closing PATCH");
        assert!(patch.contains("state=closed"));
        assert!(patch.contains("state_reason=completed"));
    }

    #[test]
    fn column_maps_open_issue_with_terminal_label_to_backlog() {
        let mk = |label: &str| GhIssue {
            number: 1,
            node_id: None,
            title: "T".into(),
            body: None,
            state: "open".into(),
            state_reason: None,
            labels: vec![GhLabel {
                name: format!("shelbi:status/{label}"),
            }],
            assignees: Vec::new(),
            created_at: "2026-08-01T00:00:00Z".parse().unwrap(),
            updated_at: "2026-08-01T00:00:00Z".parse().unwrap(),
            pull_request: None,
            user: None,
            milestone: None,
            issue_type: None,
            projects: None,
        };
        // Open + a terminal label reads as backlog for re-triage. The unlabeled
        // fallback is never consulted here (every case is labeled), so a stub
        // closure suffices.
        assert_eq!(mk("done").column(Column::todo), Column::backlog());
        assert_eq!(mk("canceled").column(Column::todo), Column::backlog());
        // An open non-terminal label is unchanged.
        assert_eq!(mk("in-progress").column(Column::todo), Column::in_progress());
    }

    #[test]
    fn column_closed_reads_terminal_label_over_state_reason() {
        // A closed issue keeps the status label as the authority, so a lagging
        // `state_reason: completed` never flips a `canceled` card back to `done`.
        let gh = GhIssue {
            number: 1,
            node_id: None,
            title: "T".into(),
            body: None,
            state: "closed".into(),
            state_reason: Some("completed".into()),
            labels: vec![GhLabel {
                name: "shelbi:status/canceled".into(),
            }],
            assignees: Vec::new(),
            created_at: "2026-08-01T00:00:00Z".parse().unwrap(),
            updated_at: "2026-08-01T00:00:00Z".parse().unwrap(),
            pull_request: None,
            user: None,
            milestone: None,
            issue_type: None,
            projects: None,
        };
        assert_eq!(gh.column(Column::todo), Column::canceled());
    }

    #[test]
    fn unlabeled_open_issue_adopts_the_workflows_initial_status_not_todo() {
        // An issue authored on github.com (open, zero labels, no metadata block)
        // must enter at the workflow's declared `initial_status`, not the old
        // hardcoded `todo` that pre-promoted it into the ready lane and skipped
        // the user's triage step (the #1332 regression).
        let _home = HomeGuard::new("unlabeled-open-adopts-initial-status");
        // A project whose default workflow enters at `review` — deliberately
        // neither the old `todo` nor the built-in fallback `backlog`, so the
        // column can only be right if it is read from the workflow config.
        seed_test_project(Some("app"));
        std::fs::write(
            crate::workflow_path("test-project", "app").unwrap(),
            "name: app\n\
             initial_status: review\n\
             statuses:\n\
             - { id: backlog,     owner: user }\n\
             - { id: todo,        owner: user }\n\
             - { id: in-progress, owner: user }\n\
             - { id: review,      owner: user }\n\
             - { id: done,        owner: user }\n\
             - { id: canceled,    owner: user }\n",
        )
        .unwrap();

        let (store, _calls) = recording_store("", "", "", "");
        let gh = GhIssue {
            number: 1332,
            node_id: None,
            title: "Filed straight on github.com".into(),
            body: None,
            state: "open".into(),
            state_reason: None,
            labels: vec![],
            assignees: Vec::new(),
            created_at: "2026-09-21T00:00:00Z".parse().unwrap(),
            updated_at: "2026-09-21T00:00:00Z".parse().unwrap(),
            pull_request: None,
            user: None,
            milestone: None,
            issue_type: None,
            projects: None,
        };

        let tf = store.to_issue_file(gh);
        assert_eq!(
            tf.task.column,
            Column::from_status_id("review"),
            "an unlabeled open issue enters at the workflow's initial_status"
        );
        assert_ne!(
            tf.task.column,
            Column::todo(),
            "it must never land pre-promoted in the ready lane"
        );
    }

    #[test]
    fn list_in_status_backlog_reaches_an_open_terminal_label_issue() {
        let _home = HomeGuard::new("list-in-status-open-terminal");
        // An issue open on GitHub carrying a terminal status label reads as
        // backlog, so it is reachable through a backlog query and through
        // neither terminal query.
        let issues = r#"{"number":7,"title":"Reopened","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_reader(issues);
        let backlog = store.list_in_status(&Column::backlog()).unwrap();
        assert_eq!(backlog.len(), 1);
        assert_eq!(backlog[0].task.id, "t");
        assert_eq!(backlog[0].task.column, Column::backlog());
        assert!(store.list_in_status(&Column::done()).unwrap().is_empty());
        assert!(store.list_in_status(&Column::canceled()).unwrap().is_empty());
    }

    #[test]
    fn set_fields_rewrites_only_the_meta_block() {
        let _home = HomeGuard::new("set-fields-meta");
        let issue = r#"{"number":7,"title":"T","body":"Prose stays.\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The PATCH response is the canonical post-write issue `set_fields` now
        // publishes, so it must parse as a `GhIssue`.
        let (store, calls) = recording_store(issue, issue, "", issue);
        store
            .set_fields(
                "t",
                IssueFields {
                    branch: Some(Some("jlong/t".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("body PATCH");
        assert!(patch.contains("branch: jlong/t"));
        // Human prose is preserved around the block.
        assert!(patch.contains("Prose stays."));
    }

    #[test]
    fn set_fields_records_a_pr_in_the_meta_block_and_a_read_returns_it() {
        let _home = HomeGuard::new("set-fields-pr");
        let issue = r#"{"number":7,"title":"T","body":"Prose stays.\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", issue);
        store
            .set_fields(
                "t",
                IssueFields {
                    pr: Some(Some(IssuePr::new(2137, Some("https://github.com/owner/repo/pull/2137".into())))),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("body PATCH");
        assert!(patch.contains("number: 2137"), "{patch}");
        assert!(patch.contains("url: https://github.com/owner/repo/pull/2137"), "{patch}");
        assert!(patch.contains("Prose stays."), "{patch}");
    }

    #[test]
    fn a_pr_record_round_trips_through_the_meta_block() {
        let meta = ShelbiMeta {
            pr: Some(IssuePr::new(2137, Some("https://github.com/o/r/pull/2137".into()))),
            ..Default::default()
        };
        let body = build_body("Prose.", &meta);
        let (prose, parsed) = split_shelbi_meta(&body);
        assert_eq!(prose, "Prose.");
        let parsed = parsed.unwrap();
        assert_eq!(parsed.pr, meta.pr);
        assert!(parsed.params.is_empty(), "the record isn't a free-form param: {:?}", parsed.params);
    }

    #[test]
    fn a_bare_number_in_the_meta_block_reads_as_a_pr() {
        let body = "Prose.\n\n<!-- shelbi:begin -->\n```yaml\npr: 2137\n```\n<!-- shelbi:end -->\n";
        let (_, parsed) = split_shelbi_meta(body);
        assert_eq!(parsed.unwrap().pr, Some(IssuePr::new(2137, None)));
    }

    #[test]
    fn set_fields_changes_params_by_key_in_the_meta_block() {
        let _home = HomeGuard::new("set-fields-params");
        let issue = r#"{"number":7,"title":"T","body":"Prose stays.\n\n<!-- shelbi:begin -->\n```yaml\npriority: 2\nkeep: me\nold: x\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", issue);
        store
            .set_fields(
                "t",
                IssueFields {
                    params: BTreeMap::from([
                        ("task".to_string(), Some(yaml_serde::Value::from("parent"))),
                        ("old".to_string(), None),
                    ]),
                    zen: Some(Some(IssueZenConfig {
                        checks_only: vec!["lint".into()],
                        ..Default::default()
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("body PATCH");
        assert!(patch.contains("task: parent"), "{patch}");
        assert!(patch.contains("keep: me"), "{patch}");
        assert!(patch.contains("priority: 2"), "{patch}");
        assert!(patch.contains("- lint"), "{patch}");
        assert!(!patch.contains("old:"), "{patch}");
        assert!(patch.contains("Prose stays."), "{patch}");
    }

    #[test]
    fn set_fields_writes_nothing_for_a_param_change_that_changes_nothing() {
        let _home = HomeGuard::new("set-fields-params-noop");
        let issue = r#"{"number":7,"title":"T","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nkeep: me\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", issue);
        store
            .set_fields(
                "t",
                IssueFields {
                    params: BTreeMap::from([
                        ("keep".to_string(), Some(yaml_serde::Value::from("me"))),
                        ("unset".to_string(), None),
                    ]),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        assert!(call_containing(&calls, &["-X PATCH"]).is_none(), "{calls:?}");
    }

    #[test]
    fn set_fields_patches_title_and_body_prose() {
        let _home = HomeGuard::new("set-fields-title");
        let issue = r#"{"number":7,"title":"Old","body":"Old prose.\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The PATCH response is the canonical post-write issue `set_fields` now
        // publishes, so it must parse as a `GhIssue`.
        let (store, calls) = recording_store(issue, issue, "", issue);
        store
            .set_fields(
                "t",
                IssueFields {
                    title: Some("New title".into()),
                    body: Some("Fresh prose.".into()),
                    workflow: Some(Some("app".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"])
            .expect("title/body PATCH");
        assert!(patch.contains("title=New title"));
        assert!(patch.contains("Fresh prose."));
        assert!(patch.contains("workflow: app"));
    }

    // --- malformed metadata: write paths refuse (decision 6, 2026-09-14) ------

    /// An issue whose fenced block holds unparseable YAML.
    const MALFORMED_YAML_ISSUE: &str = r#"{"number":7,"title":"T","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: [oops\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;

    /// An issue with a `begin` marker and no matching `end` marker.
    const UNTERMINATED_MARKER_ISSUE: &str = r#"{"number":7,"title":"T","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\n","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;

    /// Assert a write closure refuses a `body`-carrying malformed issue with the
    /// typed [`Error::MalformedIssueMetadata`] variant — naming the issue and the
    /// parse failure — and issues no PATCH, so the human's hand-edit is preserved.
    fn assert_write_refuses(issue: &'static str, run: impl Fn(&GitHubStore) -> Error) {
        let _home = HomeGuard::new("malformed-write");
        let (store, calls) = recording_store(issue, issue, "", "{}");
        let err = run(&store);
        match &err {
            Error::MalformedIssueMetadata { id, detail } => {
                assert_eq!(id, "t", "the error names the issue id");
                assert!(!detail.is_empty(), "the error carries the parse detail");
            }
            other => panic!("expected Error::MalformedIssueMetadata, got {other:?}"),
        }
        // The rendered message names the issue and points at the block.
        let msg = err.to_string();
        assert!(msg.contains("t"), "message names the issue: {msg}");
        assert!(msg.contains("malformed"), "message describes the failure: {msg}");
        // No PATCH to the issue — the body on GitHub is never rewritten.
        let calls = calls.lock().unwrap();
        assert!(
            call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7"]).is_none(),
            "a refused write must issue no PATCH: {calls:?}"
        );
    }

    #[test]
    fn set_fields_refuses_a_malformed_meta_block() {
        for issue in [MALFORMED_YAML_ISSUE, UNTERMINATED_MARKER_ISSUE] {
            assert_write_refuses(issue, |store| {
                store
                    .set_fields(
                        "t",
                        IssueFields {
                            branch: Some(Some("jlong/t".into())),
                            ..Default::default()
                        },
                    )
                    .unwrap_err()
            });
        }
    }

    #[test]
    fn reject_review_refuses_a_malformed_meta_block() {
        for issue in [MALFORMED_YAML_ISSUE, UNTERMINATED_MARKER_ISSUE] {
            assert_write_refuses(issue, |store| {
                store
                    .reject_review("t", &Column::todo(), "needs work", "2026-09-14")
                    .unwrap_err()
            });
        }
    }

    #[test]
    fn rewrite_priority_refuses_a_malformed_meta_block() {
        for issue in [MALFORMED_YAML_ISSUE, UNTERMINATED_MARKER_ISSUE] {
            assert_write_refuses(issue, |store| store.rewrite_priority("t", 3).unwrap_err());
        }
    }

    #[test]
    fn delete_closes_the_issue_as_not_planned() {
        let _home = HomeGuard::new("delete-closes-the");
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", "{}");
        store.delete("t").unwrap();
        assert!(call_containing(
            &calls.lock().unwrap(),
            &["-X PATCH", "state=closed", "state_reason=not_planned"]
        )
        .is_some());
    }

    #[test]
    fn set_fields_with_only_assigned_to_touches_the_overlay_not_the_api() {
        // Assignment is ephemeral local routing; GitHub never stores it, so an
        // `assigned_to`-only update must not touch the API at all — it lands in
        // the local overlay instead, and a subsequent read folds it back on.
        let _g = crate::test_lock::LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", "{}");
        store
            .set_fields(
                "t",
                IssueFields {
                    assigned_to: Some(Some("alpha".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        // No gh API call — the only reads/writes were the local overlay.
        assert!(calls.lock().unwrap().is_empty());

        // The overlay is folded onto reads.
        assert_eq!(
            store.get("t").unwrap().unwrap().task.assigned_to.as_deref(),
            Some("alpha")
        );
        assert_eq!(
            store.list().unwrap()[0].task.assigned_to.as_deref(),
            Some("alpha")
        );

        // Clearing it removes the overlay again.
        store
            .set_fields(
                "t",
                IssueFields {
                    assigned_to: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.get("t").unwrap().unwrap().task.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_and_unassign_and_park_clear_the_assignment_overlay() {
        let _g = crate::test_lock::LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let review = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The move PATCH returns the issue with the todo label applied.
        let after = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(review, review, "", after);

        // Assign, then move-and-unassign back to todo: the overlay is cleared.
        store
            .set_fields(
                "t",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .move_status_and_unassign("t", &Column::todo(), "stop")
            .unwrap();
        assert_eq!(crate::get_task_assignment("test-project", "t").unwrap(), None);

        // Re-assign, then park: park reports the prior owner, clears the overlay,
        // and sets the local parked marker.
        store
            .set_fields(
                "t",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        let was = store.park_review("t").unwrap();
        assert_eq!(was.as_deref(), Some("review-1"));
        assert_eq!(crate::get_task_assignment("test-project", "t").unwrap(), None);
        assert!(crate::is_task_parked("test-project", "t").unwrap());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn reject_review_appends_feedback_moves_back_to_ready_and_clears_the_owner() {
        let _g = crate::test_lock::LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A review-status issue with human prose and a fenced metadata block,
        // owned by the review slot via the local overlay.
        let review = r#"{"number":7,"title":"T","body":"Original prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // Every non-GET echoes this: the body PATCH ignores it, and the move
        // PATCH parses it — so it must reflect the applied move (todo, open).
        let after = r#"{"number":7,"title":"T","body":"Original prose.","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(review, review, "", after);
        store
            .set_fields(
                "t",
                IssueFields {
                    assigned_to: Some(Some("review-1".into())),
                    ..Default::default()
                },
            )
            .unwrap();

        let mv = store
            .reject_review("t", &Column::todo(), "please restore the handler", "2026-09-03")
            .unwrap()
            .expect("status changed review -> todo");
        assert_eq!(mv.from, Column::review());
        assert_eq!(mv.to, Column::todo());
        assert_eq!(mv.workflow, "app");

        let calls = calls.lock().unwrap();
        // The body PATCH appends the dated feedback section while preserving the
        // original prose and the metadata block.
        let body_patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/7", "body="])
            .expect("body PATCH");
        assert!(body_patch.contains("Review feedback (rejected 2026-09-03)"));
        assert!(body_patch.contains("please restore the handler"));
        assert!(body_patch.contains("Original prose."));
        assert!(body_patch.contains(META_BEGIN));
        // The status label was swapped to the ready column (todo) by the move
        // PATCH (the body PATCH carries no labels[] field, so this matches only
        // the move PATCH), and no separate label PUT is issued.
        assert!(call_containing(
            &calls,
            &["-X PATCH", "repos/owner/repo/issues/7", "labels[]=shelbi:status/todo"]
        )
        .is_some());
        assert!(call_containing(&calls, &["-X PUT", "/labels"]).is_none());
        // The owner overlay is cleared — the freed review slot has no stale owner.
        assert_eq!(crate::get_task_assignment("test-project", "t").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
    }

    /// The read-path park writes home-keyed shared state (`gh-budget/` + a
    /// `board rate-limited` events.log line). Those writes must be **inert under
    /// test by default** — a background board-refresh thread that raced a real
    /// 403 must not scribble into whichever test's `SHELBI_HOME` is mounted —
    /// and only fire when a test explicitly opts in. This is the guard that
    /// broke the 44-failure cascade.
    #[test]
    fn read_path_park_is_inert_under_test_unless_opted_in() {
        // Poison-tolerant so a panic in this test can't cascade PoisonError
        // failures onto every later shelbi-state test that shares the lock.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let key = crate::gh_budget::token_key("tok-park-inert");
        let now = 1_000i64;
        let reset = now + 3_600;

        // Default in a test build: the gate is closed, so a caller that respects
        // it (as `park_aware_read` does) performs no park and no events.log write.
        assert!(
            !read_park_side_effects_enabled(),
            "park side effects must default off under test"
        );

        // Opt in: the bookkeeping parks the token and writes exactly one line.
        set_test_park_side_effects(true);
        assert!(read_park_side_effects_enabled());
        record_budget_park(
            "park-inert-proj",
            &key,
            crate::gh_budget::Budget::Rest,
            &primary_hit(),
            reset,
            now,
        );
        assert_eq!(
            crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Rest, now),
            Some(reset),
            "opting in must actually park the token"
        );
        let log = std::fs::read_to_string(crate::events_log_path().unwrap()).unwrap_or_default();
        let hits = log
            .lines()
            .filter(|l| l.contains("project=park-inert-proj") && l.contains("board rate-limited"))
            .count();
        assert_eq!(hits, 1, "exactly one board rate-limited line per window");

        // Reset the opt-in so it can't leak into a later test on this process.
        set_test_park_side_effects(false);
        assert!(!read_park_side_effects_enabled());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn write_reserve_refuses_a_mutation_naming_the_reset_and_sends_no_write() {
        // Acceptance (plan §6): with the REST budget under the reserve floor an
        // `issue move` is refused up front — the message names the reset time and
        // no mutating request is sent, rather than failing on a 403 mid-transition.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::env::set_var("GH_TOKEN", "tok-reserve-test");

        // Seed the token's REST budget below the default reserve (100), with a
        // known reset the refusal must echo.
        let key = crate::gh_budget::token_key("tok-reserve-test");
        let reset = 1_800_000_000i64;
        crate::gh_budget::record(&key, crate::gh_budget::Budget::Rest, Some(50), Some(reset));
        // The reserve is inert under test by default; opt it in.
        set_test_park_side_effects(true);

        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", "{}");

        let err = store
            .move_status("t", &Column::review(), "handoff")
            .expect_err("a low REST budget must refuse the move");
        let msg = err.to_string();
        let reset_rfc = DateTime::from_timestamp(reset, 0).unwrap().to_rfc3339();
        assert!(msg.contains(&reset_rfc), "refusal names the reset time: {msg}");
        assert!(msg.contains("50"), "refusal names the remaining: {msg}");

        // No mutating request reached `gh`: refused before the write.
        let calls = calls.lock().unwrap();
        assert!(
            !calls.iter().any(|c| {
                c.contains("-X POST")
                    || c.contains("-X PATCH")
                    || c.contains("-X PUT")
                    || c.contains("-X DELETE")
            }),
            "no mutating request must be sent under a low REST budget: {calls:?}"
        );

        set_test_park_side_effects(false);
        std::env::remove_var("GH_TOKEN");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn graphql_rate_limit_extracts_and_parks_once() {
        // The `rateLimit` parser pulls remaining/resetAt from any GraphQL envelope
        // (board, single-issue, search, batch all carry `data.rateLimit`).
        let body = r#"{"data":{"rateLimit":{"remaining":1234,"resetAt":"2026-09-08T01:00:00Z"},"repository":{"issue":null}}}"#;
        let (remaining, reset) = extract_graphql_rate_limit(body).expect("rateLimit present");
        assert_eq!(remaining, Some(1234));
        let expected = DateTime::parse_from_rfc3339("2026-09-08T01:00:00Z")
            .unwrap()
            .timestamp();
        assert_eq!(reset, Some(expected));
        // A bare `gh` error string is not a GraphQL envelope.
        assert!(extract_graphql_rate_limit("gh: HTTP 403 Forbidden").is_none());

        // Park-once: two 429s in the same window write exactly one events line and
        // the GraphQL budget short-circuits until its reset, leaving REST alone.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let key = crate::gh_budget::token_key("tok-gql-park");
        let now = 2_000i64;
        let reset_epoch = now + 3_600;
        let gql = crate::gh_budget::Budget::Graphql;
        record_budget_park("gql-park-proj", &key, gql, &primary_hit(), reset_epoch, now);
        record_budget_park("gql-park-proj", &key, gql, &primary_hit(), reset_epoch, now + 10);
        assert_eq!(
            crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Graphql, now),
            Some(reset_epoch),
            "the GraphQL budget is parked until reset"
        );
        assert_eq!(
            crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Rest, now),
            None,
            "the REST budget is untouched by a GraphQL park"
        );
        let log = std::fs::read_to_string(crate::events_log_path().unwrap()).unwrap_or_default();
        let hits = log
            .lines()
            .filter(|l| l.contains("project=gql-park-proj") && l.contains("board rate-limited"))
            .count();
        assert_eq!(hits, 1, "exactly one board rate-limited line per window");

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression (orchestrator note 2026-09-08): a GraphQL rate-limit error that
    /// carries no reset hint must park until the tier's already-recorded
    /// `reset_at` (from the last successful response), not the short
    /// `DEFAULT_PARK_SECS` fallback. Before the fix the GraphQL path — where
    /// `token` is `None`, so the `/rate_limit` probe is skipped — resolved to
    /// `now + 60`, overwrote the real minutes-away reset, expired a minute later,
    /// and re-fired a fresh `board rate-limited` line every tick for the rest of
    /// the window (observed: 20 re-parks in a row). `park` must also never move a
    /// known reset earlier.
    #[test]
    fn a_hintless_graphql_rate_limit_parks_until_the_recorded_reset() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let key = crate::gh_budget::token_key("tok-gql-reset");
        let now = 5_000i64;
        let recorded_reset = now + 1_200; // the resetAt the last success reported

        // The last successful response recorded a real, minutes-away reset.
        crate::gh_budget::record(
            &key,
            crate::gh_budget::Budget::Graphql,
            Some(0),
            Some(recorded_reset),
        );

        // A hintless 403 (no `x-ratelimit-reset`) now fails a GraphQL read. `token`
        // is `None` on the GraphQL path, so the fallback is the recorded reset.
        let err: Result<String> = Err(Error::Command {
            cmd: "gh api graphql".into(),
            status: "HTTP 403".into(),
            stderr: "API rate limit exceeded".into(),
        });
        on_read_result(
            "gql-reset-proj",
            &key,
            crate::gh_budget::Budget::Graphql,
            &[],
            now,
            now,
            &err,
            None,
            None,
        );

        assert_eq!(
            crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Graphql, now),
            Some(recorded_reset),
            "a hintless rate limit parks until the recorded reset, not now+DEFAULT_PARK_SECS"
        );
        assert_eq!(
            crate::gh_budget::read_state(&key).graphql.reset_at,
            Some(recorded_reset),
            "the known reset must not be moved earlier by the short fallback park"
        );

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A `gh` runner that always fails with a connection-level error (the
    /// 2026-09-08 incident's phrasing), counting how many times it is actually
    /// spawned so a test can prove a parked read makes no call.
    fn conn_error_runner(
        calls: std::sync::Arc<std::sync::Mutex<usize>>,
    ) -> impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static {
        move |_args: &[&str]| {
            *calls.lock().unwrap() += 1;
            Err(Error::Command {
                cmd: "gh api graphql".to_string(),
                status: "exit status: 1".to_string(),
                stderr: "error connecting to api.github.com:443".to_string(),
            })
        }
    }

    /// A runner that answers every call with a REST primary-limit exhaustion
    /// (`403` + `x-ratelimit-remaining: 0`), so [`governed_read`] classifies it as
    /// a rate limit and parks the REST tier. Counts live calls.
    fn rest_rate_limit_runner(
        calls: std::sync::Arc<std::sync::Mutex<usize>>,
    ) -> impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static {
        move |_args: &[&str]| {
            *calls.lock().unwrap() += 1;
            Err(Error::Command {
                cmd: "gh api".to_string(),
                status: "exit status: 1".to_string(),
                stderr: "HTTP/2.0 403 Forbidden\nx-ratelimit-remaining: 0\nx-ratelimit-reset: 9999999999"
                    .to_string(),
            })
        }
    }

    #[test]
    fn a_single_issue_get_is_accounted_on_rest_and_logs_issue_fetch_ok() {
        // AC: the conditional GET is on `Budget::Rest`, never GraphQL, and appends
        // one `budget=rest caller=issue-fetch outcome=ok` line for a 200.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let issue = rest_issue_json(7, "foo", "todo", "open", "", "b", "2026-08-02T00:00:00Z", false);
        let raw = rest_200_raw(&issue, Some(r#""v1""#));
        let store = GitHubStore::with_governed_runner("owner/repo", "tok-fetch-rest", move |_a| Ok(raw.clone()));

        store.fetch(7).unwrap().expect("issue exists");

        let log = std::fs::read_to_string(
            crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE),
        )
        .unwrap_or_default();
        let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1, "one request-log line for the single fetch: {log}");
        assert!(lines[0].contains("budget=rest"), "accounted on REST: {log}");
        assert!(lines[0].contains("caller=issue-fetch"), "attributed as issue-fetch: {log}");
        assert!(lines[0].contains("outcome=ok"), "a 200 spends: {log}");
        assert!(!log.contains("budget=graphql"), "never on the GraphQL budget: {log}");

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_304_logs_a_non_spending_not_modified_outcome() {
        // AC: a 304 records an outcome that is neither spend nor a failed attempt.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let raw304 = rest_304_raw(r#""v1""#);
        let store = GitHubStore::with_governed_runner("owner/repo", "tok-304", move |_a| Ok(raw304.clone()));
        // Pre-seed the per-number cache with a body and its validator (as a prior
        // 200 would have), so the fetch sends If-None-Match and a 304 has a copy
        // to return.
        let cached = rest_issue_json(9, "foo", "todo", "open", "", "cached body", "2026-08-02T00:00:00Z", false);
        let tf: GhIssue = parse_json_object(&cached).unwrap();
        store.cache_issue_with_validator(9, &store.to_issue_file(tf), Some(r#""v1""#.to_string()));

        let got = store.fetch(9).unwrap().expect("304 returns the cached copy");
        assert_eq!(got.body, "cached body");

        let log = std::fs::read_to_string(
            crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE),
        )
        .unwrap_or_default();
        assert!(log.contains("caller=issue-fetch"), "the 304 is attributed: {log}");
        assert!(log.contains("outcome=not-modified"), "the 304 outcome is not-modified: {log}");
        assert!(!log.contains("outcome=ok"), "a 304 is not spend: {log}");
        assert!(!log.contains("outcome=err"), "a 304 is not a failed attempt: {log}");

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A hintless primary-limit hit (no headers), as a bare `API rate limit
    /// exceeded` reports it.
    fn primary_hit() -> crate::gh_retry::RateLimitHit {
        crate::gh_retry::RateLimitHit {
            kind: crate::gh_retry::RateLimitKind::Primary,
            remaining: None,
            reset_at: None,
            retry_after_secs: None,
        }
    }

    /// A runner that answers each call with the next scripted response (the
    /// last one repeats), counting live calls.
    fn scripted_runner(
        script: Vec<Result<String>>,
        calls: std::sync::Arc<std::sync::Mutex<usize>>,
    ) -> impl Fn(&[&str]) -> Result<String> + Send + Sync + 'static {
        let script = std::sync::Mutex::new(std::collections::VecDeque::from(script));
        move |_args: &[&str]| {
            *calls.lock().unwrap() += 1;
            let mut script = script.lock().unwrap();
            if script.len() > 1 {
                script.pop_front().unwrap()
            } else {
                match script.front().unwrap() {
                    Ok(s) => Ok(s.clone()),
                    Err(Error::Command { cmd, status, stderr }) => Err(Error::Command {
                        cmd: cmd.clone(),
                        status: status.clone(),
                        stderr: stderr.clone(),
                    }),
                    Err(e) => panic!("unscriptable error {e}"),
                }
            }
        }
    }

    /// A REST `--include` rate-limit refusal with the given headers.
    fn rest_403(headers: &str, message: &str) -> Result<String> {
        Err(Error::Command {
            cmd: "gh api".to_string(),
            status: "exit status: 1".to_string(),
            stderr: format!("HTTP/2.0 403 Forbidden\n{headers}\n\n{{\"message\":\"{message}\"}}"),
        })
    }

    /// A `search/issues` response carrying `items` (REST issue objects).
    fn search_json(total: u64, items: &[&str]) -> String {
        format!(
            r#"{{"total_count":{total},"incomplete_results":false,"items":[{}]}}"#,
            items.join(",")
        )
    }

    #[test]
    fn issue_search_maps_hits_to_their_columns_and_scopes_the_query() {
        let _iso = IsolatedHome::new("issue-search");
        let review = r#"{"number":3,"title":"Change the palette","state":"open","labels":[{"name":"shelbi:id/t-3"},{"name":"shelbi:status/review"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let done = r#"{"number":4,"title":"Change log","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t-4"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let pr = r#"{"number":5,"title":"Change PR","state":"open","labels":[],"pull_request":{},"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#;
        let body = search_json(42, &[review, done, pr]);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec = seen.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            Ok(body.clone())
        });

        let page = store.search_issues("change repo:other/x is:pr", 2).unwrap();
        assert_eq!(page.total_count, 42);
        let got: Vec<(&str, &str)> = page
            .issues
            .iter()
            .map(|tf| (tf.task.id.as_str(), tf.task.column.as_str()))
            .collect();
        assert_eq!(got, [("t-3", "review"), ("t-4", "done")], "PRs dropped, labels/state map");

        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(call.contains("-X GET search/issues"), "{call}");
        assert!(call.contains("q=repo:owner/repo is:issue change"), "{call}");
        assert!(!call.contains("other/x") && !call.contains("is:pr"), "scope can't widen: {call}");
        assert!(call.contains("per_page=30") && call.contains("page=2"), "{call}");
        assert!(!call.contains("--paginate"), "one page per request: {call}");
    }

    /// A search rate limit parks the **search** tier alone: the core REST and
    /// GraphQL budgets stay clear, no `board rate-limited` line is written, and
    /// the next search short-circuits without calling `gh`.
    #[test]
    fn a_search_rate_limit_parks_only_the_search_tier() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);
        let now = 50_000i64;
        set_test_now(now);

        let script = vec![rest_403(
            &format!(
                "x-ratelimit-resource: search\nx-ratelimit-remaining: 0\nx-ratelimit-reset: {}",
                now + 40
            ),
            "API rate limit exceeded",
        )];
        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store = GitHubStore::with_governed_runner(
            "owner/repo",
            "tok-search-park",
            scripted_runner(script, calls.clone()),
        );
        let key = crate::gh_budget::token_key("tok-search-park");
        let err = store.search_issues("change", 1).unwrap_err();
        assert_eq!(classify_search_error(&err), IssueSearchError::RateLimited);
        use crate::gh_budget::{parked_until, Budget};
        assert_eq!(parked_until(&key, Budget::Search, now), Some(now + 40));
        assert_eq!(parked_until(&key, Budget::Rest, now), None, "core REST untouched");
        assert_eq!(parked_until(&key, Budget::Graphql, now), None, "GraphQL untouched");
        assert!(rate_limited_lines("test-project").is_empty(), "no board rate-limited line");

        let err = store.search_issues("changes", 1).unwrap_err();
        assert_eq!(classify_search_error(&err), IssueSearchError::RateLimited);
        assert_eq!(*calls.lock().unwrap(), 1, "a parked search never spawns gh");

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The `board rate-limited` events.log lines for `project`.
    fn rate_limited_lines(project: &str) -> Vec<String> {
        std::fs::read_to_string(crate::events_log_path().unwrap())
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(&format!("project={project}")) && l.contains("board rate-limited"))
            .map(str::to_string)
            .collect()
    }

    /// Regression (2026-10-18): the first park correctly waited for the window's
    /// reset, but the retry one second after it was still refused and parked
    /// until the *next* window's reset, an hour out, while the fresh window had
    /// 4999 calls left. A refusal right after a park expired must park for a
    /// short, doubling backoff instead, and a success must reset that backoff.
    #[test]
    fn a_retry_one_second_after_reset_still_limited_parks_for_a_short_backoff() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let reset = 1_600i64;
        let next_reset = reset + 1 + 3_600;
        let still_limited = rest_403(
            &format!("x-ratelimit-remaining: 0\nx-ratelimit-reset: {next_reset}"),
            "API rate limit exceeded",
        );
        let issue = rest_issue_json(3, "foo", "todo", "open", "", "b", "2026-08-02T00:00:00Z", false);
        let script = vec![
            // The window is genuinely spent: park until its reset.
            rest_403(
                &format!("x-ratelimit-remaining: 0\nx-ratelimit-reset: {reset}"),
                "API rate limit exceeded",
            ),
            // One second after the reset, still refused, naming a fresh window.
            still_limited,
            // Still refused (a 429) after the first backoff, now with quota
            // showing. (A 403 with quota left and no secondary text is a
            // permission error, never a rate limit.)
            Err(Error::Command {
                cmd: "gh api".to_string(),
                status: "exit status: 1".to_string(),
                stderr: format!(
                    "HTTP/2.0 429 Too Many Requests\nx-ratelimit-remaining: 4999\n\
                     x-ratelimit-reset: {next_reset}\n\n{{}}"
                ),
            }),
            Ok(rest_200_raw(&issue, Some(r#""v1""#))),
        ];
        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store = GitHubStore::with_governed_runner(
            "owner/repo",
            "tok-park-rolled",
            scripted_runner(script, calls.clone()),
        );
        let key = crate::gh_budget::token_key("tok-park-rolled");
        let rest = crate::gh_budget::Budget::Rest;

        set_test_now(1_000);
        assert!(store.fetch(3).is_err());
        assert_eq!(crate::gh_budget::parked_until(&key, rest, 1_000), Some(reset));

        set_test_now(reset + 1);
        assert!(store.fetch(3).is_err());
        assert_eq!(
            crate::gh_budget::parked_until(&key, rest, reset + 1),
            Some(reset + 1 + crate::gh_budget::RATE_LIMIT_BACKOFF_START_SECS),
            "still limited right after the reset parks for 30s, not until {next_reset}"
        );

        let t = reset + 1 + crate::gh_budget::RATE_LIMIT_BACKOFF_START_SECS + 1;
        set_test_now(t);
        assert!(store.fetch(3).is_err());
        assert_eq!(
            crate::gh_budget::parked_until(&key, rest, t),
            Some(t + 2 * crate::gh_budget::RATE_LIMIT_BACKOFF_START_SECS),
            "a second consecutive backoff doubles"
        );

        let t = t + 2 * crate::gh_budget::RATE_LIMIT_BACKOFF_START_SECS + 1;
        set_test_now(t);
        store.fetch(3).unwrap().expect("the fresh window serves the read");
        assert_eq!(
            crate::gh_budget::read_state(&key).rest.backoff_secs,
            None,
            "a success resets the backoff"
        );
        assert_eq!(*calls.lock().unwrap(), 4, "one live call per park expiry");

        let lines = rate_limited_lines("test-project");
        assert_eq!(lines.len(), 3, "one line per park: {lines:?}");
        assert!(
            lines[0].contains("limit=primary remaining=0 park=reset"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("limit=primary remaining=0 park=backoff"),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].contains("limit=primary remaining=4999 park=backoff"),
            "{}",
            lines[2]
        );

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A secondary limit parks for the server's `Retry-After`, not the primary
    /// window's reset (which here is most of an hour away with quota to spare).
    #[test]
    fn a_secondary_limit_with_retry_after_parks_for_retry_after() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let now = 10_000i64;
        let script = vec![rest_403(
            &format!("retry-after: 120\nx-ratelimit-remaining: 4200\nx-ratelimit-reset: {}", now + 3_000),
            "You have exceeded a secondary rate limit.",
        )];
        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store = GitHubStore::with_governed_runner(
            "owner/repo",
            "tok-park-secondary",
            scripted_runner(script, calls.clone()),
        );
        let key = crate::gh_budget::token_key("tok-park-secondary");

        set_test_now(now);
        assert!(store.fetch(3).is_err());
        assert_eq!(
            crate::gh_budget::parked_until(&key, crate::gh_budget::Budget::Rest, now),
            Some(now + 120),
            "parked for Retry-After, not the primary reset"
        );
        let lines = rate_limited_lines("test-project");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("limit=secondary remaining=4200 park=retry-after"),
            "{}",
            lines[0]
        );

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_parked_rest_budget_fails_a_fetch_without_serving_the_cache() {
        // AC: while the REST budget is parked, an action read fails with the typed
        // rate-limit error instead of returning an unverified cached copy.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);
        set_test_now(1_000);

        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store =
            GitHubStore::with_governed_runner("owner/repo", "tok-rest-park", rest_rate_limit_runner(calls.clone()));
        // A cached copy is present; the park must NOT serve it (decision 1).
        let cached = rest_issue_json(3, "foo", "todo", "open", "", "stale cached body", "2026-08-01T00:00:00Z", false);
        let tf: GhIssue = parse_json_object(&cached).unwrap();
        store.cache_issue_with_validator(3, &store.to_issue_file(tf), Some(r#""v0""#.to_string()));

        // First fetch: goes live, the rate limit fails and parks the REST tier.
        let first = store.fetch(3);
        assert!(first.is_err(), "a rate limit surfaces an error, not the cache");
        assert!(
            crate::gh_retry::is_rate_limit_error(first.as_ref().unwrap_err()),
            "the error is the typed rate-limit error naming the reset"
        );
        let after_first = *calls.lock().unwrap();
        assert_eq!(after_first, 1, "the first fetch spawns exactly one gh call");

        // Second fetch within the window: short-circuits before spawning gh, and
        // still errors rather than serving the unverified cache.
        let second = store.fetch(3);
        assert!(second.is_err(), "still parked → still an error, never the cache");
        assert_eq!(*calls.lock().unwrap(), after_first, "a parked read spawns no gh");

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_write_path_publish_then_read_carries_no_inherited_validator() {
        // AC: a cached entry never carries a validator from another response. A
        // write publishes via `cache_issue` (validator-free), so the next fetch
        // sends no If-None-Match and pays one full 200.
        let _home = HomeGuard::new("publish-then-read");
        let published = rest_issue_json(4, "foo", "in-progress", "open", "", "published body", "2026-08-02T00:00:00Z", false);
        let pub_tf: GhIssue = parse_json_object(&published).unwrap();

        let issue = rest_issue_json(4, "foo", "in-progress", "open", "", "read body", "2026-08-03T00:00:00Z", false);
        let raw = rest_200_raw(&issue, Some(r#""after""#));
        let (store, calls) = graphql_recorder(move |_a| Ok(raw.clone()));

        // A write path publishes the mutation response into the per-number cache.
        store.publish_write(&store.to_issue_file(pub_tf), 4);

        // The next action read carries no If-None-Match — the published entry held
        // no validator to replay.
        store.fetch(4).unwrap().expect("issue exists");
        let rest = rest_calls(&calls);
        assert_eq!(rest.len(), 1, "one live REST read after the publish");
        assert!(
            !rest[0].contains("If-None-Match"),
            "a write-published entry lends no validator to the next read: {}",
            rest[0]
        );
    }

    /// AC1: a connection failure parks reads through the store — a second `get`
    /// within the window makes no `gh` call, and exactly one `board unreachable`
    /// event is appended.
    #[test]
    fn a_connection_failure_parks_reads_and_a_second_get_makes_no_gh_call() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);
        set_test_now(1_000);

        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store =
            GitHubStore::with_governed_runner("owner/repo", "unreach-tok", conn_error_runner(calls.clone()));

        // First `get`: goes live, the connection error fails and parks the token.
        assert!(store.get("task-one").is_err(), "a dead network surfaces an error");
        let after_first = *calls.lock().unwrap();
        assert_eq!(after_first, 1, "the first get spawns exactly one (governed) gh call");

        // Second `get` within the window: short-circuits before spawning `gh`.
        assert!(store.get("task-one").is_err(), "still parked → still an error");
        assert_eq!(
            *calls.lock().unwrap(),
            after_first,
            "a parked read must not spawn gh — this is what stops the storm"
        );

        // Exactly one `board unreachable` events.log line for the window.
        let log = std::fs::read_to_string(crate::events_log_path().unwrap()).unwrap_or_default();
        let hits = log
            .lines()
            .filter(|l| l.contains("project=test-project") && l.contains("board unreachable"))
            .count();
        assert_eq!(hits, 1, "exactly one board unreachable line per window");

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression: a connection failure whose call outlasts the 15s starting
    /// window parks a window that is still in the *future* relative to when the
    /// failure was observed — so the very next caller short-circuits instead of
    /// running the full connect timeout again. Before the fix the breaker anchored
    /// to the pre-call clock, so `parked_until = <pre-call now> + 15` landed in the
    /// past when the call blocked longer than the window, and the next read went
    /// straight back over the dead network.
    #[test]
    fn a_slow_timeout_parks_a_window_still_in_the_future() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        // Pre-call clock. The failing call will "block" past the 15s starting
        // window before returning, modeled by the runner advancing the injected
        // clock — the deterministic stand-in for a slow connect timeout.
        let pre_call_now = 1_000i64;
        let observed_now =
            pre_call_now + crate::gh_budget::UNREACHABLE_WINDOW_START_SECS + 6; // 1_021
        set_test_now(pre_call_now);

        let key = crate::gh_budget::token_key("unreach-slow");
        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let calls_run = calls.clone();
        let store = GitHubStore::with_governed_runner("owner/repo", "unreach-slow", move |_args| {
            *calls_run.lock().unwrap() += 1;
            // The call took long enough to outlast the starting window before the
            // connection error surfaced.
            set_test_now(observed_now);
            Err(Error::Command {
                cmd: "gh api graphql".to_string(),
                status: "exit status: 1".to_string(),
                stderr: "error connecting to api.github.com:443".to_string(),
            })
        });

        // First `get`: goes live, the slow connection error parks the token.
        assert!(store.get("task-slow").is_err(), "a dead network surfaces an error");
        assert_eq!(*calls.lock().unwrap(), 1, "the first get spawns exactly one gh call");

        // The recorded window is anchored to the observation time, so it is still
        // in the future — not the already-expired `pre_call_now + 15`.
        let parked_until = crate::gh_budget::read_state(&key).unreachable.parked_until;
        assert_eq!(
            parked_until,
            Some(observed_now + crate::gh_budget::UNREACHABLE_WINDOW_START_SECS),
            "the window is anchored to the observation time, not the pre-call clock"
        );
        assert!(
            parked_until.unwrap() > observed_now,
            "the parked_until must be strictly in the future relative to the observation time \
             (got {parked_until:?} vs observed {observed_now})"
        );

        // The next caller within the window short-circuits before spawning `gh` —
        // the whole point of the breaker, which the pre-fix already-expired window
        // defeated.
        assert!(store.get("task-slow").is_err(), "still parked → still an error");
        assert_eq!(
            *calls.lock().unwrap(),
            1,
            "a read inside the (future) window must not spawn gh"
        );

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Board rules add no request to a quiet board (`tmr-github-board`): after
    /// the cold read and the one-time name check, each quiet tick logs exactly
    /// one GraphQL request to `gh-requests.log`, with rules as without.
    #[test]
    fn a_ruled_quiet_board_logs_one_request_per_tick_as_before() {
        use crate::tracker_sim::github::{gh_world_runner, GhWorld};
        use shelbi_core::matching::{BoardRule, Condition, Field, FieldCondition, Value};
        let _g = crate::test_lock::LOCK.lock().unwrap();
        let prev_root = std::env::var("SHELBI_ROOT").ok();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::remove_var("SHELBI_ROOT");
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let log_path = crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE);
        let lines = || -> Vec<String> {
            std::fs::read_to_string(&log_path)
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect()
        };
        let quiet_ticks = |rules: Vec<BoardRule>| -> Vec<String> {
            let _ = std::fs::remove_file(crate::board_rules::tracker_scan_path("test-project").unwrap());
            let mut world = GhWorld::default();
            world.issues = vec![serde_json::json!({
                "number": 1, "title": "a", "body": "", "state": "open",
                "labels": [{ "name": "shelbi:id/a" }, { "name": "shelbi:status/todo" }, { "name": "bug" }],
                "assignees": [{ "login": "ada" }],
                "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
            })];
            let world = std::sync::Arc::new(std::sync::Mutex::new(world));
            let store = GitHubStore::with_governed_runner("owner/repo", "tok-rules", gh_world_runner(world))
                .with_rules(rules);
            let read = store.refresh_board(None, &[]).unwrap();
            assert_eq!(read.board.len(), 1);
            let before = lines().len();
            for _ in 0..5 {
                store.refresh_board(Some(Utc::now()), &read.board).unwrap();
            }
            lines()[before..].to_vec()
        };
        let mine = BoardRule::include(
            "Mine",
            Condition::field(FieldCondition::any_of(Field::Assignee, [Value::Me])),
        );
        let bugs = BoardRule::exclude(
            "No bugs",
            Condition::field(FieldCondition::any_of(Field::Label, [Value::name("wontfix")])),
        );
        let with_rules = quiet_ticks(vec![mine, bugs]);
        let without = quiet_ticks(Vec::new());
        assert_eq!(with_rules.len(), 5, "{with_rules:?}");
        assert_eq!(without.len(), 5, "{without:?}");
        assert!(
            with_rules.iter().chain(&without).all(|l| l.contains("budget=graphql") && l.contains("caller=board-refresh")),
            "{with_rules:?} {without:?}"
        );
        // The name check ran once, on the cold read, and is logged as its own caller.
        assert_eq!(lines().iter().filter(|l| l.contains("caller=board-rules")).count(), 1);

        match prev_root {
            Some(v) => std::env::set_var("SHELBI_ROOT", v),
            None => std::env::remove_var("SHELBI_ROOT"),
        }
        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// AC6: pointing the runner at an unreachable host across a 60s outage logs
    /// fewer than 10 requests — the escalating park short-circuits reads between
    /// window boundaries, so only a handful of live attempts spend a log line.
    #[test]
    fn a_60s_outage_logs_fewer_than_ten_requests() {
        let _g = crate::test_lock::LOCK.lock().unwrap();
        // Hermetic env. `SHELBI_ROOT` outranks `SHELBI_HOME` in root
        // resolution (see `root::resolve_with`), so a value another test leaked
        // — set it, then panicked before its teardown ran — would silently
        // redirect this test's park state and request log to a shared path
        // where lines from other tests accumulate. That is what made this
        // assertion read "37 requests" under CI load. Clear `SHELBI_ROOT` and
        // pin `SHELBI_HOME` to a fresh dir we own; both are restored on the way
        // out. We hold the test lock throughout, and no test mutates these env
        // vars without it, so the resolution stays stable for the whole run.
        let prev_root = std::env::var("SHELBI_ROOT").ok();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::remove_var("SHELBI_ROOT");
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let store =
            GitHubStore::with_governed_runner("owner/repo", "unreach-60s", conn_error_runner(calls.clone()));

        // A reader ticks every 5s across a 60s outage (13 ticks) on a fully
        // injected clock (`set_test_now`) — no wall-clock read, no sleeping —
        // so the outcome is deterministic regardless of machine load. Most
        // ticks short-circuit on the escalating park (15s → 30s → 60s
        // windows); only a read at a window boundary goes live. Boundaries fall
        // at t=1000, 1015 and 1045, so exactly three live attempts are made.
        let mut t = 1_000i64;
        while t <= 1_060 {
            set_test_now(t);
            let _ = store.get("task-x");
            t += 5;
        }

        // Assert the count from the store's own in-memory call counter, not the
        // on-disk log: the counter is process-local to this store and cannot be
        // perturbed by any other test's paths, so the check is hermetic even
        // under a loaded, parallel run. `conn_error_runner` bumps it once per
        // *live* `gh` attempt (a parked read never reaches the runner).
        let live = *calls.lock().unwrap();
        assert!(live < 10, "a 60s outage made {live} live attempts (must be < 10)");
        assert!(live >= 1, "but the outage does make live attempts (got {live})");

        // The request log records those same attempts, each as a failed
        // connection attempt that spent no budget. Our `SHELBI_HOME` is fixed
        // under the test lock, so the log is exactly what this store wrote — one
        // line per live attempt, nothing leaked in from elsewhere.
        let log =
            std::fs::read_to_string(crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE))
                .unwrap_or_default();
        let logged = log.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(logged, live, "every live attempt appends exactly one request-log line: {log}");
        assert!(
            log.lines().filter(|l| !l.trim().is_empty()).all(|l| l.contains("outcome=err:conn")),
            "every logged request during the outage is a failed connection attempt: {log}"
        );

        set_test_park_side_effects(false);
        set_test_now(0);
        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        if let Some(v) = prev_root {
            std::env::set_var("SHELBI_ROOT", v);
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// AC2 (wiring): a successful live read clears the connection breaker, so the
    /// escalation resets. Parks via a connection error, waits out the window, then
    /// a successful (empty) search on the same token clears the park.
    #[test]
    fn a_successful_read_clears_the_connection_breaker() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let key = crate::gh_budget::token_key("tok-clear");

        // Park the breaker at t=1000 (window → until 1015).
        set_test_now(1_000);
        let calls = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let bad =
            GitHubStore::with_governed_runner("owner/repo", "tok-clear", conn_error_runner(calls));
        let _ = bad.get("task-x");
        assert!(
            crate::gh_budget::unreachable_parked_until(&key, 1_000).is_some(),
            "the connection failure parked the breaker"
        );

        // Past the window, a successful (empty) search clears it.
        set_test_now(1_030);
        let good = GitHubStore::with_governed_runner("owner/repo", "tok-clear", |_args| {
            Ok(r#"{"data":{"search":{"nodes":[]}}}"#.to_string())
        });
        assert!(good.get("task-x").unwrap().is_none(), "empty search resolves to no issue");
        assert_eq!(
            crate::gh_budget::unreachable_parked_until(&key, 1_030),
            None,
            "a successful read cleared the breaker"
        );
        assert_eq!(
            crate::gh_budget::read_state(&key).unreachable,
            crate::gh_budget::UnreachableState::default(),
            "clearing also resets the escalation window"
        );

        set_test_park_side_effects(false);
        set_test_now(0);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A throwaway `SHELBI_HOME` for tests that exercise the local assignment
    /// overlay (marker files under `<project_dir>/assignments/`).
    fn fresh_home() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-github-store-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn set_priority_renumbers_the_column_contiguously() {
        let _home = HomeGuard::new("set-priority-renumbers");
        // Three issues a(0) b(1) c(2) in todo; send c to the top.
        let list = r#"{"number":1,"title":"A","body":"<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/a"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}
{"number":2,"title":"B","body":"<!-- shelbi:begin -->\n```yaml\npriority: 1\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/b"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}
{"number":3,"title":"C","body":"<!-- shelbi:begin -->\n```yaml\npriority: 2\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/c"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;

        // A by-id GET returns just the matching issue so each rewrite patches the
        // right number; a plain list returns all three.
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let table = [("a", 1, 0), ("b", 2, 1), ("c", 3, 2)];
        let rest_line = |id: &str, num: i64, prio: i64| {
            format!(
                r#"{{"number":{num},"title":"{id}","body":"<!-- shelbi:begin -->\n```yaml\npriority: {prio}\n```\n<!-- shelbi:end -->","state":"open","labels":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/todo"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
            )
        };
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            // `set_priority` reads its target through `get` → the REST single-issue
            // conditional GET; the id→number search half stays GraphQL. Answer the
            // GraphQL search for whichever id it names.
            if args.contains(&"graphql") {
                let joined = args.join(" ");
                let rest = table
                    .iter()
                    .find(|(id, num, _)| {
                        joined.contains(&format!("shelbi:id/{id}"))
                            || joined.contains(&format!("number={num}"))
                    })
                    .map(|(id, num, prio)| rest_line(id, *num, *prio))
                    .unwrap_or_default();
                return Ok(rest_to_graphql(args, &rest));
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                // `rewrite_priority` now parses the PATCH response as the
                // canonical post-write issue, so return the parseable issue for
                // the number being patched.
                let num = args
                    .iter()
                    .find_map(|a| a.strip_prefix("repos/owner/repo/issues/"))
                    .and_then(|s| s.split('/').next())
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(1);
                let rest = table
                    .iter()
                    .find(|(_, n, _)| *n == num)
                    .map(|(id, n, prio)| rest_line(id, *n, *prio))
                    .unwrap_or_else(|| rest_line("a", 1, 0));
                return Ok(rest);
            }
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            // The single-issue conditional GET (`.../issues/<n>`, no `labels=`
            // filter): `get`'s REST read of the target.
            if let Some(num) = path
                .strip_prefix("repos/owner/repo/issues/")
                .and_then(|s| s.parse::<i64>().ok())
            {
                let rest = table
                    .iter()
                    .find(|(_, n, _)| *n == num)
                    .map(|(id, n, prio)| rest_line(id, *n, *prio))
                    .unwrap_or_default();
                return Ok(rest);
            }
            if path.ends_with("/labels") {
                return Ok(String::new());
            }
            for (id, num, prio) in table {
                if args.iter().any(|a| *a == format!("labels=shelbi:id/{id}")) {
                    return Ok(rest_line(id, num, prio));
                }
            }
            Ok(list.to_string())
        });

        store.set_priority("c", PrioMove::Top).unwrap();

        let calls = calls.lock().unwrap();
        // c (issue 3) → priority 0, a (issue 1) → 1, b (issue 2) → 2.
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/3", "priority: 0"]).is_some());
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/1", "priority: 1"]).is_some());
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/2", "priority: 2"]).is_some());
    }

    /// `issue add --top` reorders right after the create, while GitHub's REST
    /// list can still lack the new issue (it is eventually consistent; the
    /// by-number `get` is not). The reorder must splice the fresh copy in and
    /// land it at slot 0, not fail with "not in its own status?".
    #[test]
    fn set_priority_top_reaches_an_issue_the_list_does_not_show_yet() {
        let _home = HomeGuard::new("set-priority-lagging-list");
        // `a`(0) `b`(1) are listed; `d`(2) was just created and resolves by
        // number, but the list doesn't carry it yet.
        let table = [("a", 1, 0), ("b", 2, 1), ("d", 4, 2)];
        let rest_line = |id: &str, num: i64, prio: i64| {
            format!(
                r#"{{"number":{num},"title":"{id}","body":"<!-- shelbi:begin -->\n```yaml\npriority: {prio}\n```\n<!-- shelbi:end -->","state":"open","labels":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/todo"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
            )
        };
        let list = format!("{}\n{}", rest_line("a", 1, 0), rest_line("b", 2, 1));
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            if args.contains(&"graphql") {
                let joined = args.join(" ");
                let rest = table
                    .iter()
                    .find(|(id, num, _)| {
                        joined.contains(&format!("shelbi:id/{id}"))
                            || joined.contains(&format!("number={num}"))
                    })
                    .map(|(id, num, prio)| rest_line(id, *num, *prio))
                    .unwrap_or_default();
                return Ok(rest_to_graphql(args, &rest));
            }
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if path.ends_with("/labels") {
                return Ok(String::new());
            }
            // A single-issue read or a PATCH of `.../issues/<n>` answers that issue.
            if let Some(num) = path
                .strip_prefix("repos/owner/repo/issues/")
                .and_then(|s| s.split('/').next())
                .and_then(|s| s.parse::<i64>().ok())
            {
                return Ok(table
                    .iter()
                    .find(|(_, n, _)| *n == num)
                    .map(|(id, n, prio)| rest_line(id, *n, *prio))
                    .unwrap_or_default());
            }
            for (id, num, prio) in table {
                if args.iter().any(|a| *a == format!("labels=shelbi:id/{id}")) {
                    return Ok(rest_line(id, num, prio));
                }
            }
            Ok(list.clone())
        });

        store
            .set_priority("d", PrioMove::Top)
            .expect("a lagging list must not fail the reorder");

        let calls = calls.lock().unwrap();
        // d (issue 4) → priority 0, a (issue 1) → 1, b (issue 2) → 2.
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/4", "priority: 0"]).is_some());
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/1", "priority: 1"]).is_some());
        assert!(call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/2", "priority: 2"]).is_some());
    }

    #[test]
    fn add_comment_posts_and_returns_the_created_comment() {
        let _home = HomeGuard::new("add-comment-posts");
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let comment = r#"{"id":555,"body":"hello there","created_at":"2026-08-03T00:00:00Z","user":{"login":"alice"}}"#;
        let (store, calls) = recording_store(issue, issue, "", comment);
        let c = store.add_comment("t", "hello there").unwrap();
        assert_eq!(c.id, "555");
        assert_eq!(c.body, "hello there");
        assert_eq!(c.author.as_deref(), Some("alice"));
        assert!(call_containing(
            &calls.lock().unwrap(),
            &["-X POST", "repos/owner/repo/issues/7/comments", "body=hello there"]
        )
        .is_some());
    }

    #[test]
    fn add_comment_on_a_missing_issue_errors() {
        let _home = HomeGuard::new("add-comment-missing");
        let (store, _calls) = recording_store("", "", "", "{}");
        assert!(store.add_comment("nope", "hi").is_err());
    }

    /// The `shelbi:id/t` issue every comment test resolves `add_comment("t", …)`
    /// against, as the JSONL the label search returns.
    const COMMENT_TEST_ISSUE: &str = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;

    /// Pull the hidden comment marker out of a recorded `-f body=…` argv entry.
    fn marker_in(args: &[&str]) -> Option<String> {
        let body = args.iter().find(|a| a.starts_with("body="))?;
        let idx = body.find(COMMENT_MARKER_PREFIX)?;
        Some(body[idx..].to_string())
    }

    #[test]
    fn add_comment_does_not_replay_on_a_connection_error_and_surfaces_unknown_outcome() {
        let _home = HomeGuard::new("add-comment-conn-unknown");
        // A connection failure on the comment POST is a genuinely unknown outcome:
        // the comment is attempted exactly once, and when the reconcile read finds
        // no comment carrying the marker the caller sees a typed unknown-outcome
        // error naming the issue's github.com page as the recovery.
        use std::sync::atomic::{AtomicU32, Ordering};
        let posts = std::sync::Arc::new(AtomicU32::new(0));
        let pc = posts.clone();
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
                if method == "POST" && path.ends_with("/comments") {
                    pc.fetch_add(1, Ordering::SeqCst);
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "error connecting to api.github.com:443".into(),
                    });
                }
                if path.contains("/comments") {
                    // Reconcile read: no comment landed.
                    return Ok(String::new());
                }
                // Resolve `t` to its issue.
                Ok(COMMENT_TEST_ISSUE.to_string())
            },
        );

        let err = store.add_comment("t", "the reply").unwrap_err();
        assert_eq!(posts.load(Ordering::SeqCst), 1, "comment attempted exactly once, never replayed");
        assert!(err.is_unknown_write_outcome(), "typed unknown-outcome, not Command: {err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("https://github.com/owner/repo/issues/7"),
            "names the issue page as recovery: {msg}"
        );
    }

    #[test]
    fn add_comment_reconciles_a_landed_comment_after_an_unknown_outcome() {
        let _home = HomeGuard::new("add-comment-landed");
        // The comment POST's outcome is unknown, but the reconcile read finds a
        // comment carrying this call's marker → the comment is treated as posted,
        // returned with the marker stripped, and no second POST is made.
        use std::sync::atomic::{AtomicU32, Ordering};
        let posts = std::sync::Arc::new(AtomicU32::new(0));
        let pc = posts.clone();
        let seen_marker: std::sync::Arc<std::sync::Mutex<Option<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let sm = seen_marker.clone();
        let (read, write, create) = create_test_policies();
        let store = GitHubStore::with_runner_and_policies(
            "owner/repo",
            read,
            write,
            create,
            move |args| {
                let method = args
                    .iter()
                    .position(|a| *a == "-X")
                    .and_then(|i| args.get(i + 1))
                    .copied()
                    .unwrap_or("GET");
                let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
                if method == "POST" && path.ends_with("/comments") {
                    pc.fetch_add(1, Ordering::SeqCst);
                    *sm.lock().unwrap() = marker_in(args);
                    return Err(Error::Command {
                        cmd: "gh api ...".into(),
                        status: "exit status: 1".into(),
                        stderr: "error connecting to api.github.com:443".into(),
                    });
                }
                if path.contains("/comments") {
                    // Reconcile read: the comment landed, carrying its marker on
                    // its own line exactly as GitHub would return it.
                    let m = sm.lock().unwrap().clone().expect("POST captured the marker");
                    return Ok(format!(
                        r#"{{"id":88,"body":"the reply\n\n{m}","created_at":"2026-08-05T00:00:00Z","user":{{"login":"bot"}}}}"#
                    ));
                }
                Ok(COMMENT_TEST_ISSUE.to_string())
            },
        );

        let c = store.add_comment("t", "the reply").expect("reconcile found the landed comment");
        assert_eq!(posts.load(Ordering::SeqCst), 1, "no second comment attempt");
        assert_eq!(c.id, "88");
        assert_eq!(c.body, "the reply", "the marker is stripped from the reconciled comment");
        assert!(!c.body.contains(COMMENT_MARKER_PREFIX));
    }

    #[test]
    fn add_comment_marks_the_sent_body_and_strips_it_from_every_read_back() {
        let _home = HomeGuard::new("comment-marker-roundtrip");
        // The body shelbi sends carries a hidden `<!-- shelbi:comment/<hex> -->`
        // marker; that marker is absent from the `IssueComment` returned by
        // `add_comment`, `list_comments`, and `comments_for_number_since`, so it
        // can never reach the review pane or a `CommentAdded` event.
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            // A cached number makes a later `get_raw` resolve through GraphQL;
            // answer it from the same single-issue JSON the REST path returns.
            if args.contains(&"graphql") {
                return Ok(rest_to_graphql(args, COMMENT_TEST_ISSUE));
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if method == "POST" && path.ends_with("/comments") {
                // Echo the posted marker back on its own line, as GitHub would.
                let m = marker_in(args).expect("the sent body carries a marker");
                return Ok(format!(
                    r#"{{"id":100,"body":"the reply\n\n{m}","created_at":"2026-08-05T00:00:00Z","user":{{"login":"bot"}}}}"#
                ));
            }
            if path.contains("/comments") {
                // The live comment list carries the marker too (as stored on
                // GitHub); every read-back must strip it.
                return Ok(r#"{"id":100,"body":"the reply\n\n<!-- shelbi:comment/deadbeefdeadbeef -->","created_at":"2026-08-05T00:00:00Z","user":{"login":"bot"}}"#.to_string());
            }
            Ok(COMMENT_TEST_ISSUE.to_string())
        });

        let created = store.add_comment("t", "the reply").unwrap();
        // The sent body carried the marker...
        let sent = call_containing(&calls.lock().unwrap(), &["-X POST", "/comments", "body=the reply"])
            .expect("comment POST recorded")
            .clone();
        assert!(sent.contains(COMMENT_MARKER_PREFIX), "the sent body carries the hidden marker");
        // ...but no read-back exposes it.
        assert_eq!(created.body, "the reply");
        assert!(!created.body.contains(COMMENT_MARKER_PREFIX));
        for c in store.list_comments("t").unwrap() {
            assert!(!c.body.contains(COMMENT_MARKER_PREFIX), "list_comments strips the marker");
            assert_eq!(c.body, "the reply");
        }
        for c in store.comments_for_number_since(7, None).unwrap() {
            assert!(!c.body.contains(COMMENT_MARKER_PREFIX), "comments_for_number_since strips the marker");
        }
    }

    #[test]
    fn strip_comment_marker_leaves_a_markerless_body_untouched() {
        // A human comment (no marker) round-trips byte-identical — the strip only
        // touches shelbi-posted bodies.
        assert_eq!(strip_comment_marker("plain body"), "plain body");
        let multi = "line one\nline two\n\nline three";
        assert_eq!(strip_comment_marker(multi), multi);
    }

    #[test]
    fn existing_labels_are_not_recreated() {
        let _home = HomeGuard::new("existing-labels-are");
        // Every label the create needs already exists → no label POSTs.
        let labels = r#"{"name":"shelbi:id/do-thing"}
{"name":"shelbi:status/backlog"}
{"name":"shelbi:status/todo"}
{"name":"shelbi:status/in-progress"}
{"name":"shelbi:status/review"}
{"name":"shelbi:status/done"}
{"name":"shelbi:status/canceled"}"#;
        let created = r#"{"number":10,"title":"Do the thing","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let (store, calls) = recording_store("", "", labels, created);
        store
            .add(NewIssue::new("do-thing", "Do the thing", Column::todo(), "b"))
            .unwrap();
        assert!(call_containing(&calls.lock().unwrap(), &["-X POST", "repos/owner/repo/labels"]).is_none());
    }

    #[test]
    fn create_label_tolerates_a_concurrent_already_exists() {
        let _home = HomeGuard::new("create-label-tolerates");
        // The label list is stale (empty) so the store tries to create, but the
        // POST races and GitHub answers 422 already_exists — which must be
        // swallowed so `add` still succeeds.
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            if method == "POST" && path.ends_with("/labels") {
                return Err(Error::Command {
                    cmd: "gh api ...".into(),
                    status: "exit status: 1".into(),
                    stderr: "HTTP 422: Validation Failed (already_exists)".into(),
                });
            }
            if method != "GET" {
                return Ok(r#"{"number":10,"title":"X","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#.to_string());
            }
            if path.ends_with("/labels") {
                return Ok(String::new());
            }
            Ok(String::new())
        });
        assert!(store
            .add(NewIssue::new("x", "X", Column::todo(), "b"))
            .is_ok());
    }

    /// `---` rules at the top of a body and inside it are prose to the
    /// metadata split, with or without a metadata block after them.
    #[test]
    fn a_body_of_rules_round_trips_through_the_meta_block() {
        let prose = "---\n\n**Hold in review**\n\n---\n\nUmbrella.\n\n---\n\n## Subtasks";
        let meta = ShelbiMeta {
            priority: Some(2),
            ..Default::default()
        };
        for meta in [meta, ShelbiMeta::default()] {
            let body = build_body(prose, &meta);
            assert!(body.starts_with(prose), "{body:?}");
            let (back, parsed) = split_shelbi_meta(&body);
            assert_eq!(back, prose);
            assert_eq!(parsed.unwrap().priority, meta.priority);
        }
    }

    #[test]
    fn build_body_round_trips_through_split_shelbi_meta() {
        let meta = ShelbiMeta {
            workflow: Some("app".into()),
            branch: Some("jlong/x".into()),
            priority: Some(4),
            ..Default::default()
        };
        let body = build_body("Human prose.", &meta);
        let (prose, parsed) = split_shelbi_meta(&body);
        assert_eq!(prose, "Human prose.");
        let parsed = parsed.expect("a body built from build_body round-trips cleanly");
        assert_eq!(parsed.workflow.as_deref(), Some("app"));
        assert_eq!(parsed.branch.as_deref(), Some("jlong/x"));
        assert_eq!(parsed.priority, Some(4));

        // An all-empty meta emits no block at all.
        let plain = build_body("Just prose.", &ShelbiMeta::default());
        assert!(!plain.contains(META_BEGIN));
        assert_eq!(plain.trim(), "Just prose.");
    }

    // --- id-label truncation (GitHub's 50-char label cap) --------------------

    #[test]
    fn id_label_short_id_is_verbatim_and_unchanged() {
        // A short id (prefix + id <= 50) keeps its exact current anchor, so a
        // repo already migrated under short ids sees no churn.
        assert_eq!(id_label("do-thing"), "shelbi:id/do-thing");
        assert!(!id_is_truncated("do-thing"));

        // Exactly at the boundary: a 40-char id → a 50-char label, still verbatim.
        let id40 = "a".repeat(40);
        assert_eq!(id40.len(), 40);
        let label = id_label(&id40);
        assert_eq!(label, format!("shelbi:id/{id40}"));
        assert_eq!(label.len(), GITHUB_LABEL_MAX);
        assert!(!id_is_truncated(&id40));
    }

    #[test]
    fn id_label_long_id_truncates_within_the_cap() {
        // One over the boundary: a 41-char id would make a 51-char label, so it
        // is truncated to a 31-byte slug plus an 8-hex-char hash.
        let id41 = "b".repeat(41);
        assert!(id_is_truncated(&id41));
        let label = id_label(&id41);
        assert!(
            label.len() <= GITHUB_LABEL_MAX,
            "label exceeds the cap: {label} ({} chars)",
            label.len()
        );
        assert!(label.starts_with(ID_LABEL_PREFIX));
        // slug is the first 31 bytes of the id.
        assert!(label.starts_with(&format!("{ID_LABEL_PREFIX}{}-", &id41[..ID_SLUG_BUDGET])));
        // The tail is 8 lowercase hex digits.
        let tail = label.rsplit('-').next().unwrap();
        assert_eq!(tail.len(), 8);
        assert!(tail.chars().all(|c| c.is_ascii_hexdigit()));

        // The real longest-id class from the migration also fits.
        let long = "review-load-retry-loop-when-branch-is-checked-out-in-another-worktree";
        assert!(id_label(long).len() <= GITHUB_LABEL_MAX);
    }

    #[test]
    fn ids_sharing_their_first_31_chars_get_distinct_labels() {
        let a = "review-load-retry-loop-when-branch-checked-out-worktree-a";
        let b = "review-load-retry-loop-when-branch-checked-out-worktree-b";
        assert_eq!(&a[..ID_SLUG_BUDGET], &b[..ID_SLUG_BUDGET], "test ids must share the slug");
        assert_ne!(id_label(a), id_label(b), "same slug must be disambiguated by the hash");
    }

    #[test]
    fn id_label_hash_is_stable_across_builds() {
        // Pin a known id → known label. FNV-1a is chosen precisely so this value
        // can never drift between releases; a change here would orphan every
        // already-migrated long-id issue, so it must be a conscious edit.
        let id = "review-load-retry-loop-when-branch-is-checked-out-in-another-worktree";
        assert_eq!(fnv1a64(id) as u32, 0x6e57_f8c4);
        assert_eq!(
            id_label(id),
            "shelbi:id/review-load-retry-loop-when-bra-6e57f8c4"
        );
    }

    #[test]
    fn add_a_long_id_uses_a_truncated_label_and_carries_the_full_id_in_the_body() {
        let _home = HomeGuard::new("add-a-long");
        let created = r#"{"number":10,"title":"T","body":"","state":"open","labels":[],"created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z"}"#;
        let (store, calls) = recording_store("", "", "", created);

        let id = "review-load-retry-loop-when-branch-is-checked-out-in-another-worktree";
        store
            .add(NewIssue::new(id, "T", Column::todo(), "Prose body"))
            .unwrap();

        let calls = calls.lock().unwrap();
        let create = call_containing(&calls, &["-X POST", "repos/owner/repo/issues", "title=T"])
            .expect("issue create POST");
        // The anchor label is the truncated form (never the 68-char raw id).
        assert!(create.contains("labels[]=shelbi:id/review-load-retry-loop-when-bra-6e57f8c4"));
        assert!(!create.contains(&format!("labels[]=shelbi:id/{id}")));
        // The authoritative id rides in the body metadata block for read-back.
        assert!(create.contains(&format!("id: {id}")));

        // The by-id lookup the dup check ran queries the *truncated* label, so a
        // re-run still resolves the card server-side.
        assert!(calls
            .iter()
            .any(|c| c.contains("labels=shelbi:id/review-load-retry-loop-when-bra-6e57f8c4")));
    }

    #[test]
    fn a_long_id_round_trips_losslessly_through_read_back() {
        let _home = HomeGuard::new("a-long-id");
        // Simulate the issue as `add` would have written it: truncated anchor
        // label + full id in the metadata block. Reading it back yields the full
        // id byte-for-byte, and never the number or the truncated slug.
        let id = "review-load-retry-loop-when-branch-is-checked-out-in-another-worktree";
        let issue = format!(
            r#"{{"number":10,"title":"T","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nid: {id}\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{{"name":"shelbi:id/review-load-retry-loop-when-bra-6e57f8c4"}},{{"name":"shelbi:status/todo"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
        );
        let leaked: &'static str = Box::leak(issue.into_boxed_str());
        let store = store_with(leaked, "[]");

        let board = store.list().unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].task.id, id);
        // The stripped-of-metadata prose survives too.
        assert_eq!(board[0].body, "Prose.");

        // `get` resolves via the same single server-side label query.
        let got = store.get(id).unwrap().expect("issue exists");
        assert_eq!(got.task.id, id);
    }

    // --- GraphQL board index (Phase 2) --------------------------------------

    /// RAII guard pointing `$SHELBI_HOME` at a fresh temp dir under the shared
    /// test lock, so `refresh_board`'s `task_assignments` read is deterministic
    /// (an empty overlay unless the test writes one) and never touches the
    /// developer's real `~/.shelbi`.
    struct IsolatedHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<String>,
        home: std::path::PathBuf,
    }
    impl IsolatedHome {
        fn new(tag: &str) -> Self {
            let lock = crate::test_lock::LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let home = std::env::temp_dir().join(format!(
                "shelbi-gh-graphql-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var("SHELBI_HOME").ok();
            std::env::set_var("SHELBI_HOME", &home);
            Self {
                _lock: lock,
                prev,
                home,
            }
        }
    }
    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// A store whose `gh` runner answers any GraphQL call with `json` (and
    /// asserts the call really is a `graphql` invocation). `refresh_board` reads
    /// only through the GraphQL runner, so this drives the whole board path.
    fn graphql_store(json: &'static str) -> GitHubStore {
        GitHubStore::with_runner("owner/repo", move |args| {
            assert!(
                args.contains(&"graphql"),
                "expected a graphql call, got {args:?}"
            );
            Ok(json.to_string())
        })
    }

    /// Seed `test-project`'s scan cache with `board`, as the previous read
    /// left it: a delta folds onto the scan, so an incremental test needs one
    /// (without it the store reads cold).
    fn seed_scan(board: &[IssueFile]) {
        let rows = board
            .iter()
            .enumerate()
            .map(|(i, f)| crate::board_rules::ScanRow {
                issue: f.clone(),
                number: i as i64 + 1,
                facts: Default::default(),
                entering: false,
            })
            .collect();
        crate::board_rules::write_tracker_scan(
            "test-project",
            &crate::board_rules::TrackerScan::new("github.com/owner/repo", false, rows),
        )
        .unwrap();
    }

    /// A minimal open `IssueFile` for a previous-board fixture.
    fn prev_issue(id: &str, column: &str, priority: u32) -> IssueFile {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: {priority}\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .expect("issue fixture parses");
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: crate::IssueHome::Local,
        }
    }

    #[test]
    fn refresh_board_cold_maps_open_issues_and_surfaces_the_budget() {
        let _iso = IsolatedHome::new("cold");
        // One GraphQL page of open issues: the node shape mirrors the REST
        // mapping (labels → id/status/column, fenced metadata block), and
        // `rateLimit` rides along.
        let json = r#"{"data":{"rateLimit":{"cost":11,"remaining":4989,"resetAt":"2026-09-08T01:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"c1"},"nodes":[
{"number":7,"title":"Do the thing","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"Prose here.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\npriority: 2\n```\n<!-- shelbi:end -->","labels":{"nodes":[{"name":"shelbi:id/do-thing"},{"name":"shelbi:status/in-progress"}]}},
{"number":3,"title":"Fresh","state":"OPEN","stateReason":null,"createdAt":"2026-08-03T00:00:00Z","updatedAt":"2026-08-03T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/fresh"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(None, &[]).unwrap();
        assert_eq!(read.board.len(), 2);
        // Canonical order: todo sorts before in-progress.
        assert_eq!(read.board[0].task.id, "fresh");
        assert_eq!(read.board[0].task.column, Column::todo());
        assert_eq!(read.board[1].task.id, "do-thing");
        assert_eq!(read.board[1].task.column, Column::in_progress());
        assert_eq!(read.board[1].task.workflow.as_deref(), Some("app"));
        assert_eq!(read.board[1].task.priority, 2);
        assert_eq!(read.board[1].body, "Prose here.");
        assert_eq!(read.board[0].home, gh_home(3), "the board index knows each home");
        assert_eq!(read.board[1].home, gh_home(7));
        // createdAt is carried, not collapsed onto updatedAt.
        assert_ne!(
            read.board[1].task.created_at,
            read.board[1].task.updated_at
        );

        // The budget rides back for the index envelope.
        assert_eq!(read.remaining, Some(4989));
        let expected_reset = DateTime::parse_from_rfc3339("2026-09-08T01:00:00Z")
            .unwrap()
            .timestamp();
        assert_eq!(read.reset, Some(expected_reset));

        // An ordinary open board (no open-plus-terminal-label issue) reports no
        // reopened pairs.
        assert!(read.reopened.is_empty(), "no reopened pairs on an ordinary board");
    }

    #[test]
    fn refresh_board_cold_captures_assignees_and_viewer_login() {
        let _iso = IsolatedHome::new("assignees");
        // A cold board read carries the authenticated `viewer { login }` and each
        // node's `assignees { nodes { login } }`. One issue is assigned to the
        // viewer, one to someone else, one to nobody — the Zen ownership gate
        // reads exactly these onto `IssueFile::tracker_assignees`.
        let json = r#"{"data":{"rateLimit":{"cost":1,"remaining":4999,"resetAt":"2026-09-08T01:00:00Z"},"viewer":{"login":"octocat"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"c1"},"nodes":[
{"number":1,"title":"mine","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-01T00:00:00Z","body":"","assignees":{"nodes":[{"login":"octocat"}]},"labels":{"nodes":[{"name":"shelbi:id/mine"},{"name":"shelbi:status/backlog"}]}},
{"number":2,"title":"theirs","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-01T00:00:00Z","body":"","assignees":{"nodes":[{"login":"someone-else"}]},"labels":{"nodes":[{"name":"shelbi:id/theirs"},{"name":"shelbi:status/backlog"}]}},
{"number":3,"title":"nobody","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-01T00:00:00Z","body":"","assignees":{"nodes":[]},"labels":{"nodes":[{"name":"shelbi:id/nobody"},{"name":"shelbi:status/backlog"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(None, &[]).unwrap();
        // The authenticated login rides back for the index to stamp.
        assert_eq!(read.viewer_login.as_deref(), Some("octocat"));

        let by_id = |id: &str| {
            read.board
                .iter()
                .find(|tf| tf.task.id == id)
                .unwrap_or_else(|| panic!("{id} on board"))
        };
        assert_eq!(by_id("mine").tracker_assignees, vec!["octocat".to_string()]);
        assert_eq!(by_id("theirs").tracker_assignees, vec!["someone-else".to_string()]);
        assert!(by_id("nobody").tracker_assignees.is_empty());
    }

    #[test]
    fn refresh_board_incremental_removes_closed_and_upserts_open() {
        let _iso = IsolatedHome::new("delta");
        // Previous open board: a (todo), b (review).
        let previous = vec![prev_issue("a", "todo", 0), prev_issue("b", "review", 0)];
        seed_scan(&previous);

        // Delta since the last refresh: `b` was closed as completed (leaves the
        // open index), `a` moved to in-progress (upserted), and a new `c` opened.
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T02:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"z"},"nodes":[
{"number":2,"title":"b","state":"CLOSED","stateReason":"COMPLETED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-08T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/b"},{"name":"shelbi:status/review"}]}},
{"number":1,"title":"a","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-08T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/a"},{"name":"shelbi:status/in-progress"}]}},
{"number":9,"title":"c","state":"OPEN","stateReason":null,"createdAt":"2026-09-08T00:00:00Z","updatedAt":"2026-09-08T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/c"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let since = Some(Utc::now());
        let read = store.refresh_board(since, &previous).unwrap();
        let ids: Vec<_> = read.board.iter().map(|f| f.task.id.clone()).collect();
        // b is gone (closed); a and c remain, in canonical order (todo < in-progress).
        assert_eq!(ids, vec!["c".to_string(), "a".to_string()]);
        // a's status was upserted from the delta.
        let a = read.board.iter().find(|f| f.task.id == "a").unwrap();
        assert_eq!(a.task.column, Column::in_progress());
        assert_eq!(read.remaining, Some(4999));
        // None of these transitions is an open-plus-terminal-label reopen.
        assert!(read.reopened.is_empty(), "no reopened pairs on an ordinary delta");
    }

    #[test]
    fn refresh_board_cold_surfaces_a_reopened_terminal_issue() {
        let _iso = IsolatedHome::new("cold-reopened");
        // A cold page with two open issues: an ordinary `todo` card and one a
        // human reopened on github.com — still open, still carrying its terminal
        // `shelbi:status/completed` label (the alias for `done`).
        let json = r#"{"data":{"rateLimit":{"remaining":4989,"resetAt":"2026-09-08T06:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"c"},"nodes":[
{"number":3,"title":"Fresh","state":"OPEN","stateReason":null,"createdAt":"2026-08-03T00:00:00Z","updatedAt":"2026-08-03T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/fresh"},{"name":"shelbi:status/todo"}]}},
{"number":7,"title":"Reopened","state":"OPEN","stateReason":"REOPENED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-08T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/reopened-one"},{"name":"shelbi:status/completed"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(None, &[]).unwrap();
        // The board renders the reopened issue in backlog (the status-move task's
        // mapping), so the stale terminal status survives only in `reopened`.
        assert_eq!(
            read.reopened,
            vec![("reopened-one".to_string(), "done".to_string())],
            "exactly the open-plus-terminal-label issue, normalized to `done`"
        );
        let reopened_card = read.board.iter().find(|f| f.task.id == "reopened-one").unwrap();
        assert_eq!(reopened_card.task.column, Column::backlog());
    }

    #[test]
    fn refresh_board_incremental_surfaces_a_reopened_terminal_issue() {
        let _iso = IsolatedHome::new("delta-reopened");
        // Previous open board holds an ordinary card. The delta since then: a
        // human reopened issue `r` on github.com — a reopen bumps `updatedAt`, so
        // it lands in the touched set, still open and still terminal-labelled.
        let previous = vec![prev_issue("a", "todo", 0)];
        seed_scan(&previous);
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T07:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"z"},"nodes":[
{"number":5,"title":"r","state":"OPEN","stateReason":"REOPENED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-08T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/r"},{"name":"shelbi:status/done"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(Some(Utc::now()), &previous).unwrap();
        assert_eq!(
            read.reopened,
            vec![("r".to_string(), "done".to_string())],
            "the reopened issue in the touched set is surfaced as a `done` pair"
        );
        let r = read.board.iter().find(|f| f.task.id == "r").unwrap();
        assert_eq!(r.task.column, Column::backlog(), "and renders in backlog");
    }

    #[test]
    fn refresh_board_incremental_is_a_noop_on_a_quiet_board() {
        let _iso = IsolatedHome::new("quiet");
        let previous = vec![prev_issue("a", "todo", 0)];
        seed_scan(&previous);
        // Zero touched nodes — a quiet tick. The previous board carries forward
        // unchanged, and the single point still reports the budget.
        let json = r#"{"data":{"rateLimit":{"remaining":4998,"resetAt":"2026-09-08T03:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(Some(Utc::now()), &previous).unwrap();
        assert_eq!(read.board.len(), 1);
        assert_eq!(read.board[0].task.id, "a");
        assert_eq!(read.remaining, Some(4998));
    }

    #[test]
    fn refresh_board_refolds_the_assignment_overlay_each_tick() {
        let _iso = IsolatedHome::new("overlay");
        // The overlay carries an owner for `a` that never bumps GitHub
        // `updatedAt`, so it can't ride in the delta — the tick must re-read it.
        crate::set_task_assignment("test-project", "a", Some("alpha")).unwrap();
        let previous = vec![prev_issue("a", "todo", 0)];
        seed_scan(&previous);
        // A quiet delta (no GitHub activity on `a`).
        let json = r#"{"data":{"rateLimit":{"remaining":5000,"resetAt":"2026-09-08T04:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}"#;
        let store = graphql_store(json);

        let read = store.refresh_board(Some(Utc::now()), &previous).unwrap();
        assert_eq!(read.board.len(), 1);
        assert_eq!(
            read.board[0].task.assigned_to.as_deref(),
            Some("alpha"),
            "the local assignment overlay is folded onto the board every tick"
        );
    }

    #[test]
    fn refresh_board_paginates_until_has_next_page_is_false() {
        let _iso = IsolatedHome::new("paginate");
        // Two pages: the first advertises a next page + cursor, the second ends
        // it. Both nodes must land in the board.
        let page1 = r#"{"data":{"rateLimit":{"remaining":4990,"resetAt":"2026-09-08T05:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":true,"endCursor":"CUR1"},"nodes":[
{"number":1,"title":"a","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-01T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/a"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let page2 = r#"{"data":{"rateLimit":{"remaining":4989,"resetAt":"2026-09-08T05:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":"CUR2"},"nodes":[
{"number":2,"title":"b","state":"OPEN","stateReason":null,"createdAt":"2026-08-02T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/b"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let call_rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            let n = call_rec.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                // First page must not carry an `after` cursor.
                assert!(!args.iter().any(|a| a.starts_with("after=")), "{args:?}");
                Ok(page1.to_string())
            } else {
                // Second page follows the first page's endCursor.
                assert!(
                    args.contains(&"after=CUR1"),
                    "second page must page on CUR1: {args:?}"
                );
                Ok(page2.to_string())
            }
        });

        let read = store.refresh_board(None, &[]).unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        let ids: Vec<_> = read.board.iter().map(|f| f.task.id.clone()).collect();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
        // The budget from the last page wins.
        assert_eq!(read.remaining, Some(4989));
    }

    // --- malformed metadata: reads render loudly (decision 6, 2026-09-14) -----

    /// A scoped `tracing` capture over `f`, returning everything it logged.
    /// Reproduced from `event_log.rs`'s test helper (private to that module) so
    /// the one-line malformed-block warning is assertable without a new
    /// dependency — `tracing-subscriber` is already a dev-dependency.
    fn capture_tracing<T>(f: impl FnOnce() -> T) -> (T, String) {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for BufWriter {
            type Writer = BufWriter;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(BufWriter(buf.clone()))
            .with_ansi(false)
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        let logs = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        (out, logs)
    }

    #[test]
    fn board_read_renders_a_malformed_issue_with_empty_metadata() {
        let _iso = IsolatedHome::new("malformed-board");
        // One open node whose fenced block holds unparseable YAML, with valid
        // id/status labels. The read must succeed and the card must keep its
        // title, number, column and id — only its metadata fields go empty.
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":71,"title":"Broken board","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: [oops\n```\n<!-- shelbi:end -->","labels":{"nodes":[{"name":"shelbi:id/brk-board"},{"name":"shelbi:status/in-progress"}]}}
]}}}}"#;
        let store = graphql_store(json);
        let read = store.refresh_board(None, &[]).unwrap();
        assert_eq!(read.board.len(), 1);
        let card = &read.board[0];
        assert_eq!(card.task.id, "brk-board");
        assert_eq!(card.task.title, "Broken board");
        assert_eq!(card.task.column, Column::in_progress());
        // Metadata fields are empty — the broken block contributed nothing.
        assert_eq!(card.task.priority, 0);
        assert!(card.task.workflow.is_none());
        assert!(card.task.branch.is_none());
    }

    #[test]
    fn single_issue_read_renders_a_malformed_issue_with_empty_metadata() {
        let _iso = IsolatedHome::new("malformed-get");
        let issue = r#"{"number":72,"title":"Broken get","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: [oops\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/brk-get"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let store = store_with(issue, "[]");
        let tf = store.get("brk-get").unwrap().expect("issue renders");
        assert_eq!(tf.task.id, "brk-get");
        assert_eq!(tf.task.title, "Broken get");
        assert_eq!(tf.task.column, Column::review());
        assert_eq!(tf.task.priority, 0);
        assert!(tf.task.workflow.is_none());
    }

    #[test]
    fn closed_history_read_renders_a_malformed_issue_with_empty_metadata() {
        let _iso = IsolatedHome::new("malformed-closed");
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":73,"title":"Broken closed","state":"CLOSED","stateReason":"COMPLETED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-07T00:00:00Z","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: [oops\n```\n<!-- shelbi:end -->","labels":{"nodes":[{"name":"shelbi:id/brk-closed"},{"name":"shelbi:status/done"}]}}
]}}}}"#;
        let store = graphql_store(json);
        let page = store.closed_page(None).unwrap();
        assert_eq!(page.issues.len(), 1);
        assert_eq!(page.issues[0].task.id, "brk-closed");
        assert_eq!(page.issues[0].task.title, "Broken closed");
        assert_eq!(page.issues[0].task.column, Column::done());
        assert_eq!(page.issues[0].task.priority, 0);
    }

    #[test]
    fn malformed_block_warns_once_per_distinct_failure() {
        let _iso = IsolatedHome::new("malformed-warn");
        clear_meta_warn_cache_for_test();

        // Reading the *same* unterminated-marker body twice warns exactly once —
        // the daemon re-reads the whole board every ~30s and must not flood.
        let unterminated = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":55,"title":"Broken","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: app\n","labels":{"nodes":[{"name":"shelbi:id/brk"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let store = graphql_store(unterminated);
        let (_, logs) = capture_tracing(|| {
            store.refresh_board(None, &[]).unwrap();
            store.refresh_board(None, &[]).unwrap();
        });
        let count = logs.matches("malformed shelbi metadata block").count();
        assert_eq!(count, 1, "the same body twice warns once: {logs}");
        assert!(logs.contains("brk"), "the warning names the issue: {logs}");
        assert!(
            logs.contains(META_END),
            "the warning names the parse failure: {logs}"
        );

        // The same issue (number 55) changed to a *different* malformed body — an
        // unparseable-YAML block — warns again, so the user sees the new break.
        let bad_yaml = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":55,"title":"Broken","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"Prose.\n\n<!-- shelbi:begin -->\n```yaml\nworkflow: [oops\n```\n<!-- shelbi:end -->","labels":{"nodes":[{"name":"shelbi:id/brk"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let store = graphql_store(bad_yaml);
        let (_, logs2) = capture_tracing(|| {
            store.refresh_board(None, &[]).unwrap();
        });
        let count2 = logs2.matches("malformed shelbi metadata block").count();
        assert_eq!(count2, 1, "a different break on the same issue warns again: {logs2}");
    }

    // --- label overflow: complete a truncated label page (F9) -----------------

    #[test]
    fn board_read_completes_a_truncated_label_page() {
        let _iso = IsolatedHome::new("label-overflow");
        // The board node reports 10 non-shelbi labels and `hasNextPage: true` on
        // its label connection — the `shelbi:id/*` and `shelbi:status/*` anchors
        // sit past position ten. The follow-up `IssueLabels` query returns them,
        // so the card renders under its id in its column, not its bare number.
        let board = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":88,"title":"Many labels","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","labels":{"pageInfo":{"hasNextPage":true,"endCursor":"LC1"},"nodes":[{"name":"a1"},{"name":"a2"},{"name":"a3"},{"name":"a4"},{"name":"a5"},{"name":"a6"},{"name":"a7"},{"name":"a8"},{"name":"a9"},{"name":"a10"}]}}
]}}}}"#;
        let label_page = r#"{"data":{"rateLimit":{"remaining":4998},"repository":{"issue":{"labels":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"name":"shelbi:id/over"},{"name":"shelbi:status/in-progress"},{"name":"a11"}]}}}}}"#;
        let saw_followup = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = saw_followup.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            let joined = args.join(" ");
            if joined.contains("IssueLabels") {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                // The follow-up must target the truncated issue on its cursor.
                assert!(joined.contains("number=88"), "labels for #88: {joined}");
                assert!(joined.contains("after=LC1"), "on the label cursor: {joined}");
                Ok(label_page.to_string())
            } else {
                Ok(board.to_string())
            }
        });

        let read = store.refresh_board(None, &[]).unwrap();
        assert!(
            saw_followup.load(std::sync::atomic::Ordering::SeqCst),
            "the label-overflow follow-up query must fire"
        );
        assert_eq!(read.board.len(), 1);
        let card = &read.board[0];
        assert_eq!(card.task.id, "over", "rendered under its shelbi id, not #88");
        assert_eq!(card.task.column, Column::in_progress());
    }

    #[test]
    fn board_read_issues_no_label_followup_when_labels_fit() {
        let _iso = IsolatedHome::new("labels-fit");
        // Ten-or-fewer labels: `hasNextPage: false`, so the common case pays no
        // extra request — the runner is called exactly once (the board page).
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"number":91,"title":"Few labels","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","labels":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"name":"shelbi:id/few"},{"name":"shelbi:status/todo"}]}}
]}}}}"#;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(
                !args.join(" ").contains("IssueLabels"),
                "no label follow-up for a fitting label set"
            );
            Ok(json.to_string())
        });
        let read = store.refresh_board(None, &[]).unwrap();
        assert_eq!(read.board[0].task.id, "few");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "no extra request in the common case"
        );
    }

    // --- null cursor: a missing cursor is a malformed response ----------------

    #[test]
    fn board_read_null_cursor_falls_back_to_rest() {
        let _iso = IsolatedHome::new("null-cursor-board");
        // `hasNextPage: true` with a null `endCursor` must not be accepted as the
        // last page — it fails the GraphQL read, which `refresh_board` routes to
        // the REST open list with `rest_fallback: true` rather than publishing a
        // short board.
        let store = GitHubStore::with_runner("owner/repo", |args| {
            if args.contains(&"graphql") {
                Ok(r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":true,"endCursor":null},"nodes":[
{"number":1,"title":"a","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/a"},{"name":"shelbi:status/todo"}]}}
]}}}}"#.to_string())
            } else {
                Ok(r#"{"number":5,"title":"Rest one","state":"open","labels":[{"name":"shelbi:id/rest-one"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#.to_string())
            }
        });
        let read = store.refresh_board(None, &[]).unwrap();
        assert!(read.rest_fallback, "a null cursor falls back to REST");
        assert_eq!(read.board.len(), 1);
        assert_eq!(read.board[0].task.id, "rest-one");
    }

    #[test]
    fn closed_page_null_cursor_fails_the_read() {
        let _iso = IsolatedHome::new("null-cursor-closed");
        // The same rule on the closed-history path: `graphql_closed_page` fails
        // rather than reporting a short "last page".
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T09:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":true,"endCursor":null},"nodes":[
{"number":40,"title":"shipped","state":"CLOSED","stateReason":"COMPLETED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-07T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/shipped"},{"name":"shelbi:status/done"}]}}
]}}}}"#;
        let store = graphql_store(json);
        let err = match store.graphql_closed_page(None, false) {
            Ok(_) => panic!("a null cursor must fail the closed-history read"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("endCursor"),
            "the closed-history read fails naming the missing cursor: {err}"
        );
    }

    #[test]
    fn refresh_board_falls_back_to_rest_on_a_graphql_errors_array() {
        let _iso = IsolatedHome::new("fallback-errors");
        // A non-rate-limit GraphQL failure (here an `errors` array — the shape a
        // GHES host or a token missing GraphQL scope returns) falls back to the
        // REST open list rather than failing the whole refresh. The runner
        // answers the GraphQL call with the errors array and the REST list with
        // one open issue.
        let store = GitHubStore::with_runner("owner/repo", |args| {
            if args.contains(&"graphql") {
                Ok(
                    r#"{"data":null,"errors":[{"message":"Something went wrong while fetching"}]}"#
                        .to_string(),
                )
            } else {
                Ok(r#"{"number":5,"title":"Rest one","state":"open","labels":[{"name":"shelbi:id/rest-one"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#.to_string())
            }
        });

        let read = store.refresh_board(None, &[]).unwrap();
        assert_eq!(read.board.len(), 1);
        assert_eq!(read.board[0].task.id, "rest-one");
        // A REST fallback carries no GraphQL budget.
        assert_eq!(read.remaining, None);
        assert_eq!(read.reset, None);
    }

    #[test]
    fn refresh_board_delta_falls_back_to_a_full_rest_open_read() {
        let _iso = IsolatedHome::new("fallback-delta");
        // A GHES host that doesn't support `filterBy.since` fails the delta query;
        // the fallback is a *full* REST open read that replaces the previous board
        // (the stale card is gone, the live one is in).
        let previous = vec![prev_issue("stale", "todo", 0)];
        let store = GitHubStore::with_runner("owner/repo", |args| {
            if args.contains(&"graphql") {
                Err(Error::Command {
                    cmd: "gh api graphql".into(),
                    status: "HTTP 400".into(),
                    stderr: "Field 'filterBy' doesn't exist on type 'IssueConnection'".into(),
                })
            } else {
                Ok(r#"{"number":1,"title":"a","state":"open","labels":[{"name":"shelbi:id/a"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#.to_string())
            }
        });

        let read = store.refresh_board(Some(Utc::now()), &previous).unwrap();
        let ids: Vec<_> = read.board.iter().map(|f| f.task.id.clone()).collect();
        assert_eq!(ids, vec!["a".to_string()], "the full REST read replaces the previous board");
        assert_eq!(read.remaining, None);
    }

    #[test]
    fn refresh_board_propagates_a_graphql_rate_limit_error() {
        let _iso = IsolatedHome::new("ratelimit");
        // A rate limit is NOT a fallback trigger: it propagates so the daemon
        // leaves the index untouched and the Phase 3 governor sees it — and the
        // REST path (a separate budget) is never touched.
        let rest_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = rest_called.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            if args.contains(&"graphql") {
                Err(Error::Command {
                    cmd: "gh api graphql".into(),
                    status: "HTTP 403".into(),
                    stderr: "API rate limit exceeded; x-ratelimit-reset: 1800000000".into(),
                })
            } else {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(String::new())
            }
        });

        let err = store.refresh_board(None, &[]).unwrap_err();
        assert!(
            crate::gh_retry::is_rate_limit_error(&err),
            "a rate limit propagates rather than falling back: {err}"
        );
        assert!(
            !rest_called.load(std::sync::atomic::Ordering::SeqCst),
            "the REST list must not be called on a rate limit"
        );
    }

    /// The orphaned-session check reads an issue that may have just closed, and
    /// so left the index with its number. The process that refreshed the board
    /// remembers it: one REST read, no id search first.
    #[test]
    fn an_issue_that_closed_is_read_in_one_request() {
        let _iso = IsolatedHome::new("closed-one-read");
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let world: crate::tracker_sim::github::GhShared = Default::default();
        world.lock().unwrap().issues.push(serde_json::json!({
            "number": 7, "title": "Fresh", "body": "", "state": "open",
            "labels": [{ "name": "shelbi:id/fresh" }, { "name": "shelbi:status/in-progress" }],
            "assignees": [{ "login": "ada" }],
            "html_url": "https://github.com/owner/repo/issues/7",
            "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
        }));
        let answer = crate::tracker_sim::github::gh_world_runner(world.clone());
        let log = sent.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            log.lock().unwrap().push(args.join(" "));
            answer(args)
        });
        let open = store.refresh_board(None, &[]).unwrap();
        assert_eq!(open.board.len(), 1);
        {
            let mut w = world.lock().unwrap();
            w.issues[0]["state"] = serde_json::json!("closed");
            w.issues[0]["state_reason"] = serde_json::json!("completed");
            w.touch(7);
        }
        assert!(store.refresh_board(Some(Utc::now()), &open.board).unwrap().board.is_empty());

        sent.lock().unwrap().clear();
        let read = store.get("fresh").unwrap().expect("a closed issue still reads");
        assert_eq!(read.task.column, Column::done());
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert!(sent[0].contains("repos/owner/repo/issues/7"), "{sent:#?}");
    }

    #[test]
    fn refresh_board_incremental_sends_the_since_variable() {
        let _iso = IsolatedHome::new("since-var");
        // GitHub's `updatedAt` has whole seconds, so the watermark goes out as
        // the start of its second.
        let since = DateTime::parse_from_rfc3339("2026-09-01T12:00:00.654321Z")
            .unwrap()
            .with_timezone(&Utc);
        let json = r#"{"data":{"rateLimit":{"remaining":5000,"resetAt":"2026-09-08T06:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}"#;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec = seen.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            Ok(json.to_string())
        });
        seed_scan(&[]);
        store.refresh_board(Some(since), &[]).unwrap();
        let call = &seen.lock().unwrap()[0];
        assert!(
            call.contains("since=2026-09-01T12:00:00+00:00"),
            "the delta query carries the since watermark: {call}"
        );
    }

    #[test]
    fn closed_page_cold_maps_the_first_page_and_carries_the_next_cursor() {
        let _iso = IsolatedHome::new("closed-page");
        // One page of 50-limit closed history: a completed + a canceled issue,
        // and `hasNextPage` so a "load more" cursor is offered. The node shape is
        // the same as the board index (labels → id/status/column).
        let json = r#"{"data":{"rateLimit":{"remaining":4999,"resetAt":"2026-09-08T07:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":true,"endCursor":"PAGE2"},"nodes":[
{"number":40,"title":"shipped","state":"CLOSED","stateReason":"COMPLETED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-07T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/shipped"},{"name":"shelbi:status/done"}]}},
{"number":39,"title":"dropped","state":"CLOSED","stateReason":"NOT_PLANNED","createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-09-06T00:00:00Z","body":"","labels":{"nodes":[{"name":"shelbi:id/dropped"},{"name":"shelbi:status/canceled"}]}}
]}}}}"#;
        let store = graphql_store(json);

        let page = store.closed_page(None).unwrap();
        assert_eq!(page.issues.len(), 2);
        // Newest-updated first, as the query orders it.
        assert_eq!(page.issues[0].task.id, "shipped");
        assert_eq!(page.issues[0].task.column, Column::done());
        assert_eq!(page.issues[1].task.column, Column::canceled());
        assert_eq!(page.issues[0].home, gh_home(40), "closed history knows its home");
        assert_eq!(page.issues[1].home, gh_home(39));
        // A next page is offered.
        assert_eq!(page.next_cursor.as_deref(), Some("PAGE2"));
        assert_eq!(page.remaining, Some(4999));
    }

    #[test]
    fn closed_page_sends_the_states_closed_query_and_a_load_more_cursor() {
        let _iso = IsolatedHome::new("closed-args");
        let json = r#"{"data":{"rateLimit":{"remaining":4998,"resetAt":"2026-09-08T07:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}"#;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec = seen.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            Ok(json.to_string())
        });

        // First page: the CLOSED query, no `after`.
        let page = store.closed_page(None).unwrap();
        assert!(page.next_cursor.is_none(), "last page offers no cursor");
        // Load more: the same query, this time carrying the caller's cursor.
        store.closed_page(Some("PAGE2")).unwrap();

        let calls = seen.lock().unwrap();
        assert!(
            calls[0].contains("BoardClosed") && calls[0].contains("states: [CLOSED]"),
            "the first page uses the GraphQL BoardClosed query: {}",
            calls[0]
        );
        assert!(
            !calls[0].contains("after="),
            "the first page carries no cursor: {}",
            calls[0]
        );
        assert!(
            calls[1].contains("after=PAGE2"),
            "a load-more page follows the caller's cursor: {}",
            calls[1]
        );
    }

    #[test]
    fn closed_page_falls_back_to_the_rest_closed_sweep_off_graphql() {
        let _iso = IsolatedHome::new("closed-fallback");
        // A non-rate-limit GraphQL failure falls back to the REST `state=closed`
        // list (newest-closed first), never failing the read.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec = seen.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            if args.contains(&"graphql") {
                Ok(r#"{"data":null,"errors":[{"message":"Field 'filterBy' doesn't exist"}]}"#
                    .to_string())
            } else {
                Ok(r#"{"number":8,"title":"old","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/old"},{"name":"shelbi:status/done"}],"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}"#.to_string())
            }
        });

        let page = store.closed_page(None).unwrap();
        assert_eq!(page.issues.len(), 1);
        assert_eq!(page.issues[0].task.id, "old");
        assert!(page.next_cursor.is_none(), "the REST fallback is one page");
        let calls = seen.lock().unwrap();
        assert!(
            calls.iter().any(|c| c.contains("state=closed")),
            "the fallback sweeps state=closed: {calls:?}"
        );
    }

    #[test]
    fn closed_page_propagates_a_graphql_rate_limit_error() {
        let _iso = IsolatedHome::new("closed-ratelimit");
        // A rate limit is terminal — it must propagate so the caller leaves the
        // cached page untouched, never hammering REST as a fallback.
        let store = GitHubStore::with_runner("owner/repo", |_args| {
            Err(Error::Command {
                cmd: "gh api graphql".into(),
                status: "HTTP 403".into(),
                stderr: "API rate limit exceeded".into(),
            })
        });
        let err = store.closed_page(None).unwrap_err();
        assert!(
            crate::gh_retry::is_rate_limit_error(&err),
            "a rate limit propagates: {err:?}"
        );
    }

    #[test]
    fn gh_error_detail_includes_the_response_body_where_the_422_lives() {
        // `gh api` puts the field-level reason in the JSON body on stdout; a
        // stderr-only capture used to drop it. The combined detail keeps both.
        let stderr = "gh: Validation Failed (HTTP 422)";
        let stdout = r#"{"message":"Validation Failed","errors":[{"resource":"Label","field":"name","message":"name is too long (maximum is 50 characters)"}],"status":"422"}"#;
        let detail = combine_gh_error_detail(stderr, stdout);
        assert!(detail.contains("Validation Failed (HTTP 422)"));
        assert!(detail.contains("name is too long (maximum is 50 characters)"));

        // Body-only (gh wrote nothing to stderr) still surfaces the reason.
        let body_only = combine_gh_error_detail("", stdout);
        assert!(body_only.contains("name is too long"));

        // Stderr-only (a non-`api` failure) is preserved verbatim.
        assert_eq!(
            combine_gh_error_detail("could not resolve host", ""),
            "could not resolve host"
        );
    }

    // --- fresh single-issue fetch (plan §3) ----------------------------------

    /// An isolated `SHELBI_HOME` (so a test's board-index writes and assignment
    /// overlay reads land in a temp dir, never the real `~/.shelbi`) that also
    /// resets the process-global issue caches. Holds the crate test lock because
    /// `set_var` and the caches are process-global.
    pub(crate) struct HomeGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<String>,
        home: std::path::PathBuf,
    }
    impl HomeGuard {
        pub(crate) fn new(tag: &str) -> Self {
            let lock = crate::test_lock::LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = std::env::temp_dir().join(format!(
                "shelbi-gh-fetch-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var("SHELBI_HOME").ok();
            std::env::set_var("SHELBI_HOME", &home);
            clear_issue_caches_for_test();
            Self {
                _lock: lock,
                prev,
                home,
            }
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// A store whose runner records every call and answers from `f`.
    fn graphql_recorder<F>(f: F) -> (GitHubStore, Calls)
    where
        F: Fn(&[&str]) -> Result<String> + Send + Sync + 'static,
    {
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            f(args)
        });
        (store, calls)
    }

    /// The recorded `gh api graphql` calls.
    fn graphql_calls(calls: &Calls) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("graphql"))
            .cloned()
            .collect()
    }

    /// The recorded REST `gh api -X GET` calls (never a GraphQL call).
    fn rest_calls(calls: &Calls) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("-X GET") && !c.contains("graphql"))
            .cloned()
            .collect()
    }

    /// One REST issue object (the [`GhIssue`] wire shape — snake_case, a flat
    /// `labels` array). `reason` empty → `null`. `pr` marks it a pull request.
    #[allow(clippy::too_many_arguments)]
    fn rest_issue_json(
        number: i64,
        id: &str,
        status: &str,
        state: &str,
        reason: &str,
        body: &str,
        updated: &str,
        pr: bool,
    ) -> String {
        let reason_json = if reason.is_empty() {
            "null".to_string()
        } else {
            format!("\"{reason}\"")
        };
        let pr_field = if pr {
            r#","pull_request":{"url":"https://api.github.com/repos/owner/repo/pulls/1"}"#
        } else {
            ""
        };
        format!(
            r#"{{"number":{number},"title":"T {id}","state":"{state}","state_reason":{reason_json},"created_at":"2026-01-01T00:00:00Z","updated_at":"{updated}","body":"{body}","labels":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/{status}"}}]{pr_field}}}"#
        )
    }

    /// A raw `gh api --include` `200` response: status line, an optional `Etag`,
    /// the REST rate-limit headers, a blank line, then the issue body.
    fn rest_200_raw(issue_json: &str, etag: Option<&str>) -> String {
        let etag_line = etag.map(|e| format!("Etag: {e}\r\n")).unwrap_or_default();
        format!(
            "HTTP/2.0 200 OK\r\n{etag_line}x-ratelimit-remaining: 4999\r\nx-ratelimit-reset: 9999999999\r\n\r\n{issue_json}\n"
        )
    }

    /// A raw `--include` `304 Not Modified` response: status line, echoed `Etag`,
    /// REST rate-limit headers, and an empty body — exactly the shape
    /// [`run_gh_conditional`] hands back for a conditional-GET hit.
    fn rest_304_raw(etag: &str) -> String {
        format!(
            "HTTP/2.0 304 Not Modified\r\nEtag: {etag}\r\nx-ratelimit-remaining: 4999\r\nx-ratelimit-reset: 9999999999\r\n\r\n"
        )
    }

    /// A raw `--include` `404 Not Found` response with the API's JSON error body.
    fn rest_404_raw() -> String {
        "HTTP/2.0 404 Not Found\r\nx-ratelimit-remaining: 4998\r\n\r\n{\"message\":\"Not Found\"}\n"
            .to_string()
    }

    /// One GraphQL issue node (the shape [`GhIssueNode`] parses). `reason` empty
    /// → `null`.
    fn gql_node(
        number: i64,
        id: &str,
        status: &str,
        state: &str,
        reason: &str,
        body: &str,
        updated: &str,
    ) -> String {
        let reason_json = if reason.is_empty() {
            "null".to_string()
        } else {
            format!("\"{reason}\"")
        };
        format!(
            r#"{{"number":{number},"title":"T {id}","state":"{state}","stateReason":{reason_json},"createdAt":"2026-01-01T00:00:00Z","updatedAt":"{updated}","body":"{body}","labels":{{"nodes":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/{status}"}}]}}}}"#
        )
    }

    fn gql_single(node: &str) -> String {
        format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999,"resetAt":"2026-01-01T01:00:00Z"}},"repository":{{"issue":{node}}}}}}}"#
        )
    }

    fn gql_search(number: i64) -> String {
        format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999}},"search":{{"nodes":[{{"number":{number}}}]}}}}}}"#
        )
    }

    /// An `IdSearch` response that resolves to nothing — the shape the search
    /// returns for an id whose issue was deleted or never carried the label.
    fn gql_search_empty() -> String {
        r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#.to_string()
    }

    fn gql_aliased(nodes: &[(usize, &str)]) -> String {
        let inner: Vec<String> = nodes.iter().map(|(k, n)| format!("\"i{k}\":{n}")).collect();
        format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{{}}}}}}}"#,
            inner.join(",")
        )
    }

    fn idx_issue(id: &str, column: &str, updated: &str) -> IssueFile {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: 0\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: {updated}\n"
        ))
        .expect("issue fixture parses");
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: crate::IssueHome::Local,
        }
    }

    /// Publish a board index for `project` with an explicit id→number map.
    fn write_test_index(project: &str, numbers: &[(&str, i64)], board: Vec<IssueFile>) {
        let mut idx = crate::board_index::BoardIndex::fresh_at(
            board,
            numbers.iter().map(|(id, n)| (id.to_string(), *n)).collect(),
            Utc::now().to_rfc3339(),
            None,
            None,
        );
        // Every test store is bound to `owner/repo`, so stamp the identity its
        // reads validate against — otherwise the identity gate would treat the
        // seeded index as another repository's board and resolve nothing from it.
        idx.repo = Some(crate::board_index::github_board_repo("owner/repo"));
        crate::board_index::write_board_index(project, &idx).unwrap();
    }

    #[test]
    fn index_number_ignores_an_index_stamped_for_another_repository() {
        // AC: with an index stamped for one repository and the store bound to
        // another, `index_number` resolves no id — the retargeted project's stale
        // id→number map must never resolve a write target for the new repository.
        let _home = HomeGuard::new("idxnum-mismatch");
        let mut idx = crate::board_index::BoardIndex::fresh_at(
            vec![idx_issue("foo", "todo", "2026-08-01T00:00:00Z")],
            vec![("foo".to_string(), 7)],
            Utc::now().to_rfc3339(),
            None,
            None,
        );
        idx.repo = Some(crate::board_index::github_board_repo("other/repo"));
        crate::board_index::write_board_index("test-project", &idx).unwrap();

        // The store is bound to `owner/repo`; the on-disk index describes
        // `other/repo`, so it resolves nothing.
        let (store, _calls) = graphql_recorder(|_args| Ok(String::new()));
        assert_eq!(
            store.index_number("foo"),
            None,
            "a mismatched-repo index resolves no number"
        );

        // Bracket the negative: re-stamped for the store's own repo, it resolves.
        idx.repo = Some(crate::board_index::github_board_repo("owner/repo"));
        crate::board_index::write_board_index("test-project", &idx).unwrap();
        assert_eq!(store.index_number("foo"), Some(7));
    }

    #[test]
    fn fetch_reads_one_issue_via_a_single_rest_get_and_no_graphql() {
        // AC: an action read of a resolved number sends one REST
        // `GET repos/<owner>/<repo>/issues/<number>` and records no GraphQL.
        let _home = HomeGuard::new("fetch");
        let issue = rest_issue_json(7, "foo", "in-progress", "open", "", "Fresh body", "2026-08-02T00:00:00Z", false);
        let raw = rest_200_raw(&issue, Some(r#"W/"abc""#));
        let (store, calls) = graphql_recorder(move |_args| Ok(raw.clone()));

        let tf = store.fetch(7).unwrap().expect("issue exists");
        assert_eq!(tf.task.id, "foo");
        assert_eq!(tf.home, gh_home(7));
        assert_eq!(tf.task.column, Column::in_progress());
        assert_eq!(tf.body, "Fresh body");
        let rest = rest_calls(&calls);
        assert_eq!(rest.len(), 1, "one single-issue REST GET");
        assert!(
            rest[0].contains("repos/owner/repo/issues/7") && !rest[0].contains("--paginate"),
            "the one call is the by-number issue GET, not a paginated list: {}",
            rest[0]
        );
        assert!(graphql_calls(&calls).is_empty(), "no GraphQL request");
        // The first read of a number in a fresh process carries no If-None-Match.
        assert!(!rest[0].contains("If-None-Match"), "first read is unconditional: {}", rest[0]);
    }

    #[test]
    fn fetch_returns_none_for_a_404() {
        let _home = HomeGuard::new("fetch-404");
        let (store, _calls) = graphql_recorder(|_args| Ok(rest_404_raw()));
        assert!(store.fetch(404).unwrap().is_none(), "a 404 is no such issue");
    }

    #[test]
    fn fetch_returns_none_for_a_number_that_names_a_pull_request() {
        // AC: REST `/issues/<n>` returns the PR where GraphQL returned null; the
        // `is_pull_request` guard reproduces "no such issue".
        let _home = HomeGuard::new("fetch-pr");
        let issue = rest_issue_json(1, "pr", "todo", "open", "", "a PR", "2026-08-02T00:00:00Z", true);
        let raw = rest_200_raw(&issue, None);
        let (store, _calls) = graphql_recorder(move |_args| Ok(raw.clone()));
        assert!(store.fetch(1).unwrap().is_none(), "a pull request is not an issue");
    }

    #[test]
    fn fetch_sends_if_none_match_after_a_200_and_a_304_returns_the_cached_issue() {
        // AC: once the process holds a cached copy with its validator, the read
        // carries `If-None-Match`; a 304 returns the cached issue as a success.
        let _home = HomeGuard::new("fetch-304");
        let issue = rest_issue_json(9, "foo", "in-progress", "open", "", "First body", "2026-08-02T00:00:00Z", false);
        let raw200 = rest_200_raw(&issue, Some(r#""etag-v1""#));
        let raw304 = rest_304_raw(r#""etag-v1""#);
        let n = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let nn = n.clone();
        let (store, calls) = graphql_recorder(move |_args| {
            let mut g = nn.lock().unwrap();
            *g += 1;
            if *g == 1 { Ok(raw200.clone()) } else { Ok(raw304.clone()) }
        });

        let first = store.fetch(9).unwrap().expect("issue exists");
        assert_eq!(first.body, "First body");
        let second = store.fetch(9).unwrap().expect("304 returns the cached copy");
        assert_eq!(second.body, "First body", "a 304 hands back the cached body");

        let rest = rest_calls(&calls);
        assert_eq!(rest.len(), 2, "each read is one live REST request");
        assert!(!rest[0].contains("If-None-Match"), "first read is unconditional: {}", rest[0]);
        assert!(
            rest[1].contains(r#"If-None-Match: "etag-v1""#),
            "the second read replays the stored validator: {}",
            rest[1]
        );
    }

    #[test]
    fn a_304_refolds_the_current_assignment_overlay_not_the_cached_owner() {
        // Regression (review-panel-isn't-built-after-a-load): the local
        // assignment overlay is never written to GitHub, so assigning a
        // workspace does not bump the issue's ETag. A long-lived process (the
        // sidebar) therefore keeps getting `304`s and, before this fix, kept
        // serving the `assigned_to` it folded in when the `200` first cached the
        // body. That stranded a freshly review-loaded task showing its *dev*
        // owner forever, which the open path misread as "queued" and tried to
        // re-load onto a busy slot ("no free review workspace").
        //
        // The task starts assigned to the dev workspace `alpha`; the `200`
        // caches it. The overlay is then moved to the `review` slot (a local
        // write that leaves the ETag untouched), and the next read comes back
        // `304`. The returned copy must reflect the *current* overlay (`review`),
        // exactly as the `200` branch would — not the stale cached `alpha`.
        let _home = HomeGuard::new("fetch-304-refold-overlay");
        crate::set_task_assignment("test-project", "foo", Some("alpha")).unwrap();

        let issue = rest_issue_json(9, "foo", "serving", "open", "", "Body", "2026-08-02T00:00:00Z", false);
        let raw200 = rest_200_raw(&issue, Some(r#""etag-v1""#));
        let raw304 = rest_304_raw(r#""etag-v1""#);
        let n = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let nn = n.clone();
        let (store, _calls) = graphql_recorder(move |_args| {
            let mut g = nn.lock().unwrap();
            *g += 1;
            if *g == 1 { Ok(raw200.clone()) } else { Ok(raw304.clone()) }
        });

        let first = store.fetch(9).unwrap().expect("issue exists");
        assert_eq!(
            first.task.assigned_to.as_deref(),
            Some("alpha"),
            "the 200 folds in the dev owner current at cache time"
        );

        // The task is loaded onto the review slot — a local overlay write that
        // never touches the issue body or its ETag.
        crate::set_task_assignment("test-project", "foo", Some("review")).unwrap();

        let second = store.fetch(9).unwrap().expect("304 returns the cached copy");
        assert_eq!(
            second.task.assigned_to.as_deref(),
            Some("review"),
            "a 304 must re-fold the live overlay, not serve the stale cached owner"
        );
    }

    /// Regression (this task, the `changed=1`-every-tick half): a `get` on a
    /// serving (overlay-assigned) task writes its index entry through
    /// `refresh_index_entry` carrying the *same* `assigned_to` the daemon's board
    /// read folds in. Before #1393 the write-through could carry a stale owner (a
    /// `304` served the cached dev owner), so the daemon's re-fold flipped it back
    /// every tick and `board_diff_count` reported `changed=1` on an otherwise
    /// quiet board while a review slot served. With the overlay re-folded on every
    /// read, the write-through form matches the fold and the ping-pong is gone.
    #[test]
    fn a_get_on_a_serving_task_writes_the_overlay_owner_into_the_index() {
        let _home = HomeGuard::new("serving-get-no-churn");
        // The published index already carries the task owned by the review slot,
        // exactly as the daemon's overlay-folding board read published it.
        crate::set_task_assignment("test-project", "foo", Some("review")).unwrap();
        write_test_index(
            "test-project",
            &[("foo", 9)],
            vec![idx_issue("foo", "review", "2026-08-02T00:00:00Z")],
        );
        // A live single-issue read (as the review panel's loop does each tick).
        let issue = rest_issue_json(9, "foo", "review", "open", "", "Body", "2026-08-02T00:00:00Z", false);
        let raw = rest_200_raw(&issue, Some(r#""etag-v1""#));
        let (store, _calls) = graphql_recorder(move |_args| Ok(raw.clone()));

        let got = store.get("foo").unwrap().expect("found");
        assert_eq!(got.task.assigned_to.as_deref(), Some("review"));

        // The write-through the `get` applied must carry the overlay owner, so the
        // daemon's next fold finds nothing to change (no spurious `changed=1`).
        let idx = crate::board_index::read_board_index("test-project").expect("index");
        let entry = idx.board.iter().find(|f| f.task.id == "foo").expect("entry");
        assert_eq!(
            entry.task.assigned_to.as_deref(),
            Some("review"),
            "the single-issue write-through carries the current overlay owner, matching the daemon fold"
        );
    }

    #[test]
    fn get_resolves_through_the_index_and_reads_the_edit_in_one_request() {
        // Acceptance: `issue show <id>` after an out-of-band edit prints the
        // edit, with one GraphQL request — the index gives the number, and the
        // single-issue fetch reads the live body/status.
        let _home = HomeGuard::new("getidx");
        write_test_index(
            "test-project",
            &[("foo", 7)],
            vec![idx_issue("foo", "todo", "2026-08-01T00:00:00Z")],
        );
        let issue = rest_issue_json(7, "foo", "in-progress", "open", "", "Edited on GitHub", "2026-08-03T00:00:00Z", false);
        let raw = rest_200_raw(&issue, Some(r#"W/"e""#));
        let (store, calls) = graphql_recorder(move |args| {
            let joined = args.join(" ");
            assert!(
                joined.contains("-X GET") && joined.contains("repos/owner/repo/issues/7"),
                "expected the by-number REST issue GET: {joined}"
            );
            Ok(raw.clone())
        });

        let tf = store.get("foo").unwrap().expect("issue exists");
        assert_eq!(tf.body, "Edited on GitHub");
        assert_eq!(tf.task.column, Column::in_progress());
        assert!(graphql_calls(&calls).is_empty(), "the index carried the number, so no GraphQL search");
        assert_eq!(
            rest_calls(&calls).len(),
            1,
            "exactly one REST request — the single-issue fetch"
        );
    }

    #[test]
    fn get_falls_back_to_search_for_a_done_task_not_in_the_index() {
        // Acceptance: `get` for a done task (absent from the open index) succeeds
        // via the search fallback.
        let _home = HomeGuard::new("getsearch");
        let issue = rest_issue_json(42, "done-task", "done", "closed", "completed", "done body", "2026-07-02T00:00:00Z", false);
        let raw = rest_200_raw(&issue, None);
        let (store, calls) = graphql_recorder(move |args| {
            if args.join(" ").contains("IdSearch") {
                Ok(gql_search(42))
            } else {
                Ok(raw.clone())
            }
        });

        let tf = store.get("done-task").unwrap().expect("found via search");
        assert_eq!(tf.task.id, "done-task");
        assert_eq!(tf.task.column, Column::done());
        // The id→number resolution stays on GraphQL; only the fetch half is REST.
        let g = graphql_calls(&calls);
        assert_eq!(g.len(), 1, "one GraphQL search resolves the number");
        assert!(g[0].contains("IdSearch"), "the resolution is the search: {}", g[0]);
        assert_eq!(rest_calls(&calls).len(), 1, "one REST fetch reads the issue");
    }

    // --- get_raw number-first resolution -------------------------------------

    #[test]
    fn get_raw_uses_the_indexed_number_and_never_searches_by_label() {
        // Acceptance: `get_raw` resolves via the published index's id→number map
        // with a single by-number fetch and no label lookup at all.
        let _home = HomeGuard::new("getraw-idx");
        write_test_index(
            "test-project",
            &[("foo", 7)],
            vec![idx_issue("foo", "todo", "2026-08-01T00:00:00Z")],
        );
        let node = gql_node(7, "foo", "in-progress", "OPEN", "", "body", "2026-08-03T00:00:00Z");
        let (store, calls) = graphql_recorder(move |args| {
            assert!(
                !args.iter().any(|a| a.contains("labels=shelbi:id/")),
                "the number is known, so no label list may be issued: {}",
                args.join(" ")
            );
            Ok(gql_single(&node))
        });

        let gh = store.get_raw("foo").unwrap().expect("resolved");
        assert_eq!(gh.number, 7);
        let all = calls.lock().unwrap();
        assert_eq!(all.len(), 1, "exactly one call: the by-number fetch");
        assert!(
            all[0].contains("graphql") && all[0].contains("query Issue"),
            "and it is the single-issue GraphQL fetch: {}",
            all[0]
        );
    }

    #[test]
    fn get_raw_resolving_twice_searches_by_label_at_most_once() {
        // Acceptance: two resolutions of the same id in one process issue at most
        // one label lookup — the second is served from the remembered number.
        let _home = HomeGuard::new("getraw-twice");
        let rest = r#"{"number":7,"title":"T foo","body":"","state":"open","labels":[{"name":"shelbi:id/foo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let node = gql_node(7, "foo", "todo", "OPEN", "", "body", "2026-08-02T00:00:00Z");
        let (store, calls) = graphql_recorder(move |args| {
            if args.contains(&"graphql") {
                Ok(gql_single(&node))
            } else {
                Ok(rest.to_string())
            }
        });

        let a = store.get_raw("foo").unwrap().expect("first resolution");
        assert_eq!(a.number, 7);
        let b = store.get_raw("foo").unwrap().expect("second resolution");
        assert_eq!(b.number, 7);

        let label_lists = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("labels=shelbi:id/"))
            .count();
        assert_eq!(
            label_lists, 1,
            "the second resolution is served from the remembered number"
        );
    }

    #[test]
    fn get_raw_drops_a_stale_indexed_number_and_falls_through() {
        // Acceptance: a cached/indexed number that no longer names the id does
        // not return the wrong issue — the stale mapping is dropped and
        // resolution falls through to the authoritative label search.
        let _home = HomeGuard::new("getraw-stale");
        write_test_index(
            "test-project",
            &[("foo", 7)],
            vec![idx_issue("foo", "todo", "2026-08-01T00:00:00Z")],
        );
        // Issue #7 now carries the `bar` identity, not `foo`.
        let stale = gql_node(7, "bar", "todo", "OPEN", "", "body", "2026-08-02T00:00:00Z");
        let authoritative = r#"{"number":9,"title":"T foo","body":"","state":"open","labels":[{"name":"shelbi:id/foo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = graphql_recorder(move |args| {
            if args.contains(&"graphql") {
                Ok(gql_single(&stale))
            } else {
                Ok(authoritative.to_string())
            }
        });

        let gh = store.get_raw("foo").unwrap().expect("resolved via the label search");
        assert_eq!(gh.number, 9, "the stale #7 mapping is dropped; the label search wins");
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains("labels=shelbi:id/foo")),
            "resolution fell through to the authoritative label search"
        );
    }

    /// A native, un-migrated GitHub issue node (no `shelbi:id/*` label), so the
    /// board renders it under its number and `get_raw` reaches it by all-digit
    /// id. Answers the by-number GraphQL fetch; write endpoints echo `write`.
    fn native_issue_store(number: i64, write: &'static str) -> (GitHubStore, Calls) {
        let node = format!(
            r#"{{"number":{number},"title":"Native issue","state":"OPEN","stateReason":null,"createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"Native body","labels":{{"nodes":[]}}}}"#
        );
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                return Ok(write.to_string());
            }
            if args.contains(&"graphql") {
                return Ok(gql_single(&node));
            }
            // A REST read (a label list, or the closed-status label ensure): the
            // all-digit route resolves by number, so no label list should fire.
            Ok(String::new())
        });
        (store, calls)
    }

    #[test]
    fn move_status_acts_on_an_unmigrated_native_issue_by_number() {
        // Acceptance: an un-migrated issue (rendered under its number) is moved
        // through `get_raw`'s all-digit route. The single verified PATCH targets
        // the native issue #1234, so it applies the status label and closes it in
        // one write — no separate `PUT .../labels`.
        let _home = HomeGuard::new("native-move");
        // The verified PATCH returns the native issue now labeled `done` and
        // closed (a native issue carries no id anchor, so the status label is the
        // only one after the move).
        let after = r#"{"number":1234,"title":"Native issue","body":"Native body","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:status/done"}],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = native_issue_store(1234, after);
        let mv = store
            .move_status("1234", &Column::done(), "accept")
            .unwrap()
            .expect("status changed");
        assert_eq!(mv.to, Column::done());
        let calls = calls.lock().unwrap();
        // One PATCH targeting the native issue carries the label swap and the
        // close together.
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/1234"])
            .expect("the verified PATCH targets the native issue #1234");
        assert!(
            patch.contains("labels[]=shelbi:status/done"),
            "the status label is applied on the native issue's PATCH"
        );
        assert!(patch.contains("state=closed"), "the terminal move closes the native issue");
        // No separate label PUT — the move is a single write.
        assert!(call_containing(&calls, &["-X PUT", "/labels"]).is_none());
    }

    #[test]
    fn set_fields_acts_on_an_unmigrated_native_issue_by_number() {
        let _home = HomeGuard::new("native-set");
        // The PATCH response is the canonical post-write issue `set_fields` now
        // publishes, so it must parse as a `GhIssue`.
        let after = r#"{"number":1234,"title":"Native issue","body":"Native body","state":"open","labels":[{"name":"shelbi:id/1234"}],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = native_issue_store(1234, after);
        store
            .set_fields(
                "1234",
                IssueFields {
                    branch: Some(Some("jlong/native".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        let calls = calls.lock().unwrap();
        let patch = call_containing(&calls, &["-X PATCH", "repos/owner/repo/issues/1234"])
            .expect("body PATCH on the native issue");
        assert!(patch.contains("branch: jlong/native"));
        assert!(patch.contains("labels[]=shelbi:id/1234"), "settings bring the id label: {patch}");
    }

    #[test]
    fn set_fields_reports_an_id_label_github_did_not_add() {
        let _home = HomeGuard::new("native-set-unlabeled");
        let after = r#"{"number":1234,"title":"Native issue","body":"Native body","state":"open","labels":[],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = native_issue_store(1234, after);
        let fields = IssueFields { branch: Some(Some("jlong/native".into())), ..Default::default() };
        let err = store.set_fields("1234", fields).unwrap_err().to_string();
        assert!(err.contains("`shelbi:id/1234`") && err.contains("permission"), "{err}");
    }

    #[test]
    fn a_title_edit_on_a_native_issue_adds_no_label() {
        let _home = HomeGuard::new("native-title");
        let after = r#"{"number":1234,"title":"New","body":"Native body","state":"open","labels":[],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = native_issue_store(1234, after);
        store.set_fields("1234", IssueFields { title: Some("New".into()), ..Default::default() }).unwrap();
        assert!(!calls.lock().unwrap().iter().any(|c| c.contains("shelbi:id/")));
    }

    #[test]
    fn retiring_blocks_leaves_none_that_reads_as_settings() {
        let one = build_body("Text.", &ShelbiMeta { branch: Some("a".into()), ..Default::default() });
        let two = format!("{one}\nMore.\n\n{one}");
        let text = retire_meta_blocks(&two).unwrap();
        assert!(scan_meta_block(&text).last_complete.is_none());
        assert_eq!(text.replace(META_RETIRED, META_BEGIN), two, "nothing else changed");
        let after = build_body(&text, &ShelbiMeta { branch: Some("b".into()), ..Default::default() });
        let (prose, meta) = split_shelbi_meta(&after);
        assert_eq!((prose.as_str(), meta.unwrap().branch.as_deref()), (text.trim(), Some("b")));
        assert!(retire_meta_blocks(&format!("Text.\n\n{META_BEGIN}\n```yaml\nbranch: a\n")).is_err());
    }

    #[test]
    fn add_comment_acts_on_an_unmigrated_native_issue_by_number() {
        let _home = HomeGuard::new("native-comment");
        let comment = r#"{"id":55,"body":"hi","created_at":"2026-08-02T00:00:00Z","user":{"login":"alice"}}"#;
        let (store, calls) = native_issue_store(1234, comment);
        let c = store.add_comment("1234", "hi").unwrap();
        assert_eq!(c.id, "55");
        assert!(
            call_containing(
                &calls.lock().unwrap(),
                &["-X POST", "repos/owner/repo/issues/1234/comments"]
            )
            .is_some(),
            "the comment is posted to the native issue #1234"
        );
    }

    #[test]
    fn get_raw_errors_when_two_issues_share_the_identity_label() {
        // Acceptance: a duplicated `shelbi:id/*` label resolves to a hard error
        // naming the id, the repo and the conflicting numbers — never an
        // arbitrary pick.
        let _home = HomeGuard::new("getraw-dup");
        let dup = "{\"number\":9,\"title\":\"T\",\"body\":\"\",\"state\":\"open\",\"labels\":[{\"name\":\"shelbi:id/dup\"}],\"created_at\":\"2026-08-01T00:00:00Z\",\"updated_at\":\"2026-08-02T00:00:00Z\"}\n{\"number\":7,\"title\":\"T\",\"body\":\"\",\"state\":\"open\",\"labels\":[{\"name\":\"shelbi:id/dup\"}],\"created_at\":\"2026-08-01T00:00:00Z\",\"updated_at\":\"2026-08-02T00:00:00Z\"}";
        let (store, _calls) = graphql_recorder(move |args| {
            if args.contains(&"graphql") {
                Ok(r#"{"data":{"repository":{"issue":null}}}"#.to_string())
            } else {
                Ok(dup.to_string())
            }
        });
        let err = store.get_raw("dup").unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("dup"), "names the id: {msg}");
        assert!(msg.contains("owner/repo"), "names the repo: {msg}");
        assert!(msg.contains('7') && msg.contains('9'), "names both numbers: {msg}");
    }

    #[test]
    fn get_raw_never_returns_a_pull_request_on_any_route() {
        // Acceptance: a PR is never returned as the resolved issue on the direct
        // by-number route (GraphQL `issue(number:)` yields null for a PR) or on
        // the label search route (a PR carrying the label is filtered out).
        let _home = HomeGuard::new("getraw-pr");
        // By-number route: `get_raw_by_number` returns None for a PR (null node).
        let (store, _calls) =
            graphql_recorder(|_args| Ok(r#"{"data":{"repository":{"issue":null}}}"#.to_string()));
        assert!(store.get_raw_by_number(2).unwrap().is_none());

        // Label search route: the list returns only a PR carrying the identity
        // label — it must not resolve as the issue.
        let pr = r#"{"number":5,"title":"A PR","body":"","state":"open","labels":[{"name":"shelbi:id/pr-only"}],"pull_request":{"url":"https://x"},"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = graphql_recorder(move |args| {
            if args.contains(&"graphql") {
                Ok(r#"{"data":{"repository":{"issue":null}}}"#.to_string())
            } else {
                Ok(pr.to_string())
            }
        });
        assert!(
            store.get_raw("pr-only").unwrap().is_none(),
            "a PR must never resolve as the issue"
        );
    }

    #[test]
    fn parse_search_number_response_reports_every_issue_with_the_label() {
        // The GraphQL id search never settles on the first of two nodes: the
        // caller sees both and asks whose id it is.
        let two = r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7},{"number":9}]}}}"#;
        assert_eq!(parse_search_number_response(two).unwrap(), [7, 9]);
        let one = r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7}]}}}"#;
        assert_eq!(parse_search_number_response(one).unwrap(), [7]);
        let none = r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[]}}}"#;
        assert!(parse_search_number_response(none).unwrap().is_empty());
    }

    #[test]
    fn fetch_many_resolves_several_ids_in_one_aliased_request() {
        // Acceptance: several ids resolve in one aliased request. The index
        // carries the numbers, so no per-id search precedes the batch.
        let _home = HomeGuard::new("many");
        write_test_index(
            "test-project",
            &[("a", 1), ("b", 2)],
            vec![
                idx_issue("a", "todo", "2026-01-01T00:00:00Z"),
                idx_issue("b", "review", "2026-01-01T00:00:00Z"),
            ],
        );
        let na = gql_node(1, "a", "todo", "OPEN", "", "body a", "2026-01-01T00:00:00Z");
        let nb = gql_node(2, "b", "review", "OPEN", "", "body b", "2026-01-01T00:00:00Z");
        let (store, calls) = graphql_recorder(move |args| {
            assert!(
                args.join(" ").contains("IssuesByNumber"),
                "expected the aliased query"
            );
            Ok(gql_aliased(&[(0, &na), (1, &nb)]))
        });

        let got = store.fetch_many(&["a", "b"]).unwrap();
        let ids: std::collections::HashSet<_> = got.iter().map(|t| t.task.id.clone()).collect();
        assert_eq!(got.len(), 2);
        assert!(ids.contains("a") && ids.contains("b"));
        assert_eq!(
            graphql_calls(&calls).len(),
            1,
            "one aliased request; the index resolved both numbers"
        );
    }

    /// The negative-cache regression (this task): an id the index can't carry and
    /// the label search resolves to nothing is searched **once**, not on every
    /// `resolve_number` pass. This is the per-tick `caller=id-search` burst a
    /// serving review slot amplified to the 30s board cadence — a periodic
    /// consumer (the Activity feed, the orchestrator drain) re-resolving a set of
    /// done/deleted-task ids. With the miss cached, a second resolution issues no
    /// further search.
    #[test]
    fn an_unresolvable_id_is_label_searched_once_then_negative_cached() {
        let _home = HomeGuard::new("neg-cache");
        // A published index that carries a different, real issue — so `ghost`
        // misses the index (not an error) and falls to the search.
        write_test_index(
            "test-project",
            &[("real", 1)],
            vec![idx_issue("real", "todo", "2026-01-01T00:00:00Z")],
        );
        let searches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s = searches.clone();
        let (store, _calls) = graphql_recorder(move |args| {
            if args.join(" ").contains("IdSearch") {
                s.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(gql_search_empty())
            } else {
                panic!("no other GraphQL call expected for an unresolvable id: {}", args.join(" "))
            }
        });

        // Two passes over the same unresolvable id — exactly what a periodic
        // consumer does each wake.
        assert!(store.fetch_many(&["ghost"]).unwrap().is_empty());
        assert!(store.fetch_many(&["ghost"]).unwrap().is_empty());

        assert_eq!(
            searches.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the empty label search runs once; the second pass is served from the negative cache"
        );
    }

    /// The negative cache never masks a genuinely new task: the index check runs
    /// before the miss cache, so once the daemon publishes the id's number, a
    /// resolution that earlier missed resolves from the index with no search.
    #[test]
    fn a_newly_indexed_id_resolves_despite_an_earlier_miss() {
        let _home = HomeGuard::new("neg-cache-reindex");
        write_test_index(
            "test-project",
            &[("real", 1)],
            vec![idx_issue("real", "todo", "2026-01-01T00:00:00Z")],
        );
        let searches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s = searches.clone();
        let node = gql_node(7, "late", "todo", "OPEN", "", "late body", "2026-01-02T00:00:00Z");
        let (store, _calls) = graphql_recorder(move |args| {
            let joined = args.join(" ");
            if joined.contains("IdSearch") {
                s.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(gql_search_empty())
            } else {
                // The by-number batch fetch once the index carries `late`.
                Ok(gql_aliased(&[(0, &node)]))
            }
        });

        // First pass: `late` is unknown, searched, and negative-cached.
        assert!(store.fetch_many(&["late"]).unwrap().is_empty());
        assert_eq!(searches.load(std::sync::atomic::Ordering::SeqCst), 1);

        // The daemon now publishes `late`'s number into the index.
        write_test_index(
            "test-project",
            &[("real", 1), ("late", 7)],
            vec![
                idx_issue("real", "todo", "2026-01-01T00:00:00Z"),
                idx_issue("late", "todo", "2026-01-02T00:00:00Z"),
            ],
        );

        // Second pass resolves via the index — no new search, despite the miss.
        let got = store.fetch_many(&["late"]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].task.id, "late");
        assert_eq!(
            searches.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the index check precedes the miss cache, so the re-indexed id never re-searches"
        );
    }

    /// The miss expires after [`ID_NUMBER_MISS_TTL_SECS`]: an id still unresolvable
    /// once the window passes is searched again (a deleted id stays cheap within a
    /// window; a transient search lag self-heals after one).
    #[test]
    fn the_negative_cache_expires_after_its_ttl() {
        let _home = HomeGuard::new("neg-cache-ttl");
        write_test_index(
            "test-project",
            &[("real", 1)],
            vec![idx_issue("real", "todo", "2026-01-01T00:00:00Z")],
        );
        let searches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s = searches.clone();
        let (store, _calls) = graphql_recorder(move |args| {
            if args.join(" ").contains("IdSearch") {
                s.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(gql_search_empty())
            } else {
                panic!("only the search is expected: {}", args.join(" "))
            }
        });

        set_test_now(1_000);
        assert!(store.fetch_many(&["ghost"]).unwrap().is_empty());
        // Just inside the window: no new search.
        set_test_now(1_000 + ID_NUMBER_MISS_TTL_SECS - 1);
        assert!(store.fetch_many(&["ghost"]).unwrap().is_empty());
        assert_eq!(searches.load(std::sync::atomic::Ordering::SeqCst), 1, "within TTL: cached");
        // Past the window: the search runs again.
        set_test_now(1_000 + ID_NUMBER_MISS_TTL_SECS + 1);
        assert!(store.fetch_many(&["ghost"]).unwrap().is_empty());
        assert_eq!(searches.load(std::sync::atomic::Ordering::SeqCst), 2, "past TTL: re-searched");
        set_test_now(0);
    }

    #[test]
    fn fetch_is_always_live_even_when_the_index_never_moves() {
        // "Render stale, never act stale" (decision 1): the freshness gate is
        // gone, so an action read never depends on the board index. Two fetches
        // of the same number, against an index whose `updated_at` never moves,
        // each send a live REST request — the index never gates the read.
        let _home = HomeGuard::new("fetch-live-unchanged");
        let t1 = "2026-08-01T00:00:00Z";
        write_test_index("test-project", &[("foo", 5)], vec![idx_issue("foo", "todo", t1)]);
        let issue = rest_issue_json(5, "foo", "todo", "open", "", "body", t1, false);
        let raw = rest_200_raw(&issue, None);
        let (store, calls) = graphql_recorder(move |_a| Ok(raw.clone()));

        store.fetch(5).unwrap().expect("issue exists");
        store.fetch(5).unwrap().expect("issue exists");
        assert_eq!(
            rest_calls(&calls).len(),
            2,
            "an unchanged index no longer gates the read — both fetches are live"
        );
        assert!(graphql_calls(&calls).is_empty(), "the fetch is REST, never GraphQL");
    }

    #[test]
    fn fetch_is_always_live_even_with_a_stale_flagged_index() {
        // A `stale`-flagged index (a refresh failed, the previous board carried
        // forward) must not serve a cached action read either.
        let _home = HomeGuard::new("fetch-live-stale");
        let t1 = "2026-08-01T00:00:00Z";
        let mut idx = crate::board_index::BoardIndex::fresh_at(
            vec![idx_issue("foo", "todo", t1)],
            vec![("foo".to_string(), 5)],
            Utc::now().to_rfc3339(),
            None,
            None,
        );
        idx.stale = true;
        idx.repo = Some(crate::board_index::github_board_repo("owner/repo"));
        crate::board_index::write_board_index("test-project", &idx).unwrap();
        let issue = rest_issue_json(5, "foo", "todo", "open", "", "body", t1, false);
        let raw = rest_200_raw(&issue, None);
        let (store, calls) = graphql_recorder(move |_a| Ok(raw.clone()));

        store.fetch(5).unwrap().expect("issue exists");
        store.fetch(5).unwrap().expect("issue exists");
        assert_eq!(
            rest_calls(&calls).len(),
            2,
            "a stale-flagged index never serves a cached action read"
        );
    }

    #[test]
    fn fetch_is_always_live_with_no_index_on_disk() {
        // No index at all: the same guarantee holds — every fetch is live.
        let _home = HomeGuard::new("fetch-live-noindex");
        let t1 = "2026-08-01T00:00:00Z";
        let issue = rest_issue_json(5, "foo", "todo", "open", "", "body", t1, false);
        let raw = rest_200_raw(&issue, None);
        let (store, calls) = graphql_recorder(move |_a| Ok(raw.clone()));

        store.fetch(5).unwrap().expect("issue exists");
        store.fetch(5).unwrap().expect("issue exists");
        assert_eq!(
            rest_calls(&calls).len(),
            2,
            "with no index on disk both fetches are live"
        );
    }

    // ----- write paths publish the canonical post-write issue ----------------
    //
    // Ported from the deleted `CachedIssueStore` write-through tests: the backend
    // now publishes into `board-index.json` / `done-history.json` from the
    // mutation's own response (`GitHubStore::publish_write`), so the coverage
    // lives here over a real `GitHubStore` driven by `recording_store`, whose
    // fake runner echoes `write_json` for every POST/PATCH/PUT.

    /// The last recorded backend call — used to prove a mutation issues no
    /// post-write `get` (the publish is a local file write, not a request).
    fn last_call(calls: &Calls) -> String {
        calls.lock().unwrap().last().cloned().unwrap_or_default()
    }

    #[test]
    fn a_terminal_move_drops_the_open_index_and_tops_the_done_history() {
        let _home = HomeGuard::new("pub-terminal");
        // Seed the open index (t in-progress) and a cached done page (one older).
        write_test_index(
            "test-project",
            &[],
            vec![idx_issue("t", "in-progress", "2026-08-01T00:00:00Z")],
        );
        crate::done_history::write_done_history(
            "test-project",
            &crate::done_history::DoneHistory {
                issues: vec![idx_issue("older", "done", "2026-07-01T00:00:00Z")],
                next_cursor: None,
                fetched_at: Utc::now().to_rfc3339(),
                repo: None,
                remaining: None,
                reset: None,
            },
        )
        .unwrap();

        let issue = r#"{"number":7,"title":"T","body":"P\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        // The verified PATCH response: t now labeled done and closed.
        let after = r#"{"number":7,"title":"T","body":"P","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/done"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);

        store.move_status("t", &Column::done(), "accept").unwrap().expect("moved");

        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        assert!(!idx.board.iter().any(|f| f.task.id == "t"), "t left the open index");
        let page = crate::done_history::read_done_history("test-project").expect("page present");
        assert_eq!(page.issues[0].task.id, "t", "the completion is at the top of the done page");
        assert!(page.issues.iter().any(|f| f.task.id == "older"), "older card untouched");
        assert!(
            last_call(&calls).contains("-X PATCH"),
            "the verified PATCH is the last backend call — no post-write read: {:?}",
            calls.lock().unwrap()
        );
    }

    #[test]
    fn a_non_terminal_move_publishes_the_new_lane_to_the_open_index() {
        let _home = HomeGuard::new("pub-nonterminal");
        write_test_index(
            "test-project",
            &[],
            vec![idx_issue("t", "todo", "2026-08-01T00:00:00Z")],
        );
        let issue = r#"{"number":7,"title":"T","body":"P\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"P","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);

        store.move_status("t", &Column::review(), "handoff").unwrap().expect("moved");

        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        let t = idx.board.iter().find(|f| f.task.id == "t").expect("t present");
        assert_eq!(t.task.column, Column::review(), "the new lane is published");
        assert!(
            last_call(&calls).contains("-X PATCH"),
            "no post-write read after the move: {:?}",
            calls.lock().unwrap()
        );
    }

    #[test]
    fn a_set_fields_title_edit_publishes_the_new_title_to_the_open_index() {
        let _home = HomeGuard::new("pub-title");
        write_test_index(
            "test-project",
            &[],
            vec![idx_issue("t", "todo", "2026-08-01T00:00:00Z")],
        );
        let issue = r#"{"number":7,"title":"Old","body":"P\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"New title","body":"P\n\n<!-- shelbi:begin -->\n```yaml\npriority: 0\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", after);

        store
            .set_fields("t", IssueFields { title: Some("New title".into()), ..Default::default() })
            .unwrap();

        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        let t = idx.board.iter().find(|f| f.task.id == "t").expect("t present");
        assert_eq!(t.task.title, "New title", "the new title is published");
        assert!(
            last_call(&calls).contains("-X PATCH"),
            "no post-write read after the edit: {:?}",
            calls.lock().unwrap()
        );
    }

    #[test]
    fn a_set_fields_assigned_to_only_updates_the_index_and_sends_no_request() {
        let _home = HomeGuard::new("pub-assign");
        write_test_index(
            "test-project",
            &[],
            vec![idx_issue("t", "todo", "2026-08-01T00:00:00Z")],
        );
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, calls) = recording_store(issue, issue, "", "{}");

        store
            .set_fields(
                "t",
                IssueFields { assigned_to: Some(Some("alpha".into())), ..Default::default() },
            )
            .unwrap();

        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        let t = idx.board.iter().find(|f| f.task.id == "t").expect("t present");
        assert_eq!(
            t.task.assigned_to.as_deref(),
            Some("alpha"),
            "the new owner is folded into the published entry"
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "an assigned_to-only set_fields sends no backend request: {:?}",
            calls.lock().unwrap()
        );
    }

    #[test]
    fn a_set_priority_change_publishes_the_new_order_to_the_open_index() {
        let _home = HomeGuard::new("pub-prio");
        // Two todo cards a(0), b(1) in the open index; send b to the top.
        write_test_index(
            "test-project",
            &[("a", 1), ("b", 2)],
            vec![
                idx_issue("a", "todo", "2026-08-01T00:00:00Z"),
                idx_issue("b", "todo", "2026-08-01T00:00:00Z"),
            ],
        );
        let table = [("a", 1i64), ("b", 2i64)];
        let cur_prio = |id: &str| if id == "a" { 0 } else { 1 };
        let rest_line = |id: &str, num: i64, prio: i64| {
            format!(
                r#"{{"number":{num},"title":"{id}","body":"<!-- shelbi:begin -->\n```yaml\npriority: {prio}\n```\n<!-- shelbi:end -->","state":"open","labels":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/todo"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
            )
        };
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            let joined = args.join(" ");
            // Single-issue GraphQL reads (get / get_raw) resolve by number.
            if args.contains(&"graphql") {
                let rest = table
                    .iter()
                    .find(|(_, n)| joined.contains(&format!("number={n}")))
                    .map(|(id, n)| rest_line(id, *n, cur_prio(id)))
                    .unwrap_or_default();
                return Ok(rest_to_graphql(args, &rest));
            }
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method != "GET" {
                // The PATCH response echoes the priority written into the body, so
                // publish_write records the new order.
                let prio = joined
                    .split("priority: ")
                    .nth(1)
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                let num = args
                    .iter()
                    .find_map(|a| a.strip_prefix("repos/owner/repo/issues/"))
                    .and_then(|s| s.split('/').next())
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(1);
                let id = table.iter().find(|(_, n)| *n == num).map(|(id, _)| *id).unwrap_or("a");
                return Ok(rest_line(id, num, prio));
            }
            let path = args.iter().find(|a| a.contains("repos/")).copied().unwrap_or("");
            // The single-issue conditional GET (`get`'s REST read of the target):
            // `.../issues/<n>` with no `labels=` filter.
            if let Some(num) = path
                .strip_prefix("repos/owner/repo/issues/")
                .and_then(|s| s.parse::<i64>().ok())
            {
                let id = table.iter().find(|(_, n)| *n == num).map(|(id, _)| *id).unwrap_or("a");
                return Ok(rest_line(id, num, cur_prio(id)));
            }
            if path.ends_with("/labels") {
                return Ok(String::new());
            }
            // The open-status list (`list_in_status(todo)`): both cards as JSONL.
            Ok(format!("{}\n{}", rest_line("a", 1, 0), rest_line("b", 2, 1)))
        });

        store.set_priority("b", PrioMove::Top).unwrap();

        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        let prio = |id: &str| idx.board.iter().find(|f| f.task.id == id).map(|f| f.task.priority);
        assert_eq!(prio("b"), Some(0), "b is published at the top");
        assert_eq!(prio("a"), Some(1), "a is renumbered below it");
        assert!(
            last_call(&calls).contains("-X PATCH"),
            "no post-write read after the reorder: {:?}",
            calls.lock().unwrap()
        );
    }

    #[test]
    fn a_mutation_with_no_caches_present_succeeds_and_leaves_no_files() {
        // A publish failure (here: nothing to patch) must never fail a mutation
        // that already succeeded remotely, and must not create the cache files.
        let _home = HomeGuard::new("pub-nocaches");
        let issue = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let after = r#"{"number":7,"title":"T","body":"","state":"open","labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/review"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let (store, _calls) = recording_store(issue, issue, "", after);

        // No board-index.json and no done-history.json on disk.
        store.move_status("t", &Column::review(), "handoff").unwrap().expect("moved");

        assert!(
            crate::board_index::read_board_index("test-project").is_none(),
            "no board index is created by a best-effort publish"
        );
        assert!(
            crate::done_history::read_done_history("test-project").is_none(),
            "no done-history page is created by a best-effort publish"
        );
    }

    #[test]
    fn add_records_the_created_number_so_get_resolves_without_a_search() {
        // Acceptance: a task created seconds ago resolves via the create-returned
        // number, never the eventually-consistent label search.
        let _home = HomeGuard::new("add");
        // A published (empty) index for `record_board_index_number` to patch.
        write_test_index("test-project", &[], vec![]);
        let (store, calls) = graphql_recorder(move |args| {
            let joined = args.join(" ");
            let method = args
                .iter()
                .position(|a| *a == "-X")
                .and_then(|i| args.get(i + 1))
                .copied()
                .unwrap_or("GET");
            if method == "POST" && joined.contains("/issues") && !joined.contains("/labels") {
                return Ok(r#"{"number":99,"title":"New card","state":"open","created_at":"2026-08-03T00:00:00Z","updated_at":"2026-08-03T00:00:00Z","labels":[]}"#.to_string());
            }
            if method == "POST" && joined.contains("/labels") {
                return Ok("{}".to_string());
            }
            // Every GET (dup check, column list, label list) is empty.
            Ok(String::new())
        });

        let created = store.add(NewIssue::new("newcard", "New card", Column::todo(), "Body")).unwrap();
        assert_eq!(created.id, "newcard");

        // The create-returned number is remembered in the process cache and
        // written into the published index's id→number map.
        assert_eq!(store.cached_number("newcard"), Some(99));
        let idx = crate::board_index::read_board_index("test-project").expect("index present");
        assert_eq!(idx.numbers.get("newcard"), Some(&99));
        // The card published from the create knows its home.
        let published = idx.board.iter().find(|tf| tf.task.id == "newcard").expect("published");
        assert_eq!(published.home, gh_home(99));

        // Resolving the id now takes the create number — no GraphQL search.
        assert_eq!(store.resolve_number("newcard").unwrap(), Some(99));
        assert!(
            graphql_calls(&calls).is_empty(),
            "a just-created card resolves without a label search"
        );
    }

    // --- REST `--include` splitter + budget recording -------------------------

    #[test]
    fn split_include_pages_strips_a_single_page_header_block() {
        let raw = "HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\
                   X-RateLimit-Remaining: 4999\r\n\r\n{\"n\":1}\n{\"n\":2}\n";
        let (body, header) = split_include_pages(raw);
        assert_eq!(body, "{\"n\":1}\n{\"n\":2}\n", "the header block is stripped");
        let rl = crate::gh_budget::parse_rate_limit_headers(&header.expect("a header block"));
        assert_eq!(rl.remaining, Some(4999));
    }

    #[test]
    fn split_include_pages_strips_every_pages_header_and_concatenates_the_body() {
        // The exact shape `gh api --include --paginate -X GET … --jq '.[]'` prints:
        // one header block per page, each followed by that page's JSONL.
        let raw = "HTTP/2.0 200 OK\r\nX-RateLimit-Remaining: 4999\r\n\
                   X-RateLimit-Reset: 1700000000\r\n\r\n{\"n\":11}\n{\"n\":12}\n\n\
                   HTTP/2.0 200 OK\r\nX-RateLimit-Remaining: 4998\r\n\
                   X-RateLimit-Reset: 1700000000\r\n\r\n{\"n\":13}\n";
        let (body, header) = split_include_pages(raw);
        assert_eq!(
            body, "{\"n\":11}\n{\"n\":12}\n{\"n\":13}\n",
            "both pages' rows survive, every header block gone"
        );
        // The last block (lowest remaining) is the one whose numbers are recorded.
        let rl = crate::gh_budget::parse_rate_limit_headers(&header.expect("a header block"));
        assert_eq!(rl.remaining, Some(4998), "the last page's remaining, not the first's");
    }

    #[test]
    fn split_include_pages_passes_bare_json_through_untouched() {
        // The escape hatch every injected fake-`gh` fixture relies on: a response
        // that doesn't begin with `HTTP/` is returned verbatim, no header captured.
        let raw = "{\"n\":1}\n{\"n\":2}\n";
        let (body, header) = split_include_pages(raw);
        assert_eq!(body, raw);
        assert!(header.is_none());
    }

    #[test]
    fn is_single_issue_get_recognizes_only_the_by_number_issue_get() {
        // The conditional-GET shape: -X GET, no --paginate, a bare issue number.
        assert!(is_single_issue_get(&[
            "api", "--include", "-X", "GET", "repos/owner/repo/issues/7"
        ]));
        // A weak-ETag If-None-Match arg carries a slash but is not the path.
        assert!(is_single_issue_get(&[
            "api", "--include", "-X", "GET", "repos/owner/repo/issues/7", "-H", "If-None-Match: W/\"abc\"",
        ]));
        // Not the single-issue GET: a paginated list, a sub-resource, a write.
        assert!(!is_single_issue_get(&["api", "-X", "GET", "repos/owner/repo/issues", "--paginate"]));
        assert!(!is_single_issue_get(&["api", "-X", "GET", "repos/owner/repo/issues/7/comments"]));
        assert!(!is_single_issue_get(&["api", "-X", "GET", "repos/owner/repo/labels", "--paginate"]));
        assert!(!is_single_issue_get(&["api", "-X", "PATCH", "repos/owner/repo/issues/7"]));
        // A non-numeric last segment is not a bare number.
        assert!(!is_single_issue_get(&["api", "-X", "GET", "repos/owner/repo/issues/x"]));
    }

    #[test]
    fn http_status_code_and_etag_read_the_include_header_block() {
        let raw = "HTTP/2.0 304 Not Modified\r\nEtag: \"strong\"\r\nx-ratelimit-remaining: 9\r\n\r\n";
        assert_eq!(http_status_code(raw), Some(304));
        assert!(is_not_modified(raw));
        assert_eq!(extract_response_etag(raw).as_deref(), Some("\"strong\""));
        // A bare-JSON fixture has no status line and no etag.
        assert_eq!(http_status_code("{\"number\":1}"), None);
        assert!(!is_not_modified("{\"number\":1}"));
        assert_eq!(extract_response_etag("{\"number\":1}"), None);
        // 200 with a weak validator.
        let ok = "HTTP/2.0 200 OK\r\nEtag: W/\"weak\"\r\n\r\n{\"number\":1}\n";
        assert_eq!(http_status_code(ok), Some(200));
        assert_eq!(extract_response_etag(ok).as_deref(), Some("W/\"weak\""));
    }

    #[test]
    fn rest_get_records_budget_from_the_last_header_block_of_a_multipage_response() {
        // Acceptance: the recorded REST budget is the second page's *lower*
        // remaining, not the first page's.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let key = crate::gh_budget::token_key("tok-budget-pages");
        let raw = "HTTP/2.0 200 OK\r\nX-RateLimit-Remaining: 4999\r\n\
                   X-RateLimit-Reset: 1700000000\r\n\r\n{\"n\":1}\n{\"n\":2}\n\n\
                   HTTP/2.0 200 OK\r\nX-RateLimit-Remaining: 4998\r\n\
                   X-RateLimit-Reset: 1700000000\r\n\r\n{\"n\":3}\n";
        let body = strip_and_record_rest_read(&key, crate::gh_budget::Budget::Rest, raw);
        assert_eq!(body, "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
        let state = crate::gh_budget::read_state(&key);
        assert_eq!(
            state.tier(crate::gh_budget::Budget::Rest).remaining,
            Some(4998),
            "the later, lower remaining is what the governor reads"
        );

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // --- REST GET argv: `--include` + pinned API version; GraphQL gets neither -

    #[test]
    fn rest_gets_carry_include_and_the_api_version_while_graphql_carries_neither() {
        let _iso = IsolatedHome::new("rest-argv");
        let calls: Calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = calls.clone();
        let store = GitHubStore::with_runner("owner/repo", move |args| {
            rec.lock().unwrap().push(args.join(" "));
            if args.contains(&"graphql") {
                // A minimal board-index response so `refresh_board` parses.
                Ok(r#"{"data":{"rateLimit":{"remaining":5000,"resetAt":"2026-09-08T06:00:00Z"},"repository":{"issues":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}"#.to_string())
            } else {
                // An empty REST issues page (`--jq '.[]'` on `[]` yields nothing).
                Ok(String::new())
            }
        });
        let _ = store.list_open().expect("REST list");
        let _ = store.refresh_board(None, &[]).expect("GraphQL board");

        let calls = calls.lock().unwrap();
        let rest = calls
            .iter()
            .find(|c| c.contains("-X GET") && c.contains("repos/owner/repo/issues"))
            .expect("a REST issues GET was recorded");
        assert!(rest.contains("--include"), "REST GET carries --include: {rest}");
        assert!(
            rest.contains("X-GitHub-Api-Version: 2022-11-28"),
            "REST GET pins the API version: {rest}"
        );
        let gql = calls
            .iter()
            .find(|c| c.contains("graphql"))
            .expect("a GraphQL call was recorded");
        assert!(!gql.contains("--include"), "GraphQL carries no --include: {gql}");
        assert!(
            !gql.contains("X-GitHub-Api-Version"),
            "GraphQL pins no REST API version: {gql}"
        );
    }

    // --- REST GET request-log attribution -------------------------------------

    #[test]
    fn rest_get_appends_one_rest_read_request_log_line_when_governance_is_active() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        set_test_park_side_effects(true);

        let store =
            GitHubStore::with_governed_runner("owner/repo", "tok-rest-log", |_args| Ok(String::new()));
        store.list_open().expect("REST list");

        let log = std::fs::read_to_string(
            crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE),
        )
        .unwrap_or_default();
        let rest_lines = log.lines().filter(|l| l.contains("caller=rest-read")).count();
        assert_eq!(rest_lines, 1, "exactly one REST read is attributed: {log}");
        assert!(!log.contains("caller=write"), "REST reads are not tagged `write`");
        assert!(
            !log.contains("caller=board-refresh") && !log.contains("caller=graphql-read"),
            "REST reads use a label distinct from GraphQL callers: {log}"
        );

        set_test_park_side_effects(false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rest_get_appends_nothing_to_the_request_log_when_governance_is_inert() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Default under test: park side effects off → attribution inert.
        assert!(!read_park_side_effects_enabled());

        let store =
            GitHubStore::with_governed_runner("owner/repo", "tok-rest-inert", |_args| Ok(String::new()));
        store.list_open().expect("REST list");

        let log = std::fs::read_to_string(
            crate::shelbi_home().unwrap().join(crate::gh_requests::REQUESTS_LOG_FILE),
        )
        .unwrap_or_default();
        assert!(
            log.lines().all(|l| !l.contains("caller=rest-read")),
            "no REST read is attributed when governance is inert: {log}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // --- the `gh` child deadline + environment (PATH-stub harness) ------------
    //
    // These drive the real child-spawn path (`run_gh_with_deadline`) against a
    // fake `gh` on `PATH`, so they exercise the deadline, the process-group kill,
    // and the `GH_TOKEN` plumbing that an injected `GhRunner` sits above and
    // cannot reach. Every one holds the shared test lock (PATH / `GH_TOKEN` are
    // process-global) and restores the environment before dropping it.

    #[cfg(unix)]
    struct GhStub {
        dir: std::path::PathBuf,
        prev_path: Option<String>,
        prev_gh: Option<String>,
        prev_github: Option<String>,
        prev_home: Option<String>,
    }

    #[cfg(unix)]
    impl GhStub {
        /// Create a throwaway dir, prepend it to `PATH` so its `gh` shadows the
        /// real one, point `SHELBI_HOME` at it, and clear the `*_TOKEN` env so a
        /// test controls resolution. The previous values are restored on drop.
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "shelbi-gh-stub-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let prev_path = std::env::var("PATH").ok();
            let prev_gh = std::env::var("GH_TOKEN").ok();
            let prev_github = std::env::var("GITHUB_TOKEN").ok();
            let prev_home = std::env::var("SHELBI_HOME").ok();
            let new_path = match &prev_path {
                Some(p) => format!("{}:{}", dir.display(), p),
                None => dir.display().to_string(),
            };
            std::env::set_var("PATH", new_path);
            std::env::set_var("SHELBI_HOME", &dir);
            std::env::remove_var("GH_TOKEN");
            std::env::remove_var("GITHUB_TOKEN");
            Self { dir, prev_path, prev_gh, prev_github, prev_home }
        }

        /// Install an executable `gh` shell script.
        fn write_gh(&self, body: &str) {
            let script = self.dir.join("gh");
            crate::test_support::write_executable(&script, body);
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.dir.join(name)
        }
    }

    #[cfg(unix)]
    impl Drop for GhStub {
        fn drop(&mut self) {
            let restore = |k: &str, v: &Option<String>| match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            };
            restore("PATH", &self.prev_path);
            restore("GH_TOKEN", &self.prev_gh);
            restore("GITHUB_TOKEN", &self.prev_github);
            restore("SHELBI_HOME", &self.prev_home);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_wedged_gh_child_is_killed_at_the_deadline_and_the_error_names_the_bound() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stub = GhStub::new("deadline");
        stub.write_gh("#!/bin/sh\nsleep 300\n");
        std::env::set_var("GH_TOKEN", "tok-deadline");
        let token = resolve_github_token_by_name("proj").unwrap();

        let start = std::time::Instant::now();
        let err = run_gh_with_deadline(
            &token,
            &["api", "-X", "GET", "rate_limit"],
            Duration::from_millis(250),
        )
        .expect_err("a child that never exits must be killed at the deadline");
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_secs(1), "the deadline fired promptly: {elapsed:?}");
        match err {
            Error::Command { status, stderr, .. } => {
                assert!(status.contains("timed out"), "status names the timeout: {status}");
                assert!(stderr.contains("250ms"), "text carries the bound: {stderr}");
            }
            other => panic!("expected Error::Command, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_deadline_kills_the_whole_process_group_leaving_no_grandchild() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stub = GhStub::new("grandchild");
        let pidfile = stub.path("grandchild.pid");
        // Spawn a background grandchild that outlives the direct child, record its
        // pid, then hang. Killing only the direct child would leave this sleep
        // running (and holding our pipe write ends); the process-group kill reaps it.
        stub.write_gh(&format!(
            "#!/bin/sh\nsleep 300 &\necho $! > \"{}\"\nsleep 300\n",
            pidfile.display()
        ));
        std::env::set_var("GH_TOKEN", "tok-grandchild");
        let token = resolve_github_token_by_name("proj").unwrap();

        // A generous bound: the child is killed regardless, but under parallel
        // test load the shell needs time to start and record its grandchild's pid
        // before the deadline fires — a short bound would race that write.
        let err = run_gh_with_deadline(
            &token,
            &["api", "-X", "GET", "rate_limit"],
            Duration::from_secs(2),
        );
        assert!(err.is_err(), "the wedged child times out");

        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("the stub recorded its grandchild pid")
            .trim()
            .parse()
            .expect("a numeric pid");
        // Poll briefly for the group-kill (and init's reap) to land.
        let gone = {
            let start = std::time::Instant::now();
            loop {
                // Safety: `kill(pid, 0)` sends no signal; it probes existence.
                if unsafe { libc::kill(pid, 0) } != 0 {
                    break true;
                }
                if start.elapsed() > crate::TEST_WAIT {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        assert!(gone, "the process-group kill left no surviving grandchild (pid {pid})");
    }

    #[cfg(unix)]
    #[test]
    fn every_gh_child_receives_gh_token_even_with_the_parents_removed() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stub = GhStub::new("gh-token");
        let toklog = stub.path("gh_token.log");
        stub.write_gh(&format!(
            "#!/bin/sh\necho \"GH_TOKEN=$GH_TOKEN\" >> \"{}\"\nprintf 'HTTP/2.0 200 OK\\r\\n\\r\\n{{}}\\n'\nexit 0\n",
            toklog.display()
        ));
        // Resolve from the env (source `Env`), then remove the parent's copies so
        // only the runner's explicit `.env("GH_TOKEN", …)` can satisfy the child.
        std::env::set_var("GH_TOKEN", "secret-abc");
        let token = resolve_github_token_by_name("proj").unwrap();
        std::env::remove_var("GH_TOKEN");
        std::env::remove_var("GITHUB_TOKEN");

        run_gh_with_deadline(&token, &["api", "-X", "GET", "rate_limit"], crate::TEST_WAIT)
            .expect("the stub exits 0");

        let logged = std::fs::read_to_string(&toklog).unwrap_or_default();
        assert!(
            logged.contains("GH_TOKEN=secret-abc"),
            "the child received GH_TOKEN despite the parent's being removed: {logged:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_write_that_retries_once_resolves_the_credential_once_and_spawns_gh_api_twice() {
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clear_test_gh_runner();
        // A fresh keychain cache so the resolver actually shells `gh auth token`.
        crate::invalidate_all_cached_tokens();
        let stub = GhStub::new("write-retry");
        let arglog = stub.path("argv.log");
        let counter = stub.path("api.count");
        // `gh auth token` answers the (uncached) resolution; the first `gh api`
        // returns a retryable 429 (Retry-After: 0 → an immediate retry), the
        // second succeeds. Every invocation appends its argv.
        stub.write_gh(&format!(
            "#!/bin/sh\n\
             echo \"ARGS=$*\" >> \"{log}\"\n\
             if [ \"$1\" = \"auth\" ]; then echo ghs_stubtoken; exit 0; fi\n\
             n=$(cat \"{cnt}\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"{cnt}\"\n\
             if [ \"$n\" -eq 1 ]; then\n\
             printf 'HTTP/2.0 429 Too Many Requests\\r\\nx-ratelimit-remaining: 0\\r\\nretry-after: 0\\r\\n\\r\\n{{\"message\":\"slow\"}}\\n'\n\
             exit 1\n\
             fi\n\
             printf 'HTTP/2.0 200 OK\\r\\nx-ratelimit-remaining: 4000\\r\\n\\r\\n{{\"ok\":true}}\\n'\n\
             exit 0\n",
            log = arglog.display(),
            cnt = counter.display(),
        ));
        // GH_TOKEN unset (GhStub cleared it) so resolution falls to `gh auth token`.

        let store = GitHubStore::new("test-proj", "owner/repo");
        let fields: Vec<(&str, String)> = vec![("name", "x".to_string())];
        store
            .api_send("POST", "repos/owner/repo/labels", &fields)
            .expect("the write succeeds on the retry");

        let log = std::fs::read_to_string(&arglog).unwrap_or_default();
        let auth = log.lines().filter(|l| l.starts_with("ARGS=auth")).count();
        let api = log.lines().filter(|l| l.starts_with("ARGS=api")).count();
        assert_eq!(auth, 1, "the credential is resolved once for the whole write: {log}");
        assert_eq!(api, 2, "one write, retried once, is two `gh api` spawns: {log}");

        crate::invalidate_all_cached_tokens();
    }

    #[cfg(unix)]
    #[test]
    fn run_gh_conditional_turns_a_304_or_404_into_a_success_but_a_500_into_an_error() {
        // The gh 304 trap: gh exits non-zero on any non-2xx, including 304. The
        // conditional runner must recognize the 304/404 status line on stdout and
        // return the raw response as a success (so the retry/park path never sees
        // it), while a genuine 5xx stays an error.
        let _g = crate::test_lock::LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stub = GhStub::new("conditional");
        std::env::set_var("GH_TOKEN", "tok-conditional");
        let token = resolve_github_token_by_name("proj").unwrap();

        // 304: status + Etag on stdout, empty body, exit 1.
        stub.write_gh(
            "#!/bin/sh\nprintf 'HTTP/2.0 304 Not Modified\\r\\nEtag: \"v1\"\\r\\n\\r\\n'\nexit 1\n",
        );
        let raw = run_gh_conditional(&token, &["api", "--include", "-X", "GET", "repos/owner/repo/issues/1"])
            .expect("a 304 is a success carried on stdout");
        assert_eq!(http_status_code(&raw), Some(304), "the raw 304 reaches the caller: {raw}");

        // 404: status + JSON error body on stdout, exit 1.
        stub.write_gh(
            "#!/bin/sh\nprintf 'HTTP/2.0 404 Not Found\\r\\n\\r\\n{\"message\":\"Not Found\"}\\n'\nexit 1\n",
        );
        let raw = run_gh_conditional(&token, &["api", "--include", "-X", "GET", "repos/owner/repo/issues/2"])
            .expect("a 404 is a definitive success carried on stdout");
        assert_eq!(http_status_code(&raw), Some(404), "the raw 404 reaches the caller: {raw}");

        // 500: a real failure stays an error.
        stub.write_gh(
            "#!/bin/sh\nprintf 'HTTP/2.0 500 Internal Server Error\\r\\n\\r\\n{\"message\":\"boom\"}\\n'\nexit 1\n",
        );
        let err = run_gh_conditional(&token, &["api", "--include", "-X", "GET", "repos/owner/repo/issues/3"])
            .expect_err("a 5xx is not swallowed as a success");
        assert!(matches!(err, Error::Command { .. }), "a 500 surfaces as a command error: {err:?}");
    }
}

#[cfg(test)]
#[path = "github_store_create_tests.rs"]
mod create_tests;
