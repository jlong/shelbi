//! The Linear backend for the [`IssueStore`] seam.
//!
//! A project whose `issue_tracker.backend` is `linear` keeps its board as
//! issues in one Linear team, narrowed by the project's board rules
//! ([`LinearConnection::effective_rules`]: the team is required; the legacy
//! project, label and assignee filters are one rule). It follows the GitHub backend's contract
//! ([`crate::github_store`]) with Linear's own mechanisms:
//!
//! * **Visible set.** The rules compile to one `IssueFilter`
//!   ([`compile`]: include rules ORed, exclude rules negated by De Morgan,
//!   names resolved to ids by [`crate::linear_client::resolve_board_rules`]),
//!   so every read is one `issues(filter: …)` query and the board (and every
//!   Shelbi agent) sees exactly the matching issues, done and canceled
//!   history included ([`IssueStore::list`]). Search, `closed_page` and
//!   `poll_changes` use the same filter. `list_open` / `list_closed` add a state-type
//!   filter; `closed_page` reads 50 at a time, newest-updated first.
//! * **Creates meet the rules** ([`create`]): the shared planner picks the
//!   rule and the values (project, labels, assignee, milestone, cycle,
//!   priority); with no assignee in the plan the issue is assigned to the API
//!   key's owner, so it is the user's for the Zen ownership gate (the parity
//!   of GitHub's auto-assign). A legacy config creates exactly as before.
//! * **Status.** Each issue's workflow state maps to a Shelbi status in one
//!   function, [`mapping::column_for_state`]: through the synced status
//!   catalog's `external_id` (the state uuid, [`crate::linear_statuses`])
//!   when there is one; otherwise `completed` → `done`, `canceled` →
//!   `canceled`, anything else by slugged name (`In Review` → `in-review`).
//!   A move writes the team state that maps to the target
//!   ([`mapping::state_for_column`]). Open vs. history follows Linear's state
//!   type, so a synced `shipped` or `duplicate` status is still history.
//! * **Board order** is Linear's own `sortOrder` (lower first): a card's
//!   `priority` is its rank within its status, and `set_priority` writes a
//!   `sortOrder` between its new neighbours. `renumber` has nothing to do.
//! * **Shelbi-only fields** (workflow, branch, depends_on, pr, zen, launch,
//!   params, and the Shelbi id) live in one attachment per issue at
//!   `https://shelbi.dev/i/<team-key>/<shelbi-id>`, in its `metadata.shelbi`
//!   ([`mapping::LinearMeta`]). Linear upserts an attachment by URL, so a
//!   metadata write is one idempotent `attachmentCreate`. The description
//!   stays entirely human prose.
//! * **Ids.** A Shelbi id is the one in the attachment, else the lowercased
//!   identifier (`ENG-123` → `eng-123`). `get(id)` resolves the team-scoped
//!   issue number from a process cache, the published board index's
//!   `numbers`, or the id itself, and reads that one issue; any other id is
//!   found by its attachment URL. Both reads keep to the rules, so an issue
//!   outside them is absent, unless it is on the published board (one held
//!   there after it stopped matching), which is read in the whole team.
//! * **Ownership.** `tracker_assignees` holds the assignee's display name
//!   (unique within a Linear workspace) and [`IssueStore::viewer_login`] the
//!   API key owner's, so [`crate::ownership`] works unchanged; `claim`
//!   assigns the viewer (Linear issues have one assignee, so it replaces).
//! * **Workspace assignment** (`assigned_to`) stays in the local overlay,
//!   exactly as on GitHub.
//! * **Changes.** `refresh_board` reads the whole open board cold, and on a
//!   warm tick only the team's issues updated since the watermark (archived
//!   ones included), and runs the evaluator over them and the untouched
//!   cards' recorded facts ([`crate::board_rules::apply_rules`]): one that
//!   stopped matching leaves, unless work on it has started (held, U4). A
//!   rules edit or a new resolution (a cycle rolled over) reads cold, one
//!   query that also reads back the previous board. `poll_changes` reports issues updated past its cursor (so a card
//!   moved in Linear becomes the poller's normal `from -> to` event) and
//!   comments created past it.
//! * **Writes with an unknown outcome.** Issues and comments are created with
//!   a client-chosen uuid, so a create that timed out or half-applied is
//!   settled by one read of that id: if it landed it is finished (its
//!   attachment written if missing), otherwise the typed
//!   [`Error::UnknownWriteOutcome`] names the recovery.
//!
//! The client ([`crate::linear_client`]) owns auth, retries, the rate-limit
//! budget and the request log. A rate limit surfaces from every method as an
//! error naming when calls resume.

mod compile;
mod create;
mod mapping;
pub mod preview;

/// `In Review` → `in-review`: the Shelbi status id a Linear state's name
/// becomes.
pub(crate) fn slug_name(name: &str) -> String {
    mapping::slug(name)
}

#[cfg(test)]
pub(crate) mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use shelbi_core::{
    Column, Error, Issue, LinearConnection, ProjectStatuses, Result, TrackerName,
    DEFAULT_WORKFLOW_NAME,
};

use crate::issue_store::{
    is_terminal_column as is_terminal, BoardRead, ClosedPage, Cursor, IssueChange, IssueComment,
    IssueFields, IssueStore, NewIssue, PrioMove, StatusMove,
};
use crate::linear_client::{
    merge_attachment, resolve_board_rules_cached, IssueOrder, IssueQuery, LinearBoardRules,
    LinearClient, LinearError, LinearIssue, LinearState, LinearUser, TransportFailure,
};
use crate::board_rules::{rules_fingerprint, RulesRead, ScanRow};
use crate::IssueFile;

use create::{creation_fields, CreateFields};
use compile::{linear_facts, numbers_expr, rules_expr, scope_filter, Expr};
use mapping::{
    attachment_filter, attachment_input, column_for_state, is_closed_state, new_uuid,
    number_from_id, read_meta, shelbi_id, sort_between, state_for_column, state_ids_for_column,
    strictly_between, team_filter, terminal_filter, user_token, with, LinearMeta,
};

/// How long a team's workflow states are reused before being read again.
const STATES_TTL: Duration = Duration::from_secs(600);

/// Issues per `closed_page`.
const CLOSED_PAGE_SIZE: u32 = 50;

/// The Linear issues backend. A cheap handle: it holds the project name and
/// its filters, and resolves the API key, the filter ids and the team states
/// per call (each behind a cache).
#[derive(Clone)]
pub struct LinearStore {
    project: String,
    conn: LinearConnection,
    /// An injected client (tests); `None` builds one per call from the
    /// project's key (or the installed fake).
    client: Option<LinearClient>,
}

impl std::fmt::Debug for LinearStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinearStore")
            .field("project", &self.project)
            .field("team", &self.conn.team)
            .finish_non_exhaustive()
    }
}

/// One call's resolved context.
struct Ctx {
    client: LinearClient,
    /// The team and the board rules, resolved to ids.
    board: LinearBoardRules,
    /// The rules as one filter expression ([`compile::rules_expr`]).
    rules: Expr,
    /// The project's status catalog when it is synced from Linear (each
    /// status carries its state's uuid); `None` maps by state name.
    catalog: Option<ProjectStatuses>,
}

impl Ctx {
    /// The `IssueFilter` of the board's issues (the team scope and the
    /// rules), or `None` when the rules match nothing.
    fn visible(&self) -> Option<serde_json::Map<String, Value>> {
        scope_filter(&self.board.team_id, &self.rules)
    }

    /// The team scope alone.
    fn team(&self) -> serde_json::Map<String, Value> {
        team_filter(&self.board.team_id)
    }
}

/// A mapped issue plus what the store needs beside it.
struct Row {
    tf: IssueFile,
    /// Closed in Linear (a completed or canceled state): done history, not
    /// the open board, whatever the status id.
    closed: bool,
    uuid: String,
    number: i64,
    sort: f64,
}

impl LinearStore {
    /// A store for `project` over its Linear filters, using the project's API
    /// key (env → keychain → `tokens.yml`), or the fake a test installed.
    pub fn new(project: impl Into<String>, conn: LinearConnection) -> Self {
        // A test that installed the fake builds a fresh store per scenario;
        // start it with clean process caches (they outlive any one test).
        #[cfg(any(test, feature = "test-support"))]
        if crate::linear_client::test_runner_installed() {
            clear_linear_caches_for_test();
        }
        LinearStore {
            project: project.into(),
            conn,
            client: None,
        }
    }

    /// A store over an explicit client.
    pub fn with_client(
        project: impl Into<String>,
        conn: LinearConnection,
        client: LinearClient,
    ) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        clear_linear_caches_for_test();
        LinearStore {
            project: project.into(),
            conn,
            client: Some(client),
        }
    }

    /// The project's filters as configured.
    pub fn connection(&self) -> &LinearConnection {
        &self.conn
    }

    fn client(&self) -> Result<LinearClient> {
        match &self.client {
            Some(c) => Ok(c.clone()),
            None => Ok(LinearClient::for_project(Some(&self.project))?.caller("store")),
        }
    }

    fn ctx(&self) -> Result<Ctx> {
        let client = self.client()?;
        let board = resolve_board_rules_cached(&client, &self.project, &self.conn)?;
        let rules = rules_expr(&board.rules, &board.resolution);
        let catalog = crate::load_project_statuses(&self.project)
            .ok()
            .filter(|c| c.managed_by == Some(TrackerName::Linear));
        Ok(Ctx { client, board, rules, catalog })
    }

    /// The board-index identity this store's index carries.
    fn identity(&self) -> String {
        crate::board_index::linear_board_repo(&self.conn)
    }

    // --- caches ---------------------------------------------------------------

    /// The team's workflow states, from the process cache when fresh.
    fn states(&self, ctx: &Ctx, fresh: bool) -> Result<Vec<LinearState>> {
        let team = &ctx.board.team_id;
        if !fresh {
            if let Some((at, states)) = lock(states_cache()).get(team) {
                if at.elapsed() < STATES_TTL {
                    return Ok(states.clone());
                }
            }
        }
        let states = ctx.client.team_states(team)?;
        lock(states_cache()).insert(team.clone(), (Instant::now(), states.clone()));
        Ok(states)
    }

    /// The state a move to `col` writes, re-reading the team's states once
    /// when the cached list has none (a state added in Linear since).
    fn target_state(&self, ctx: &Ctx, col: &Column) -> Result<LinearState> {
        for fresh in [false, true] {
            let states = self.states(ctx, fresh)?;
            if let Some(s) = state_for_column(&states, col, ctx.catalog.as_ref()) {
                return Ok(s.clone());
            }
        }
        Err(Error::Other(format!(
            "no Linear workflow state in team {} maps to status `{}`; add a state named `{}` \
             to the team (or rename one)",
            ctx.board.team_key,
            col.as_str(),
            col.default_status_name(),
        )))
    }

    /// The API key's owner, cached per key for the process.
    fn viewer(&self, ctx: &Ctx) -> Result<LinearUser> {
        let key = ctx.client.budget_key().to_string();
        if let Some(v) = lock(viewer_cache()).get(&key) {
            return Ok(v.clone());
        }
        let viewer = ctx.client.viewer()?;
        lock(viewer_cache()).insert(key, viewer.clone());
        Ok(viewer)
    }

    fn remember(&self, ctx: &Ctx, row: &Row) {
        let key = (ctx.board.team_id.clone(), row.tf.task.id.clone());
        lock(number_cache()).insert(key.clone(), row.number);
        lock(sort_cache()).insert(key, row.sort);
    }

    fn cached_number(&self, ctx: &Ctx, id: &str) -> Option<i64> {
        lock(number_cache())
            .get(&(ctx.board.team_id.clone(), id.to_string()))
            .copied()
    }

    fn cached_sort(&self, ctx: &Ctx, id: &str) -> Option<f64> {
        lock(sort_cache())
            .get(&(ctx.board.team_id.clone(), id.to_string()))
            .copied()
    }

    fn valid_index(&self) -> Option<crate::BoardIndex> {
        crate::board_index::read_valid_board_index(&self.project, Some(&self.identity()))
    }

    // --- mapping --------------------------------------------------------------

    /// Map one issue, with `priority` as its rank (the caller ranks).
    fn row(&self, ctx: &Ctx, issue: LinearIssue, priority: u32) -> Row {
        let meta = match read_meta(&issue) {
            Ok(m) => m,
            Err(detail) => {
                tracing::warn!(
                    project = %self.project,
                    issue = %issue.identifier,
                    %detail,
                    "Linear issue's Shelbi attachment metadata doesn't parse; reading it \
                     without Shelbi fields"
                );
                LinearMeta::default()
            }
        };
        let id = shelbi_id(&issue, &meta);
        let workflow = meta.workflow.or_else(|| self.rule_workflow(ctx, &issue, &id));
        let task = Issue {
            id,
            title: issue.title.clone(),
            column: column_for_state(&issue.state, ctx.catalog.as_ref()),
            priority,
            assigned_to: None,
            workflow,
            branch: meta.branch,
            pr: meta.pr,
            depends_on: meta.depends_on,
            prefers_machine: meta.prefers_machine,
            zen: meta.zen,
            launch: meta.launch,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
            params: meta.params,
        };
        Row {
            tf: IssueFile {
                task,
                body: issue.description.clone().unwrap_or_default(),
                tracker_assignees: issue.assignee.iter().map(user_token).collect(),
                home: linear_home(&issue),
            },
            closed: is_closed_state(&issue.state),
            uuid: issue.id.clone(),
            number: issue.number_i64(),
            sort: issue.sort_order,
        }
    }

    /// The workflow a board rule gives `issue`: only an issue made in Linear
    /// that carries no Shelbi metadata takes one (plan D6), and it is the one
    /// the published board shows. Nothing is read with no rules.
    fn rule_workflow(&self, ctx: &Ctx, issue: &LinearIssue, id: &str) -> Option<String> {
        if ctx.board.rules.is_empty() || issue.shelbi_attachment().is_some() {
            return None;
        }
        crate::issue_rules::published_workflow(&self.project, &self.identity(), &ctx.board.rules, id)
    }

    /// Map a set of issues, ranking each within its status by `sortOrder`.
    fn rows(&self, ctx: &Ctx, issues: Vec<LinearIssue>) -> Vec<Row> {
        let mut rows: Vec<Row> = issues.into_iter().map(|i| self.row(ctx, i, 0)).collect();
        rank(&mut rows);
        for row in &rows {
            self.remember(ctx, row);
        }
        rows
    }

    /// One issue mapped outside a full read: its rank comes from where its
    /// `sortOrder` falls among the published index's cards in its status.
    fn single_row(&self, ctx: &Ctx, issue: LinearIssue) -> Row {
        let mut row = self.row(ctx, issue, 0);
        row.tf.task.priority = self
            .valid_index()
            .map(|idx| {
                idx.board
                    .iter()
                    .filter(|tf| tf.task.column == row.tf.task.column && tf.task.id != row.tf.task.id)
                    .filter(|tf| self.cached_sort(ctx, &tf.task.id).is_some_and(|s| s < row.sort))
                    .count() as u32
            })
            .unwrap_or(0);
        self.remember(ctx, &row);
        row
    }

    fn with_overlay(&self, mut tf: IssueFile) -> Result<IssueFile> {
        tf.task.assigned_to = crate::get_task_assignment(&self.project, &tf.task.id)?;
        Ok(tf)
    }

    fn workflow_name(&self, tf: &IssueFile) -> String {
        match &tf.task.workflow {
            Some(w) => w.clone(),
            None => crate::load_project(&self.project)
                .map(|p| p.default_workflow_name().to_string())
                .unwrap_or_else(|_| DEFAULT_WORKFLOW_NAME.to_string()),
        }
    }

    // --- reads ----------------------------------------------------------------

    fn read(&self, ctx: &Ctx, extra: Value) -> Result<Vec<Row>> {
        let Some(visible) = ctx.visible() else {
            return Ok(Vec::new());
        };
        let issues = ctx.client.issues(&IssueQuery::new(with(visible, extra)))?;
        Ok(self.rows(ctx, issues))
    }

    fn board(&self, ctx: &Ctx, extra: Value) -> Result<Vec<IssueFile>> {
        let assignments = crate::task_assignments(&self.project)?;
        Ok(finish(self.read(ctx, extra)?, &assignments).0)
    }

    /// The issues matching `extra` among the board's, or the whole team's
    /// when `team_wide` (one page is plenty for a lookup).
    fn lookup(&self, ctx: &Ctx, extra: Value, team_wide: bool) -> Result<Vec<LinearIssue>> {
        let base = if team_wide { Some(ctx.team()) } else { ctx.visible() };
        let Some(base) = base else {
            return Ok(Vec::new());
        };
        Ok(ctx.client.issues_page(&IssueQuery::new(with(base, extra)), 10, None)?.nodes)
    }

    /// Whether `id` is on the published board (or the board this process
    /// last read): such an issue is read in the whole team, so one kept on the board after it stopped matching the
    /// rules (work under way on it) is still found.
    fn on_published_board(&self, id: &str) -> bool {
        lock(board_memo()).get(&self.project).is_some_and(|ids| ids.contains(id))
            || self.valid_index().is_some_and(|i| i.board.iter().any(|tf| tf.task.id == id))
    }

    /// Resolve a Shelbi id to its Linear issue: among the issues the rules
    /// select, or in the whole team when it is on the published board.
    fn get_raw(&self, ctx: &Ctx, id: &str) -> Result<Option<LinearIssue>> {
        self.find(ctx, id, self.on_published_board(id))
    }

    /// [`get_raw`](Self::get_raw) in the whole team (`team_wide`), or only
    /// among the issues the rules select.
    fn find(&self, ctx: &Ctx, id: &str, team_wide: bool) -> Result<Option<LinearIssue>> {
        shelbi_core::validate_task_id(id)?;
        let mut numbers: Vec<i64> = Vec::new();
        let index_number = || self.valid_index().and_then(|i| i.numbers.get(id).copied());
        for n in [
            self.cached_number(ctx, id),
            index_number(),
            number_from_id(id, &ctx.board.team_key),
        ]
        .into_iter()
        .flatten()
        {
            if !numbers.contains(&n) {
                numbers.push(n);
            }
        }
        for n in numbers {
            for issue in self.lookup(ctx, json!({ "number": { "eq": n } }), team_wide)? {
                if self.id_of(&issue) == id {
                    return Ok(Some(issue));
                }
            }
        }
        Ok(self
            .lookup(ctx, attachment_filter(id), team_wide)?
            .into_iter()
            .find(|issue| self.id_of(issue) == id))
    }

    /// Why the team's issue `id` is, or isn't, on the board, read fresh
    /// whatever the rules say of it: what `shelbi issue why` answers for one
    /// that isn't on the published board. `None` when the team has no such
    /// issue.
    pub(crate) fn why(&self, reference: &str, id: &str) -> Result<Option<shelbi_core::matching::IssueWhy>> {
        let ctx = self.ctx()?;
        // `ENG-12` names the issue whatever Shelbi's own id for it is.
        let numbered = match number_from_id(id, &ctx.board.team_key) {
            Some(n) => self.lookup(&ctx, json!({ "number": { "eq": n } }), true)?.into_iter().next(),
            None => None,
        };
        let Some(issue) = numbered.map_or_else(|| self.find(&ctx, id, true), |i| Ok(Some(i)))? else {
            return Ok(None);
        };
        let facts = linear_facts(&issue);
        let row = self.row(&ctx, issue, 0);
        let mut trace = shelbi_core::matching::explain(&ctx.board.rules, &facts, &ctx.board.resolution);
        trace.keep_own_workflow(&ctx.board.rules, &facts, crate::board_rules::own_workflow(&row.tf));
        let mut why = shelbi_core::matching::IssueWhy::evaluated(reference, trace, None);
        if row.closed {
            why = why.closed();
        }
        why.id = Some(row.tf.task.id.clone());
        why.tracker_ref = row.tf.home.identifier().map(str::to_string);
        why.title = Some(row.tf.task.title.clone());
        Ok(Some(why))
    }

    fn id_of(&self, issue: &LinearIssue) -> String {
        shelbi_id(issue, &read_meta(issue).unwrap_or_default())
    }

    fn require(&self, ctx: &Ctx, id: &str) -> Result<LinearIssue> {
        self.get_raw(ctx, id)?.ok_or_else(|| {
            Error::Other(format!(
                "issue `{id}` not found in Linear team {} (or outside this project's board rules)",
                ctx.board.team_key
            ))
        })
    }

    /// An issue by its uuid, team-scoped but without the optional filters
    /// (the reconcile read after an unknown-outcome create).
    fn by_uuid(&self, ctx: &Ctx, uuid: &str) -> Result<Option<LinearIssue>> {
        let filter = with(ctx.team(), json!({ "id": { "eq": uuid } }));
        Ok(ctx
            .client
            .issues_page(&IssueQuery::new(filter), 1, None)?
            .nodes
            .into_iter()
            .next())
    }

    /// The cards in `col`, ordered (ranked) by `sortOrder`, as `(id, uuid,
    /// sort)`.
    fn column_order(&self, ctx: &Ctx, col: &Column) -> Result<Vec<(String, String, f64)>> {
        let state_ids = state_ids_for_column(&self.states(ctx, false)?, col, ctx.catalog.as_ref());
        if state_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.read(ctx, json!({ "state": { "id": { "in": state_ids } } }))?;
        Ok(rows
            .into_iter()
            .map(|r| (r.tf.task.id, r.uuid, r.sort))
            .collect())
    }

    /// Decide which of `scanned` (open issues, each with its facts) are on
    /// the board under the rules: matched, or held because work had started
    /// on one that stopped matching ([`crate::board_rules::apply_rules`]).
    /// Returns the ranked board with the overlay folded, its numbers, and
    /// what the rules did.
    fn apply_rules(
        &self,
        ctx: &Ctx,
        scanned: Vec<(Row, shelbi_core::matching::IssueFacts)>,
        previous: &[IssueFile],
        assignments: &BTreeMap<String, String>,
    ) -> (Vec<IssueFile>, Vec<(String, i64)>, RulesRead) {
        let scan = scanned
            .iter()
            .map(|(row, facts)| ScanRow {
                issue: fold(row.tf.clone(), assignments),
                number: row.number,
                facts: facts.clone(),
                entering: false,
            })
            .collect();
        let applied = crate::board_rules::apply_rules(
            &self.project,
            &ctx.board.rules,
            &ctx.board.resolution,
            scan,
            previous,
        );
        // The kept issues, on the workflow the rules settled them on.
        let keep: BTreeMap<&str, &Option<String>> =
            applied.board.iter().map(|tf| (tf.task.id.as_str(), &tf.task.workflow)).collect();
        let mut rows: Vec<Row> = scanned
            .into_iter()
            .filter_map(|(mut row, _)| {
                row.tf.task.workflow = keep.get(row.tf.task.id.as_str()).map(|w| (*w).clone())?;
                Some(row)
            })
            .collect();
        rank(&mut rows);
        for row in rows.iter().filter(|r| !r.uuid.is_empty()) {
            self.remember(ctx, row);
        }
        {
            let mut cache = lock(facts_cache());
            for (id, facts) in &applied.rules.facts {
                if keep.contains_key(id.as_str()) {
                    cache.insert((ctx.board.team_id.clone(), id.clone()), facts.clone());
                }
            }
        }
        lock(board_memo()).insert(self.project.clone(), keep.keys().map(|id| id.to_string()).collect());
        lock(rules_memo()).insert(
            self.project.clone(),
            (
                applied.rules.fingerprint.clone(),
                (!applied.rules.rules.is_empty()).then(|| applied.rules.resolution.clone()),
            ),
        );
        let (board, numbers) = finish(rows, assignments);
        (board, numbers, applied.rules)
    }

    // --- writes ---------------------------------------------------------------

    /// Publish a just-written issue to the board index / done history (the
    /// GitHub backend's write-through), best-effort.
    fn publish(&self, row: &Row) -> Result<IssueFile> {
        let tf = self.with_overlay(row.tf.clone())?;
        if row.closed {
            let _ = crate::board_index::remove_board_index_issue(&self.project, &tf.task.id);
            let _ = crate::done_history::patch_done_history_issue(&self.project, &tf);
        } else {
            let _ = crate::board_index::patch_board_index_issue_with_number(
                &self.project,
                &tf,
                Some(row.number),
            );
            let _ = crate::done_history::remove_done_history_issue(&self.project, &tf.task.id);
        }
        Ok(tf)
    }

    /// The `assigned_to`-only publish (see `GitHubStore::set_fields`).
    fn publish_assignment_overlay(&self, id: &str) -> Result<()> {
        let Some(idx) = crate::board_index::read_board_index(&self.project) else {
            return Ok(());
        };
        let Some(entry) = idx.board.iter().find(|f| f.task.id == id) else {
            return Ok(());
        };
        let tf = self.with_overlay(entry.clone())?;
        let _ = crate::board_index::patch_board_index_issue(&self.project, &tf);
        Ok(())
    }

    fn update(&self, ctx: &Ctx, uuid: &str, input: Value) -> Result<LinearIssue> {
        Ok(ctx.client.update_issue(uuid, input)?)
    }

    /// Write `meta` into the issue's Shelbi attachment and fold it onto
    /// `issue`.
    fn write_meta(&self, ctx: &Ctx, issue: &mut LinearIssue, id: &str, meta: &LinearMeta) -> Result<()> {
        let input = attachment_input(&issue.id, &ctx.board.team_key, id, meta)
            .map_err(|detail| Error::MalformedIssueMetadata { id: id.to_string(), detail })?;
        let att = ctx.client.upsert_attachment(input)?;
        merge_attachment(issue, att);
        Ok(())
    }

    fn meta_for_write(&self, issue: &LinearIssue, id: &str) -> Result<LinearMeta> {
        read_meta(issue).map_err(|detail| Error::MalformedIssueMetadata {
            id: id.to_string(),
            detail,
        })
    }

    /// The sortOrder that puts a card at `position` (`None` = the end) of
    /// `col`, given its current order (without the card).
    fn sort_for_position(order: &[(String, String, f64)], position: Option<usize>) -> f64 {
        let at = position.unwrap_or(order.len()).min(order.len());
        let before = at.checked_sub(1).map(|i| order[i].2);
        let after = order.get(at).map(|o| o.2);
        sort_between(before, after)
    }

    fn move_inner(&self, ctx: &Ctx, id: &str, to: &Column) -> Result<Option<StatusMove>> {
        let issue = self.require(ctx, id)?;
        let from = column_for_state(&issue.state, ctx.catalog.as_ref());
        if from == *to {
            return Ok(None);
        }
        let workflow = self.workflow_name(&self.row(ctx, issue.clone(), 0).tf);
        let state = self.target_state(ctx, to)?;
        let after = self.update(ctx, &issue.id, json!({ "stateId": state.id }))?;
        let applied = column_for_state(&after.state, ctx.catalog.as_ref());
        if applied != *to {
            return Err(Error::Other(format!(
                "issue `{id}` in Linear: move did not apply; its state is `{}` (status `{}`), \
                 expected status `{}`",
                after.state.name,
                applied.as_str(),
                to.as_str()
            )));
        }
        let row = self.single_row(ctx, after);
        self.publish(&row)?;
        Ok(Some(StatusMove {
            from,
            to: to.clone(),
            workflow,
        }))
    }
}

impl LinearStore {
    /// The statuses this team's board offers, in Linear's order (by state
    /// position): each workflow state's Shelbi status id and its category (the
    /// synced catalog's when there is one, else the default for the state's
    /// type). What `issue-store migrate --to linear` maps a source status onto
    /// when the team has no state of the same name. A status two states share
    /// is listed once.
    pub fn status_columns(&self) -> Result<Vec<(Column, shelbi_core::StatusCategory)>> {
        let ctx = self.ctx()?;
        let mut states = self.states(&ctx, true)?;
        states.sort_by(|a, b| a.position.total_cmp(&b.position));
        let mut out: Vec<(Column, shelbi_core::StatusCategory)> = Vec::new();
        for state in &states {
            let col = column_for_state(state, ctx.catalog.as_ref());
            if out.iter().any(|(c, _)| *c == col) {
                continue;
            }
            let category = ctx
                .catalog
                .as_ref()
                .and_then(|c| c.get(col.as_str()))
                .map(|st| st.category)
                .unwrap_or_else(|| crate::linear_statuses::default_category(state.kind, &state.name));
            out.push((col, category));
        }
        Ok(out)
    }

    /// One page (1-based) of the board's issue search: Linear's full-text
    /// `searchIssues` for `query`, narrowed by the project's filters (team,
    /// and project / label / assignee when set), open and closed alike, in
    /// Linear's relevance order, mapped exactly as a board read maps them with
    /// the local assignment overlay folded in.
    ///
    /// Linear pages by cursor, so the cursor ending each page is remembered
    /// per query; a page whose cursor isn't known yet (a cold process asked
    /// for page 3) walks forward from the last one known.
    pub fn search_issues(
        &self,
        query: &str,
        page: u32,
    ) -> std::result::Result<crate::IssueSearchPage, crate::IssueSearchError> {
        use crate::IssueSearchError as E;
        let failed = |e: Error| E::Failed(e.to_string());
        let term = query.trim();
        let ctx = self.ctx().map_err(failed)?;
        let Some(visible) = ctx.visible() else {
            return Ok(crate::IssueSearchPage { issues: Vec::new(), total_count: 0, incomplete: false });
        };
        let filter = Value::Object(visible);
        let page = page.max(1) as usize;
        let key = (self.identity(), term.to_string());
        let mut known: Vec<Option<String>> =
            lock(search_cursor_cache()).get(&key).cloned().unwrap_or_default();
        // `known[k]` is the cursor after page k+1; page p starts after known[p-2].
        let mut current = known.len().min(page - 1);
        loop {
            let after = current.checked_sub(1).and_then(|i| known[i].clone());
            if current > 0 && after.is_none() {
                // The search ran out before the page asked for.
                return Ok(crate::IssueSearchPage { issues: Vec::new(), total_count: 0, incomplete: false });
            }
            let result = ctx
                .client
                .search_issues(term, filter.clone(), crate::ISSUE_SEARCH_PAGE_SIZE, after.as_deref())
                .map_err(|e| match e {
                    LinearError::RateLimited { .. } => E::RateLimited,
                    LinearError::Transport(_) => E::Unreachable,
                    other => E::Failed(other.to_string()),
                })?;
            known.truncate(current);
            known.push(result.page_info.end_cursor.clone());
            current += 1;
            if current == page {
                remember_search_cursors(key, known);
                let assignments = crate::task_assignments(&self.project).map_err(failed)?;
                let issues = result
                    .nodes
                    .into_iter()
                    .filter(|i| i.archived_at.is_none())
                    .map(|i| fold(self.row(&ctx, i, 0).tf, &assignments))
                    .collect();
                return Ok(crate::IssueSearchPage {
                    issues,
                    total_count: result.total_count,
                    incomplete: false,
                });
            }
        }
    }
}

impl IssueStore for LinearStore {
    fn list(&self) -> Result<Vec<IssueFile>> {
        let ctx = self.ctx()?;
        self.board(&ctx, Value::Null)
    }

    fn list_open(&self) -> Result<Vec<IssueFile>> {
        let ctx = self.ctx()?;
        self.board(&ctx, terminal_filter(false))
    }

    fn list_closed(&self) -> Result<Vec<IssueFile>> {
        let ctx = self.ctx()?;
        self.board(&ctx, terminal_filter(true))
    }

    fn closed_page(&self, after: Option<&str>) -> Result<ClosedPage> {
        let ctx = self.ctx()?;
        let Some(visible) = ctx.visible() else {
            return Ok(ClosedPage::default());
        };
        let filter = with(visible, terminal_filter(true));
        let page = ctx.client.issues_page(
            &IssueQuery::new(filter).order(IssueOrder::UpdatedAt),
            CLOSED_PAGE_SIZE,
            after,
        )?;
        let assignments = crate::task_assignments(&self.project)?;
        let mut rows = self.rows(&ctx, page.nodes);
        // Newest-updated first, as the page was read.
        rows.sort_by_key(|r| std::cmp::Reverse(r.tf.task.updated_at));
        let budget = ctx.client.budget();
        Ok(ClosedPage {
            issues: rows.into_iter().map(|r| fold(r.tf, &assignments)).collect(),
            next_cursor: page.page_info.end_cursor,
            remaining: budget.requests.remaining,
            reset: budget.requests.reset_at,
            stale: None,
        })
    }

    fn refresh_board(
        &self,
        since: Option<DateTime<Utc>>,
        previous: &[IssueFile],
    ) -> Result<BoardRead> {
        let ctx = self.ctx()?;
        let viewer_login = self.viewer(&ctx).ok().map(|v| user_token(&v));
        // The tighter of the key's two buckets (requests, complexity): the
        // one that would stop the board first, and whose reset the stale
        // banner should name.
        let budget = |client: &LinearClient| {
            let tight = client.budget().tightest().map(|(_, b)| b).unwrap_or_default();
            (tight.remaining, tight.reset_at)
        };
        let assignments = crate::task_assignments(&self.project)?;
        let index = self.valid_index();
        let read = |board: Vec<IssueFile>, numbers: Vec<(String, i64)>, rules: RulesRead| {
            let (remaining, reset) = budget(&ctx.client);
            BoardRead {
                board,
                numbers,
                remaining,
                reset,
                rest_fallback: false,
                reopened: Vec::new(),
                viewer_login: viewer_login.clone(),
                rules: Some(rules),
            }
        };
        let cold = || -> Result<BoardRead> {
            // The rules' open issues, plus every issue on the previous board,
            // so one that stopped matching is seen (and held, or reported as
            // having left) rather than silently missing. Still one query.
            let numbers: Vec<i64> = previous
                .iter()
                .filter_map(|tf| {
                    self.cached_number(&ctx, &tf.task.id)
                        .or_else(|| index.as_ref().and_then(|i| i.numbers.get(&tf.task.id).copied()))
                })
                .collect();
            let issues = match scope_filter(&ctx.board.team_id, &Expr::or([ctx.rules.clone(), numbers_expr(&numbers)])) {
                Some(filter) => ctx.client.issues(&IssueQuery::new(with(filter, terminal_filter(false))))?,
                None => Vec::new(),
            };
            let scanned = issues
                .into_iter()
                .map(|issue| {
                    let facts = linear_facts(&issue);
                    (self.row(&ctx, issue, 0), facts)
                })
                .collect();
            let (board, numbers, rules) = self.apply_rules(&ctx, scanned, previous, &assignments);
            Ok(read(board, numbers, rules))
        };
        let Some(since) = since else {
            return cold();
        };
        // A rules edit, or a resolve that changed (a cycle rolled over), can
        // change what the board selects: read it whole.
        // What the last board was read under: this process's memo, else
        // what the published index records (a restarted daemon).
        let expected = (
            rules_fingerprint(&ctx.board.rules),
            (!ctx.board.rules.is_empty()).then(|| ctx.board.resolution.clone()),
        );
        let last = lock(rules_memo()).get(&self.project).cloned().or_else(|| {
            index
                .as_ref()
                .and_then(|i| Some((i.rules_fingerprint.clone()?, i.rules_resolution.clone())))
        });
        if last.as_ref() != Some(&expected) {
            return cold();
        }

        // Warm tick: every team issue touched since the watermark, archived
        // ones included, so a card that closed, was archived, or stopped
        // matching the rules is seen.
        // Linear's `updatedAt` has milliseconds and the watermark is finer, so
        // ask from the start of its millisecond, inclusive: a change later in
        // that same millisecond would otherwise read as older than it.
        let since = chrono::SubsecRound::trunc_subsecs(since, 3);
        let filter = with(ctx.team(), json!({ "updatedAt": { "gte": since.to_rfc3339() } }));
        let touched = ctx.client.issues(
            &IssueQuery::new(filter)
                .order(IssueOrder::UpdatedAt)
                .include_archived(true),
        )?;
        // Ranking the merged board needs every card's sortOrder; a process
        // that hasn't seen one (a daemon restart) reads the board whole once.
        if !touched.is_empty() && previous.iter().any(|tf| self.cached_sort(&ctx, &tf.task.id).is_none()) {
            return cold();
        }
        // The untouched cards are evaluated again with the facts the last
        // publish recorded; without them (an index from before the rules)
        // there is nothing to evaluate, so read whole.
        let facts = index.as_ref().map(|i| i.facts.clone()).unwrap_or_default();
        let mut by_id: BTreeMap<String, (Row, shelbi_core::matching::IssueFacts)> = BTreeMap::new();
        for tf in previous {
            let id = tf.task.id.clone();
            let memo = lock(facts_cache()).get(&(ctx.board.team_id.clone(), id.clone())).cloned();
            let known = match memo.or_else(|| facts.get(&id).cloned()) {
                Some(f) => f,
                None if ctx.board.rules.is_empty() => Default::default(),
                None => return cold(),
            };
            let row = Row {
                tf: tf.clone(),
                closed: false,
                uuid: String::new(),
                number: self.cached_number(&ctx, &id).unwrap_or(0),
                sort: self.cached_sort(&ctx, &id).unwrap_or(f64::MAX),
            };
            by_id.insert(id, (row, known));
        }
        for issue in touched {
            let archived = issue.archived_at.is_some();
            let facts = linear_facts(&issue);
            let row = self.row(&ctx, issue, 0);
            if archived || row.closed {
                by_id.remove(&row.tf.task.id);
            } else {
                by_id.insert(row.tf.task.id.clone(), (row, facts));
            }
        }
        let (board, numbers, rules) = self.apply_rules(&ctx, by_id.into_values().collect(), previous, &assignments);
        Ok(read(board, numbers, rules))
    }

    fn rules_fingerprint(&self) -> Option<String> {
        Some(rules_fingerprint(&self.conn.effective_rules()))
    }

    fn list_in_status(&self, status: &Column) -> Result<Vec<IssueFile>> {
        let ctx = self.ctx()?;
        // Read the side of the board (open or history) the status's states
        // are on; a status with no state yet falls back to its category.
        let states = self.states(&ctx, false)?;
        let closed = match state_for_column(&states, status, ctx.catalog.as_ref()) {
            Some(st) => is_closed_state(st),
            None => is_terminal(status),
        };
        Ok(self
            .board(&ctx, terminal_filter(closed))?
            .into_iter()
            .filter(|tf| tf.task.column == *status)
            .collect())
    }

    fn get(&self, id: &str) -> Result<Option<IssueFile>> {
        let ctx = self.ctx()?;
        let Some(issue) = self.get_raw(&ctx, id)? else {
            return Ok(None);
        };
        let row = self.single_row(&ctx, issue);
        Ok(Some(self.with_overlay(row.tf)?))
    }

    fn fetch_many(&self, ids: &[&str]) -> Result<Vec<IssueFile>> {
        let (found, failed) = self.fetch_many_partial(ids)?;
        if let Some(id) = failed.first() {
            // Re-run the failing id to surface its error.
            self.get(id)?;
        }
        Ok(found)
    }

    fn fetch_many_partial(&self, ids: &[&str]) -> Result<(Vec<IssueFile>, Vec<String>)> {
        let ctx = self.ctx()?;
        // Ids with a known number are read in one request; the rest resolve
        // one at a time (by attachment), each failure isolated.
        let mut numbered: BTreeMap<i64, String> = BTreeMap::new();
        let mut others: Vec<&str> = Vec::new();
        let index = self.valid_index();
        for id in ids {
            let n = self
                .cached_number(&ctx, id)
                .or_else(|| index.as_ref().and_then(|i| i.numbers.get(*id).copied()))
                .or_else(|| number_from_id(id, &ctx.board.team_key));
            match n {
                Some(n) => {
                    numbered.insert(n, (*id).to_string());
                }
                None => others.push(id),
            }
        }
        let mut found = Vec::new();
        let mut failed = Vec::new();
        if !numbered.is_empty() {
            let nums: Vec<i64> = numbered.keys().copied().collect();
            // The board's issues, and any of these on the published board
            // (one kept after it stopped matching is still read).
            let on_board: Vec<i64> = index
                .as_ref()
                .map(|i| {
                    numbered
                        .iter()
                        .filter(|(_, id)| i.board.iter().any(|tf| tf.task.id == **id))
                        .map(|(n, _)| *n)
                        .collect()
                })
                .unwrap_or_default();
            let scope = scope_filter(&ctx.board.team_id, &Expr::or([ctx.rules.clone(), numbers_expr(&on_board)]));
            let read = match scope {
                Some(scope) => {
                    let filter = with(scope, json!({ "number": { "in": nums } }));
                    ctx.client.issues(&IssueQuery::new(filter))
                }
                None => Ok(Vec::new()),
            };
            match read {
                Ok(issues) => {
                    let wanted: Vec<&String> = numbered.values().collect();
                    let mut hit: Vec<String> = Vec::new();
                    for issue in issues {
                        let row = self.single_row(&ctx, issue);
                        if wanted.contains(&&row.tf.task.id) {
                            hit.push(row.tf.task.id.clone());
                            found.push(self.with_overlay(row.tf)?);
                        }
                    }
                    // A number that named a different issue: resolve by id.
                    others.extend(
                        numbered
                            .values()
                            .filter(|id| !hit.contains(id))
                            .filter_map(|id| ids.iter().find(|i| **i == id.as_str()).copied()),
                    );
                }
                Err(_) => failed.extend(numbered.into_values()),
            }
        }
        for id in others {
            match self.get_raw(&ctx, id) {
                Ok(Some(issue)) => {
                    let row = self.single_row(&ctx, issue);
                    found.push(self.with_overlay(row.tf)?);
                }
                Ok(None) => {}
                Err(_) => failed.push(id.to_string()),
            }
        }
        Ok((found, failed))
    }

    fn add(&self, spec: NewIssue) -> Result<Issue> {
        Ok(self.add_with_assignees(spec)?.issue)
    }

    fn add_with_assignees(&self, mut spec: NewIssue) -> Result<crate::Added> {
        shelbi_core::validate_task_id(&spec.id)?;
        let ctx = self.ctx()?;
        // Under the board rules, plan the issue before anything is written: a
        // create no rule would show is refused with what's missing (plan §3.2,
        // U7). A create that asks nothing (a migration onto Linear) gets the
        // default rule's fields when one can hold it, and just the viewer
        // otherwise, with a warning.
        let mut warnings = Vec::new();
        let plan = match spec.rule_ask.take() {
            Some(ask) => Some(self.plan_create(&ctx, &ask, &spec.column)?),
            None => match self.plan_create(&ctx, &crate::RuleAsk::cli(), &spec.column) {
                Ok(plan) => Some(plan),
                Err(e) => {
                    warnings.push(format!("`{}` was created outside the board rules: {e}", spec.id));
                    None
                }
            },
        };
        let fields = match &plan {
            Some(plan) => creation_fields(plan, &ctx.board.resolution)?,
            None => CreateFields { assignee: ctx.board.resolution.me.clone(), ..CreateFields::default() },
        };
        if self.get_raw(&ctx, &spec.id)?.is_some() {
            return Err(Error::Other(format!(
                "issue `{}` already exists in Linear team {}",
                spec.id, ctx.board.team_key
            )));
        }
        let state = self.target_state(&ctx, &spec.column)?;
        let order = self.column_order(&ctx, &spec.column)?;
        let position = spec.priority.map(|p| p as usize).unwrap_or(order.len()).min(order.len());
        let sort = Self::sort_for_position(&order, Some(position));

        let uuid = new_uuid();
        let mut input = json!({
            "id": uuid,
            "teamId": ctx.board.team_id,
            "title": spec.title,
            "description": spec.body,
            "stateId": state.id,
            "sortOrder": sort,
            "preserveSortOrderOnCreate": true,
        });
        fields.apply(&mut input);
        let meta = LinearMeta {
            id: Some(spec.id.clone()),
            workflow: spec.workflow.clone(),
            branch: spec.branch.clone(),
            pr: spec.pr.clone(),
            depends_on: spec.depends_on.clone(),
            prefers_machine: spec.prefers_machine.clone(),
            zen: spec.zen.clone(),
            launch: spec.launch.clone(),
            params: spec.params.clone(),
        };
        let attachment = attachment_input(&uuid, &ctx.board.team_key, &spec.id, &meta).map_err(|detail| {
            Error::MalformedIssueMetadata {
                id: spec.id.clone(),
                detail,
            }
        })?;

        let created = match ctx.client.create_issue(input, Some(attachment.clone())) {
            Ok(issue) => issue,
            // The create may have applied (a timeout, a 5xx, or the issue
            // landed and its attachment failed): read the client-chosen id.
            Err(e) if may_have_applied(&e) => match self.by_uuid(&ctx, &uuid) {
                Ok(Some(mut issue)) => {
                    if issue.shelbi_attachment().is_none() {
                        let att = ctx.client.upsert_attachment(attachment)?;
                        merge_attachment(&mut issue, att);
                    }
                    issue
                }
                Ok(None) if !is_ambiguous(&e) => return Err(e.into()),
                _ => {
                    return Err(Error::UnknownWriteOutcome(format!(
                        "creating issue `{id}` in Linear team {team}: the request reached \
                         Linear but no usable response came back ({e}), so the issue may or \
                         may not have been created; it was not retried to avoid a duplicate. \
                         Run `shelbi issue show {id}` to check, then retry only if it is absent.",
                        id = spec.id,
                        team = ctx.board.team_key,
                    )))
                }
            },
            Err(e) => return Err(e.into()),
        };

        let mut notes = Vec::new();
        if let Some(plan) = &plan {
            self.check_created(&ctx, plan, &created, &mut notes, &mut warnings);
        }
        let mut row = self.row(&ctx, created, position as u32);
        row.tf.task.column = spec.column.clone();
        self.remember(&ctx, &row);
        if !row.closed {
            let _ = crate::board_index::record_board_index_number(&self.project, &spec.id, row.number);
        }
        let tf = self.publish(&row)?;
        let assignees = tf.tracker_assignees.clone();
        let mut issue = tf.task;
        issue.assigned_to = None;
        Ok(crate::Added { issue, tracker_assignees: assignees, notes, warnings })
    }

    fn viewer_login(&self) -> Option<String> {
        if let Some(login) = self.valid_index().and_then(|i| i.viewer_login) {
            if !login.is_empty() {
                return Some(login);
            }
        }
        let ctx = self.ctx().ok()?;
        self.viewer(&ctx).ok().map(|v| user_token(&v))
    }

    fn is_native_id(&self, id: &str) -> bool {
        // The team key from the resolved rules (cached in `linear.json`), else
        // the configured team when it is itself the key.
        let key = self
            .ctx()
            .map(|ctx| ctx.board.team_key)
            .unwrap_or_else(|_| self.conn.team.trim().to_string());
        is_team_number_id(id, &key)
    }

    fn claim(&self, id: &str) -> Result<Vec<String>> {
        let ctx = self.ctx()?;
        let issue = self.require(&ctx, id)?;
        let viewer = self.viewer(&ctx)?;
        let after = self.update(&ctx, &issue.id, json!({ "assigneeId": viewer.id }))?;
        let row = self.single_row(&ctx, after);
        Ok(self.publish(&row)?.tracker_assignees)
    }

    fn move_status(&self, id: &str, to: &Column, _reason: &str) -> Result<Option<StatusMove>> {
        let ctx = self.ctx()?;
        self.move_inner(&ctx, id, to)
    }

    fn set_priority(&self, id: &str, pos: PrioMove) -> Result<()> {
        let ctx = self.ctx()?;
        let issue = self.require(&ctx, id)?;
        let col = column_for_state(&issue.state, ctx.catalog.as_ref());
        let mut order = self.column_order(&ctx, &col)?;
        let idx = match order.iter().position(|o| o.1 == issue.id) {
            Some(i) => i,
            // A list that lags a just-created issue: splice it in by sortOrder.
            None => {
                let at = order.partition_point(|o| o.2 < issue.sort_order);
                order.insert(at, (id.to_string(), issue.id.clone(), issue.sort_order));
                at
            }
        };
        let last = order.len().saturating_sub(1);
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
        let moved = order.remove(idx);
        let sort = Self::sort_for_position(&order, Some(dest));
        let before = dest.checked_sub(1).map(|i| order[i].2);
        let after = order.get(dest).map(|o| o.2);
        if strictly_between(sort, before, after) {
            let updated = self.update(&ctx, &moved.1, json!({ "sortOrder": sort }))?;
            let row = self.single_row(&ctx, updated);
            self.publish(&row)?;
            return Ok(());
        }
        // Neighbours too close for a midpoint: respace the whole column.
        order.insert(dest, moved);
        for (i, (_, uuid, current)) in order.iter().enumerate() {
            let want = (i as f64 + 1.0) * 1000.0;
            if *current != want {
                self.update(&ctx, uuid, json!({ "sortOrder": want }))?;
            }
        }
        Ok(())
    }

    fn set_fields(&self, id: &str, fields: IssueFields) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        // Workspace routing is local state, never written to Linear.
        if let Some(assigned_to) = &fields.assigned_to {
            crate::set_task_assignment(&self.project, id, assigned_to.as_deref())?;
        }
        let IssueFields {
            branch,
            depends_on,
            prefers_machine,
            assigned_to: _,
            title,
            workflow,
            body,
            pr,
            zen,
            launch,
            params,
        } = fields;
        if branch.is_none()
            && depends_on.is_none()
            && prefers_machine.is_none()
            && title.is_none()
            && workflow.is_none()
            && body.is_none()
            && pr.is_none()
            && zen.is_none()
            && launch.is_none()
            && params.is_empty()
        {
            return self.publish_assignment_overlay(id);
        }
        let ctx = self.ctx()?;
        let mut issue = self.require(&ctx, id)?;
        let mut meta = self.meta_for_write(&issue, id)?;
        let before = meta.clone();
        if let Some(v) = branch {
            meta.branch = v;
        }
        if let Some(v) = depends_on {
            meta.depends_on = v;
        }
        if let Some(v) = prefers_machine {
            meta.prefers_machine = v;
        }
        let sets_workflow = workflow.is_some();
        if let Some(v) = workflow {
            meta.workflow = v;
        }
        if let Some(v) = pr {
            meta.pr = v;
        }
        if let Some(v) = zen {
            meta.zen = v;
        }
        if let Some(v) = launch {
            meta.launch = v;
        }
        crate::issue_store::apply_param_edits(&mut meta.params, params);
        // A Linear-authored issue has no attachment yet: its first write
        // records the id it is known by.
        let meta_changed = meta != before || issue.shelbi_attachment().is_none() && meta != LinearMeta::default();

        // From here on the issue has Shelbi metadata, so it is on its own
        // workflow: record the one a board rule put it on.
        if meta_changed && !sets_workflow && meta.workflow.is_none() {
            meta.workflow = self.rule_workflow(&ctx, &issue, id);
        }

        let mut input = serde_json::Map::new();
        if let Some(t) = title.filter(|t| *t != issue.title) {
            input.insert("title".into(), json!(t));
        }
        if let Some(b) = body.filter(|b| Some(b) != issue.description.as_ref()) {
            input.insert("description".into(), json!(b));
        }
        if input.is_empty() && !meta_changed {
            return Ok(());
        }
        if !input.is_empty() {
            let atts = issue.attachments.take();
            issue = self.update(&ctx, &issue.id.clone(), Value::Object(input))?;
            if issue.attachments.is_none() {
                issue.attachments = atts;
            }
        }
        if meta_changed {
            self.write_meta(&ctx, &mut issue, id, &meta)?;
            // The next board pass may evaluate the facts it has for the issue
            // rather than read it again.
            if let Some(facts) = lock(facts_cache()).get_mut(&(ctx.board.team_id.clone(), id.to_string())) {
                facts.native = false;
            }
        }
        let row = self.single_row(&ctx, issue);
        self.publish(&row)?;
        Ok(())
    }

    fn cancel(&self, id: &str, reason: &str) -> Result<Option<StatusMove>> {
        self.move_status_and_unassign(id, &Column::canceled(), reason)
    }

    fn move_status_and_unassign(
        &self,
        id: &str,
        to: &Column,
        reason: &str,
    ) -> Result<Option<StatusMove>> {
        let mv = self.move_status(id, to, reason)?;
        crate::set_task_assignment(&self.project, id, None)?;
        Ok(mv)
    }

    fn delete(&self, id: &str) -> Result<()> {
        // The nearest durable effect that loses nothing: cancel it (the same
        // choice the GitHub backend makes). Idempotent.
        let ctx = self.ctx()?;
        if let Some(issue) = self.get_raw(&ctx, id)? {
            if !is_closed_state(&issue.state) {
                self.move_inner(&ctx, id, &Column::canceled())?;
            }
        }
        crate::set_task_assignment(&self.project, id, None)?;
        Ok(())
    }

    fn renumber(&self, _status: &Column) -> Result<()> {
        // A card's priority is its rank by Linear `sortOrder`, contiguous by
        // construction: nothing to repair.
        Ok(())
    }

    fn park_review(&self, id: &str) -> Result<Option<String>> {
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
        // Feedback first, then the move: a failure between them leaves the
        // feedback recorded rather than a moved card with no context.
        let ctx = self.ctx()?;
        let issue = self.require(&ctx, id)?;
        let prose = issue.description.clone().unwrap_or_default();
        let feedback = crate::format_review_feedback_section(reason, date);
        self.update(&ctx, &issue.id, json!({ "description": format!("{prose}{feedback}") }))?;
        self.move_status_and_unassign(id, ready, "user:review-reject")
    }

    fn poll_changes(&self, since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)> {
        let ctx = self.ctx()?;
        let Some(visible) = ctx.visible() else {
            return Ok((Vec::new(), *since));
        };
        let Some(w) = since.watermark() else {
            // First poll: just the high-water mark.
            let q = IssueQuery::new(Value::Object(visible.clone())).order(IssueOrder::UpdatedAt);
            let newest = ctx.client.issues_page(&q, 1, None)?.nodes;
            let high = newest.first().map(|i| i.updated_at).unwrap_or_else(Utc::now);
            return Ok((Vec::new(), Cursor::at(high)));
        };
        let filter = with(visible, json!({ "updatedAt": { "gt": w.to_rfc3339() } }));
        let touched = ctx
            .client
            .issues(&IssueQuery::new(filter).order(IssueOrder::UpdatedAt))?;
        let mut changes = Vec::new();
        let mut high = w;
        for issue in touched {
            if issue.updated_at <= w {
                continue;
            }
            high = high.max(issue.updated_at);
            let uuid = issue.id.clone();
            let row = self.single_row(&ctx, issue);
            let issue_id = row.tf.task.id.clone();
            changes.push(IssueChange::Upserted(Box::new(row.tf)));
            // A new comment bumps its issue's updatedAt, so comments can only
            // be new on an issue in this set.
            for c in ctx.client.issue_comments(&uuid, Some(w))? {
                if c.created_at > w {
                    high = high.max(c.created_at);
                    changes.push(IssueChange::CommentAdded {
                        issue_id: issue_id.clone(),
                        comment: to_comment(c),
                    });
                }
            }
        }
        Ok((changes, Cursor::at(high)))
    }

    fn list_comments(&self, id: &str) -> Result<Vec<IssueComment>> {
        let ctx = self.ctx()?;
        let Some(issue) = self.get_raw(&ctx, id)? else {
            return Ok(Vec::new());
        };
        Ok(ctx
            .client
            .issue_comments(&issue.id, None)?
            .into_iter()
            .map(to_comment)
            .collect())
    }

    fn add_comment(&self, id: &str, body: &str) -> Result<IssueComment> {
        let ctx = self.ctx()?;
        let issue = self.require(&ctx, id)?;
        // A client-chosen id settles an unknown outcome with one read; the
        // hidden marker is the convention every Shelbi-posted comment carries
        // (stripped on read).
        let comment_id = new_uuid();
        let posted = format!("{body}\n\n{}", crate::github_store::comment_marker());
        let input = json!({ "id": comment_id, "issueId": issue.id, "body": posted });
        match ctx.client.create_comment(input) {
            Ok(c) => Ok(to_comment(c)),
            Err(e) if may_have_applied(&e) => {
                let landed = ctx
                    .client
                    .issue_comments(&issue.id, None)
                    .ok()
                    .and_then(|cs| cs.into_iter().find(|c| c.id == comment_id));
                match landed {
                    Some(c) => Ok(to_comment(c)),
                    None if !is_ambiguous(&e) => Err(e.into()),
                    None => Err(Error::UnknownWriteOutcome(format!(
                        "commenting on issue `{id}` in Linear: the request reached Linear but no \
                         usable response came back ({e}), so the comment may or may not have \
                         been posted; it was not retried to avoid a duplicate. Check {} before \
                         retrying.",
                        issue.url
                    ))),
                }
            }
            Err(e) => Err(e.into()),
        }
    }
}

// --- helpers ------------------------------------------------------------------

/// Rank rows within their status by `sortOrder` (then number), setting each
/// card's `priority` to its 0-based rank.
fn rank(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        a.tf.task
            .column
            .as_str()
            .cmp(b.tf.task.column.as_str())
            .then(a.sort.total_cmp(&b.sort))
            .then(a.number.cmp(&b.number))
    });
    let mut current: Option<Column> = None;
    let mut n = 0u32;
    for row in rows.iter_mut() {
        if current.as_ref() != Some(&row.tf.task.column) {
            current = Some(row.tf.task.column.clone());
            n = 0;
        }
        row.tf.task.priority = n;
        n += 1;
    }
}

/// The board (canonical order, overlay folded) and its id→number pairs.
fn finish(mut rows: Vec<Row>, assignments: &BTreeMap<String, String>) -> (Vec<IssueFile>, Vec<(String, i64)>) {
    rows.sort_by(|a, b| {
        let (a, b) = (&a.tf.task, &b.tf.task);
        a.column
            .board_order()
            .cmp(&b.column.board_order())
            .then(a.column.as_str().cmp(b.column.as_str()))
            .then(a.priority.cmp(&b.priority))
            .then(a.id.cmp(&b.id))
    });
    let numbers = rows
        .iter()
        .filter(|r| r.number > 0)
        .map(|r| (r.tf.task.id.clone(), r.number))
        .collect();
    let board = rows.into_iter().map(|r| fold(r.tf, assignments)).collect();
    (board, numbers)
}

/// Whether `id` is `<team_key>-<number>`, ignoring case: the id Linear's
/// fallback gives an issue with no Shelbi metadata (its lowercased identifier).
fn is_team_number_id(id: &str, team_key: &str) -> bool {
    let key = team_key.trim();
    if key.is_empty() || id.len() <= key.len() + 1 {
        return false;
    }
    let (Some(head), Some(rest)) = (id.get(..key.len()), id.get(key.len()..)) else {
        return false;
    };
    head.eq_ignore_ascii_case(key)
        && rest
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The home of an issue read from Linear: its identifier (`ENG-123`) and page.
fn linear_home(issue: &LinearIssue) -> crate::IssueHome {
    let present = |s: &str| (!s.is_empty()).then(|| s.to_string());
    crate::IssueHome::Tracker {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        identifier: present(&issue.identifier),
        url: present(&issue.url),
        rank: Some(issue.sort_order),
    }
}

fn fold(mut tf: IssueFile, assignments: &BTreeMap<String, String>) -> IssueFile {
    tf.task.assigned_to = assignments.get(&tf.task.id).cloned();
    tf
}

fn to_comment(c: crate::linear_client::LinearComment) -> IssueComment {
    IssueComment {
        id: c.id,
        author: c.user.as_ref().map(user_token),
        created_at: c.created_at,
        body: crate::github_store::strip_comment_marker(&c.body),
    }
}

/// A write error after which the write may nonetheless have landed: worth
/// one read to settle. (Auth, a rate limit, a connect failure, or a request
/// Linear rejected as invalid before running it never applied.)
fn may_have_applied(e: &LinearError) -> bool {
    !matches!(
        e,
        LinearError::Local(_)
            | LinearError::Unauthenticated { .. }
            | LinearError::Forbidden { .. }
            | LinearError::RateLimited { .. }
            | LinearError::Transport(TransportFailure::Connect(_))
            | LinearError::Resolve { .. }
    )
}

/// A write error that says nothing about whether the write applied.
fn is_ambiguous(e: &LinearError) -> bool {
    matches!(
        e,
        LinearError::Server { .. }
            | LinearError::Transport(TransportFailure::Timeout(_))
            | LinearError::Transport(TransportFailure::Other(_))
            | LinearError::Decode { .. }
    )
}

// --- process caches -----------------------------------------------------------

type TeamId = String;
type StatesCache = Mutex<HashMap<TeamId, (Instant, Vec<LinearState>)>>;
type IdCache<T> = Mutex<HashMap<(TeamId, String), T>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn states_cache() -> &'static StatesCache {
    static C: OnceLock<StatesCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn viewer_cache() -> &'static Mutex<HashMap<String, LinearUser>> {
    static C: OnceLock<Mutex<HashMap<String, LinearUser>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn number_cache() -> &'static IdCache<i64> {
    static C: OnceLock<IdCache<i64>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn sort_cache() -> &'static IdCache<f64> {
    static C: OnceLock<IdCache<f64>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// What the board rules evaluated for each issue this process last put on a
/// board, so a warm tick evaluates the untouched cards again with no read.
fn facts_cache() -> &'static IdCache<shelbi_core::matching::IssueFacts> {
    static C: OnceLock<IdCache<shelbi_core::matching::IssueFacts>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The rules (fingerprint, and resolution when there are rules) each
/// project's last board was read under in this process.
type RulesMemo = Mutex<HashMap<String, (String, Option<shelbi_core::matching::Resolution>)>>;

fn rules_memo() -> &'static RulesMemo {
    static C: OnceLock<RulesMemo> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The ids on each project's last board read in this process.
type BoardMemo = Mutex<HashMap<String, std::collections::BTreeSet<String>>>;

fn board_memo() -> &'static BoardMemo {
    static C: OnceLock<BoardMemo> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Search cursors per (board identity, query): the cursor after each page.
type SearchCursors = Mutex<HashMap<(String, String), Vec<Option<String>>>>;

fn search_cursor_cache() -> &'static SearchCursors {
    static C: OnceLock<SearchCursors> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Keep a query's cursors, bounding the cache (a long-lived TUI types many
/// queries; an evicted one just walks again).
fn remember_search_cursors(key: (String, String), cursors: Vec<Option<String>>) {
    let mut cache = lock(search_cursor_cache());
    if cache.len() >= 64 && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(key, cursors);
}

/// Empty the process caches (a test builds a fresh store per scenario, and
/// the caches outlive it).
#[cfg(any(test, feature = "test-support"))]
pub fn clear_linear_caches_for_test() {
    lock(states_cache()).clear();
    lock(viewer_cache()).clear();
    lock(number_cache()).clear();
    lock(sort_cache()).clear();
    lock(facts_cache()).clear();
    lock(rules_memo()).clear();
    lock(board_memo()).clear();
    lock(search_cursor_cache()).clear();
}
