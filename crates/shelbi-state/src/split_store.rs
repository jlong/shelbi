//! One board from two stores (plan `Plans/tracker-per-workflow.md` §2, D6).
//!
//! When a project has a tracker, some of its issues live there and some stay
//! on Shelbi's own board (`tasks/<id>.md`, the [`FileSystemStore`]): a
//! workflow's `tracked` setting picks where a new issue goes, and `issue add
//! --local` / `--tracked` override it. [`SplitStore`] holds both halves behind
//! the one [`IssueStore`] every caller already takes, and routes each call:
//!
//! | Call | Routing |
//! |---|---|
//! | `list*`, `closed_page` | the union; freshness is the tracker half's |
//! | `get`, `fetch_many*` | local first (a file-exists check), then the tracker |
//! | `add` | `NewIssue::tracked`, else the workflow's `tracked` |
//! | per-issue writes and comments | the issue's home |
//! | `set_priority`, `renumber` | the merged column (D7, below) |
//! | `poll_changes` | both halves, one watermark each |
//! | `viewer_login`, `is_native_id` | the tracker's |
//!
//! **One order per column (D7).** Dispatch takes the top of a column, so a
//! local card must be rankable above a tracker one. A tracker issue keeps the
//! tracker's order value (Linear's `sortOrder`, GitHub's stored `priority`); a
//! local issue in a tracker project stores `rank:` in its frontmatter, in the
//! same space, between the tracker cards it sits between. Sorting a column's
//! union by that value is its one order, and every merged read restamps
//! `priority` 0..N in that order, so a caller that sorts by `priority` sees it.
//! Moving a tracker card writes the tracker's own order and then re-anchors
//! the local cards between the same neighbours, so a GitHub renumber (which
//! rewrites the whole column to 0..N) doesn't move them. A write computes that
//! order from a live read of the tracker, not the process cache: a rank
//! placed around a card the cache doesn't have yet stays wrong once it shows.
//!
//! **One id namespace (D8).** An id lives in at most one half. If both hold
//! one (only possible through edits made outside Shelbi), the local issue wins
//! and the tracker copy is left off the board; `shelbi doctor` names both
//! ([`id_collisions`]).
//!
//! **A tracker issue made local stays behind, hidden.** Making a tracker
//! issue local cancels it in the tracker and stamps `moved: local` into its
//! Shelbi metadata (`Plans/tracker-per-workflow.md` U1, [`crate::issue_move`]).
//! Such a copy ([`moved_away`]) is never on the board: every read here drops
//! it, whether or not the local issue is still there.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use shelbi_core::{Column, Error, Issue, Result};

use crate::issue_store::{
    is_terminal_column, BoardRead, BoardState, ClosedPage, Cursor, FileSystemStore, IssueChange,
    IssueComment, IssueFields, IssueStore, NewIssue, PrioMove, StatusMove,
};
use crate::{IssueFile, IssueHome};

/// A tracker project's issue store: the tracker (behind the process cache)
/// plus the local board, as one. See the module docs.
pub struct SplitStore {
    project: String,
    tracker: Box<dyn IssueStore>,
    local: FileSystemStore,
}

impl SplitStore {
    /// `tracker` with `project`'s local board beside it.
    pub fn new(project: impl Into<String>, tracker: Box<dyn IssueStore>) -> Self {
        let project = project.into();
        Self {
            local: FileSystemStore::local_half(project.clone()),
            project,
            tracker,
        }
    }

    /// The tracker half.
    pub fn tracker(&self) -> &dyn IssueStore {
        self.tracker.as_ref()
    }

    /// The local half.
    pub fn local(&self) -> &FileSystemStore {
        &self.local
    }

    /// Whether `id` lives on the local board. A malformed id lives nowhere
    /// local, so it is the tracker's to answer for.
    fn is_local(&self, id: &str) -> bool {
        issue_is_local(&self.project, id)
    }

    /// The half `id` lives in.
    fn home(&self, id: &str) -> &dyn IssueStore {
        if self.is_local(id) {
            &self.local
        } else {
            self.tracker.as_ref()
        }
    }

    /// The tracker's cards in `status`, read live. When the tracker can't be
    /// read, its last known ones, so a local card can still be ordered offline.
    fn tracker_column(&self, status: &Column) -> Result<Vec<IssueFile>> {
        if is_terminal_column(status) {
            return self.tracker.list_in_status(status);
        }
        match self.tracker.list_open_live() {
            Ok(board) => Ok(board.into_iter().filter(|tf| tf.task.column == *status).collect()),
            Err(e) => {
                tracing::warn!(project = %self.project, error = %e, "ordering by the last known tracker board");
                self.tracker.list_in_status(status)
            }
        }
    }

    /// `id`'s place in its merged column, from a live read.
    pub(crate) fn position_in_column(&self, id: &str, status: &Column) -> Result<Option<usize>> {
        Ok(self.column_cards(status)?.iter().position(|c| c.tf.task.id == id))
    }

    /// One column, both halves, in merged order (priorities not restamped:
    /// each card keeps the value its order is computed from), for a write to
    /// compute from.
    fn column_cards(&self, status: &Column) -> Result<Vec<Card>> {
        let local = self.local.list_in_status(status)?;
        let tracker = self.tracker_column(status)?;
        let local_ids: HashSet<String> = local.iter().map(|tf| tf.task.id.clone()).collect();
        let mut cards: Vec<Card> = local.into_iter().map(Card::local).collect();
        cards.extend(
            tracker
                .into_iter()
                .filter(|tf| !local_ids.contains(&tf.task.id) && !moved_away(tf))
                .map(Card::tracker),
        );
        cards.sort_by(|a, b| cmp_cards(&a.tf, &b.tf));
        Ok(cards)
    }

    /// The tracker's first page of history with every local terminal issue on
    /// it: those are a local read, so they need no paging.
    fn with_local_history(&self, mut page: ClosedPage) -> Result<ClosedPage> {
        let local = self
            .local
            .list()?
            .into_iter()
            .filter(|tf| is_terminal_column(&tf.task.column))
            .collect();
        page.issues = merge_history(local, std::mem::take(&mut page.issues));
        Ok(page)
    }

    /// Re-read the tracker cards' order values after a tracker reorder. A
    /// tracker whose issues carry their own order value (Linear's `sortOrder`)
    /// is read again, since a reorder may have respaced several cards. One
    /// that orders by `priority` alone (GitHub) leaves the column at 0..N in
    /// its new order after every reorder and renumber, so those are the keys.
    fn refresh_tracker_keys(&self, cards: &mut [Card]) -> Result<()> {
        let tracked: Vec<String> = cards
            .iter()
            .filter(|c| c.key.is_some())
            .map(|c| c.tf.task.id.clone())
            .collect();
        if cards.iter().any(|c| c.key.is_some() && c.tf.home.rank().is_some()) {
            let ids: Vec<&str> = tracked.iter().map(String::as_str).collect();
            let fresh: HashMap<String, f64> = self
                .tracker
                .fetch_many(&ids)?
                .iter()
                .map(|tf| (tf.task.id.clone(), tracker_key(tf)))
                .collect();
            for c in cards.iter_mut().filter(|c| c.key.is_some()) {
                if let Some(k) = fresh.get(&c.tf.task.id) {
                    c.key = Some(*k);
                }
            }
        } else {
            for (n, c) in cards.iter_mut().filter(|c| c.key.is_some()).enumerate() {
                c.key = Some(n as f64);
            }
        }
        Ok(())
    }

    /// Give every local card in `cards` (one column, in the order it should
    /// have) a rank between its tracker neighbours, writing only the ranks that
    /// don't already fit.
    fn anchor_local_ranks(&self, cards: &[Card]) -> Result<()> {
        let mut i = 0;
        while i < cards.len() {
            if cards[i].key.is_some() {
                i += 1;
                continue;
            }
            let start = i;
            while i < cards.len() && cards[i].key.is_none() {
                i += 1;
            }
            let lo = start.checked_sub(1).and_then(|j| cards[j].key);
            let hi = cards.get(i).and_then(|c| c.key);
            let run: Vec<Option<f64>> = cards[start..i].iter().map(|c| c.tf.task.rank()).collect();
            for (card, rank) in cards[start..i].iter().zip(plan_ranks(lo, hi, &run)) {
                if card.tf.task.rank() != Some(rank) {
                    crate::set_task_rank(&self.project, &card.tf.task.id, Some(rank))?;
                }
            }
        }
        Ok(())
    }

    /// After a local issue moved into `status`, put it at the end of the
    /// merged column, as a move onto any board does.
    fn place_local_at_end(&self, id: &str, status: &Column) -> Result<()> {
        if is_terminal_column(status) {
            return Ok(());
        }
        let mut cards = self.column_cards(status)?;
        let Some(at) = cards.iter().position(|c| c.tf.task.id == id) else {
            return Ok(());
        };
        let card = cards.remove(at);
        let plain = !cards.iter().any(|c| c.key.is_some() || c.tf.task.rank().is_some());
        if plain {
            // A column of unranked local cards orders by `priority`, which the
            // move already set to the end: drop a rank carried from elsewhere.
            if card.tf.task.rank().is_some() {
                crate::set_task_rank(&self.project, id, None)?;
            }
            return Ok(());
        }
        cards.push(card);
        self.anchor_local_ranks(&cards)
    }

    /// [`place_local_at_end`](Self::place_local_at_end) after a local move,
    /// best-effort: the move itself has landed.
    fn after_local_move(&self, id: &str, mv: &Option<StatusMove>) {
        if let Some(mv) = mv {
            if let Err(e) = self.place_local_at_end(id, &mv.to) {
                tracing::warn!(project = %self.project, id, error = %e, "could not rank a moved local issue");
            }
        }
    }

    /// Check `task`'s dependencies against both halves (D9): every one must
    /// exist in one of them, and none may close a cycle.
    fn check_depends_on(&self, task: &Issue) -> Result<()> {
        if task.depends_on.is_empty() {
            return Ok(());
        }
        let mut known = self.list_open()?;
        let have: HashSet<String> = known.iter().map(|tf| tf.task.id.clone()).collect();
        for dep in &task.depends_on {
            if dep != &task.id && !have.contains(dep) {
                if let Some(tf) = self.get(dep)? {
                    known.push(tf);
                }
            }
        }
        crate::validate_depends_on(task, &known)
    }

    fn add_tracked(&self, mut spec: NewIssue) -> Result<crate::Added> {
        if self.is_local(&spec.id) {
            return Err(Error::Other(format!(
                "issue id `{}` already exists on Shelbi's board",
                spec.id
            )));
        }
        // A position in a column that holds local cards is a merged position:
        // create at the end, then reorder through the merged column.
        let position = match spec.priority {
            Some(_) if self.column_has_local(&spec.column)? => spec.priority.take(),
            _ => None,
        };
        let out = self.tracker.add_with_assignees(spec)?;
        if let Some(p) = position {
            self.set_priority(&out.issue.id, PrioMove::Set(p))?;
        }
        Ok(out)
    }

    fn add_local(&self, mut spec: NewIssue) -> Result<crate::Added> {
        if self.tracker.get(&spec.id)?.is_some() {
            return Err(Error::Other(format!(
                "issue id `{}` already exists in the issue tracker",
                spec.id
            )));
        }
        if is_terminal_column(&spec.column) {
            // History has no order to join.
            return Ok(crate::Added::plain(self.local.add(spec)?));
        }
        let mut cards = self.column_cards(&spec.column)?;
        if !cards.iter().any(|c| c.key.is_some() || c.tf.task.rank().is_some()) {
            // Nothing in the column is ranked: a plain local add, as on a
            // project with no tracker.
            return Ok(crate::Added::plain(self.local.add(spec)?));
        }
        let at = spec.priority.take().map_or(cards.len(), |p| (p as usize).min(cards.len()));
        let mut issue = self.local.add(spec)?;
        if let Some(tf) = self.local.get(&issue.id)? {
            cards.insert(at, Card::local(tf));
            self.anchor_local_ranks(&cards)?;
        }
        if let Some(tf) = self.local.get(&issue.id)? {
            issue = tf.task;
        }
        Ok(crate::Added::plain(issue))
    }

    fn column_has_local(&self, status: &Column) -> Result<bool> {
        Ok(!self.local.list_in_status(status)?.is_empty())
    }
}

/// One card of a merged column: the issue and, for a tracker issue, the
/// tracker's order value (`None` marks a local card, ordered by its rank).
struct Card {
    tf: IssueFile,
    key: Option<f64>,
}

impl Card {
    fn local(tf: IssueFile) -> Self {
        Card { tf, key: None }
    }

    fn tracker(tf: IssueFile) -> Self {
        Card {
            key: Some(tracker_key(&tf)),
            tf,
        }
    }
}

/// A tracker issue's place in its column: its own order value when the
/// tracker has one apart from `priority` (Linear), else `priority` (GitHub).
fn tracker_key(tf: &IssueFile) -> f64 {
    tf.home.rank().unwrap_or(tf.task.priority as f64)
}

/// A card's sort key within its column: tracker issues by their order value,
/// local issues by their rank, and a local issue never ranked (one from before
/// the project had a tracker) after every ranked card, in its local order.
fn order_key(tf: &IssueFile) -> (u8, f64) {
    if tf.home.is_local() {
        match tf.task.rank() {
            Some(r) => (0, r),
            None => (1, tf.task.priority as f64),
        }
    } else {
        (0, tracker_key(tf))
    }
}

/// Merged order within one column; a tie puts the tracker card first, then
/// orders by id.
fn cmp_cards(a: &IssueFile, b: &IssueFile) -> Ordering {
    let (ga, ka) = order_key(a);
    let (gb, kb) = order_key(b);
    ga.cmp(&gb)
        .then(ka.total_cmp(&kb))
        .then(a.home.is_local().cmp(&b.home.is_local()))
        .then(a.task.id.cmp(&b.task.id))
}

/// The union of a local and a tracker read of the same board, in canonical
/// board order (column, then the merged order), with each card's `priority`
/// restamped to its 0-based place in its merged column. An id both halves hold
/// is the local issue's (D8).
pub fn merge_halves(local: Vec<IssueFile>, tracker: Vec<IssueFile>) -> Vec<IssueFile> {
    let local_ids: HashSet<String> = local.iter().map(|tf| tf.task.id.clone()).collect();
    let mut all = local;
    all.extend(tracker.into_iter().filter(|tf| !local_ids.contains(&tf.task.id) && !moved_away(tf)));
    all.sort_by(|a, b| {
        a.task
            .column
            .board_order()
            .cmp(&b.task.column.board_order())
            .then(a.task.column.as_str().cmp(b.task.column.as_str()))
            .then(cmp_cards(a, b))
    });
    let mut current: Option<Column> = None;
    let mut n = 0u32;
    for tf in all.iter_mut() {
        if current.as_ref() != Some(&tf.task.column) {
            current = Some(tf.task.column.clone());
            n = 0;
        }
        tf.task.priority = n;
        n += 1;
    }
    all
}

/// The union of two reads of terminal history, newest-updated first (the
/// order the done column and its pages use). The local issue wins an id.
fn merge_history(local: Vec<IssueFile>, tracker: Vec<IssueFile>) -> Vec<IssueFile> {
    let local_ids: HashSet<String> = local.iter().map(|tf| tf.task.id.clone()).collect();
    let mut all = local;
    all.extend(tracker.into_iter().filter(|tf| !local_ids.contains(&tf.task.id) && !moved_away(tf)));
    all.sort_by(|a, b| b.task.updated_at.cmp(&a.task.updated_at).then(a.task.id.cmp(&b.task.id)));
    all
}

/// The ranks for a run of local cards that sits between tracker cards keyed
/// `lo` and `hi` (`None`: the column's edge). Ranks already strictly
/// increasing inside the bounds are kept (greedily, in order); the others are
/// spread evenly between the kept ones, so a single moved card costs a single
/// write.
fn plan_ranks(lo: Option<f64>, hi: Option<f64>, run: &[Option<f64>]) -> Vec<f64> {
    let mut kept: Vec<Option<f64>> = Vec::with_capacity(run.len());
    let mut last = lo;
    for rank in run {
        match *rank {
            Some(r)
                if last.is_none_or(|l| r > l) && hi.is_none_or(|h| r < h) && r.is_finite() =>
            {
                kept.push(Some(r));
                last = Some(r);
            }
            _ => kept.push(None),
        }
    }
    let mut out = vec![0.0; run.len()];
    let mut j = 0;
    while j < kept.len() {
        if let Some(r) = kept[j] {
            out[j] = r;
            j += 1;
            continue;
        }
        let start = j;
        while j < kept.len() && kept[j].is_none() {
            j += 1;
        }
        let a = if start == 0 { lo } else { kept[start - 1] };
        let b = if j < kept.len() { kept[j] } else { hi };
        for (k, v) in spread(a, b, j - start).into_iter().enumerate() {
            out[start + k] = v;
        }
    }
    out
}

/// `n` values evenly between `lo` and `hi`, exclusive; one apart past an open
/// edge.
fn spread(lo: Option<f64>, hi: Option<f64>, n: usize) -> Vec<f64> {
    let total = n as f64;
    (0..n)
        .map(|k| {
            let k = k as f64;
            match (lo, hi) {
                (Some(a), Some(b)) => a + (k + 1.0) * (b - a) / (total + 1.0),
                (Some(a), None) => a + k + 1.0,
                (None, Some(b)) => b - (total - k),
                (None, None) => k,
            }
        })
        .collect()
}

/// Whether `tf` is a tracker issue that was made local (`moved: local` in its
/// Shelbi metadata): canceled in the tracker, and kept off Shelbi's board.
pub fn moved_away(tf: &IssueFile) -> bool {
    !tf.home.is_local() && tf.task.param_str(shelbi_core::ISSUE_MOVED_KEY) == Some(shelbi_core::ISSUE_MOVED_LOCAL)
}

/// Whether issue `id` lives on `project`'s local board (its `tasks/<id>.md`
/// exists): the routing fact a [`SplitStore`] reads an issue's home from, for a
/// caller that has the id but not the issue. A malformed id lives nowhere
/// local.
pub fn issue_is_local(project: &str, id: &str) -> bool {
    crate::task_path(project, id).is_ok_and(|p| p.exists())
}

/// Whether `project`'s new issue on `workflow` (its default workflow when
/// `None`) goes in the tracker: the workflow's `tracked` setting (D10). Always
/// `false` for a project with no tracker; `true` when the workflow can't be
/// read (the setting's default).
pub fn new_issue_tracked(project: &str, workflow: Option<&str>) -> bool {
    let Ok(p) = crate::load_project(project) else {
        return true;
    };
    if !p.issue_tracker.backend.is_remote() {
        return false;
    }
    let name = workflow.unwrap_or_else(|| p.default_workflow_name());
    crate::load_workflow(project, name).map_or(true, |w| w.tracked)
}

/// Whether an issue matches the board's text search: every whitespace-
/// separated word of `query` appears, ignoring case, in its title, id or
/// branch (words may match different fields). A blank query matches every
/// issue. The board's local filter and the local half of a tracker search.
pub fn issue_matches_search(title: &str, id: &str, branch: Option<&str>, query: &str) -> bool {
    let haystack = format!("{title}\n{id}\n{}", branch.unwrap_or_default()).to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

/// `project`'s local issues matching `query`, open ones first in board order,
/// then history newest first: the local half of a tracker project's search.
pub fn search_local_issues(project: &str, query: &str) -> Result<Vec<IssueFile>> {
    let (mut open, closed): (Vec<IssueFile>, Vec<IssueFile>) = crate::list_tasks(project)?
        .into_iter()
        .filter(|tf| {
            issue_matches_search(&tf.task.title, &tf.task.id, tf.task.branch.as_deref(), query)
        })
        .partition(|tf| !is_terminal_column(&tf.task.column));
    open.extend(merge_history(closed, Vec::new()));
    Ok(open)
}

/// Ids that both halves of `project` hold: each local id that `tracker_board`
/// (the tracker's published board) also has, with the tracker copy's home.
/// The board shows the local issue (D8); `shelbi doctor` names both.
pub fn id_collisions(project: &str, tracker_board: &[IssueFile]) -> Result<Vec<(String, IssueHome)>> {
    let local: HashSet<String> = crate::list_tasks(project)?
        .into_iter()
        .map(|tf| tf.task.id)
        .collect();
    let mut out: Vec<(String, IssueHome)> = tracker_board
        .iter()
        .filter(|tf| !tf.home.is_local() && !moved_away(tf) && local.contains(&tf.task.id))
        .map(|tf| (tf.task.id.clone(), tf.home.clone()))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// The warning for a tracker issue whose parent (its `task` param) lives on
/// Shelbi's board only (plan D9): teammates on the tracker see a reference
/// they can't open. `None` for a local issue, an issue with no parent, or a
/// parent in the tracker.
pub fn local_parent_warning(project: &str, tf: &IssueFile) -> Option<String> {
    let backend = tf.home.backend()?;
    let parent = tf.task.param_str("task")?;
    if !crate::task_path(project, parent).is_ok_and(|p| p.exists()) {
        return None;
    }
    let tracker = match backend {
        shelbi_core::IssueTrackerBackend::Github => "GitHub",
        shelbi_core::IssueTrackerBackend::Linear => "Linear",
        shelbi_core::IssueTrackerBackend::Jira => "Jira",
        shelbi_core::IssueTrackerBackend::FileSystem => return None,
    };
    Some(format!(
        "warning: the parent {parent} is local; teammates on {tracker} will see a dependency \
         they can't open"
    ))
}

/// `project`'s open local issues: the local half of a tracker project's board.
pub(crate) fn local_open(project: &str) -> Result<Vec<IssueFile>> {
    Ok(crate::list_tasks(project)?
        .into_iter()
        .filter(|tf| !is_terminal_column(&tf.task.column))
        .collect())
}

impl IssueStore for SplitStore {
    fn list(&self) -> Result<Vec<IssueFile>> {
        Ok(merge_halves(self.local.list()?, self.tracker.list()?))
    }

    fn list_open(&self) -> Result<Vec<IssueFile>> {
        // Open only on both sides: the terminal lanes come from
        // `closed_page`, so a local done card here would show twice.
        Ok(merge_halves(local_open(&self.project)?, self.tracker.list_open()?))
    }

    fn list_open_live(&self) -> Result<Vec<IssueFile>> {
        Ok(merge_halves(local_open(&self.project)?, self.tracker.list_open_live()?))
    }

    fn list_closed(&self) -> Result<Vec<IssueFile>> {
        let local = self
            .local
            .list()?
            .into_iter()
            .filter(|tf| is_terminal_column(&tf.task.column))
            .collect();
        Ok(merge_history(local, self.tracker.list_closed()?))
    }

    fn closed_page(&self, after: Option<&str>) -> Result<ClosedPage> {
        let page = self.tracker.closed_page(after)?;
        // A later page is the tracker's history alone.
        if after.is_some() {
            return Ok(page);
        }
        self.with_local_history(page)
    }

    fn board_history(&self, retry: bool) -> Result<ClosedPage> {
        self.with_local_history(self.tracker.board_history(retry)?)
    }

    fn list_state(&self) -> Result<BoardState> {
        // Freshness is the tracker half's: the local half is always current.
        Ok(match self.tracker.list_state()? {
            BoardState::Cold => BoardState::Cold,
            BoardState::Warm(t) => BoardState::Warm(merge_halves(local_open(&self.project)?, t)),
            BoardState::Stale(t) => BoardState::Stale(merge_halves(local_open(&self.project)?, t)),
        })
    }

    fn refresh_board(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
        previous: &[IssueFile],
    ) -> Result<BoardRead> {
        // The published index is the tracker's board alone.
        self.tracker.refresh_board(since, previous)
    }

    fn fetch_many(&self, ids: &[&str]) -> Result<Vec<IssueFile>> {
        let (local, tracker): (Vec<&str>, Vec<&str>) = ids.iter().partition(|id| self.is_local(id));
        let mut out = self.local.fetch_many(&local)?;
        if !tracker.is_empty() {
            out.extend(self.tracker.fetch_many(&tracker)?.into_iter().filter(|tf| !moved_away(tf)));
        }
        Ok(out)
    }

    fn fetch_many_partial(&self, ids: &[&str]) -> Result<(Vec<IssueFile>, Vec<String>)> {
        let (local, tracker): (Vec<&str>, Vec<&str>) = ids.iter().partition(|id| self.is_local(id));
        let (mut out, mut failed) = self.local.fetch_many_partial(&local)?;
        if !tracker.is_empty() {
            let (more, more_failed) = self.tracker.fetch_many_partial(&tracker)?;
            out.extend(more.into_iter().filter(|tf| !moved_away(tf)));
            failed.extend(more_failed);
        }
        Ok((out, failed))
    }

    fn list_in_status(&self, status: &Column) -> Result<Vec<IssueFile>> {
        let local = self.local.list_in_status(status)?;
        let tracker = self.tracker.list_in_status(status)?;
        if is_terminal_column(status) {
            return Ok(merge_history(local, tracker));
        }
        Ok(merge_halves(local, tracker))
    }

    fn get(&self, id: &str) -> Result<Option<IssueFile>> {
        if self.is_local(id) {
            return self.local.get(id);
        }
        Ok(self.tracker.get(id)?.filter(|tf| !moved_away(tf)))
    }

    fn add(&self, spec: NewIssue) -> Result<Issue> {
        Ok(self.add_with_assignees(spec)?.issue)
    }

    fn add_with_assignees(&self, spec: NewIssue) -> Result<crate::Added> {
        shelbi_core::validate_task_id(&spec.id)?;
        let tracked = spec
            .tracked
            .unwrap_or_else(|| new_issue_tracked(&self.project, spec.workflow.as_deref()));
        let now = chrono::Utc::now();
        let candidate = Issue {
            id: spec.id.clone(),
            title: spec.title.clone(),
            column: spec.column.clone(),
            priority: 0,
            assigned_to: None,
            workflow: spec.workflow.clone(),
            branch: None,
            pr: None,
            depends_on: spec.depends_on.clone(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: Default::default(),
        };
        self.check_depends_on(&candidate)?;
        if tracked {
            self.add_tracked(spec)
        } else {
            self.add_local(spec)
        }
    }

    fn viewer_login(&self) -> Option<String> {
        self.tracker.viewer_login()
    }

    fn claim(&self, id: &str) -> Result<Vec<String>> {
        self.home(id).claim(id)
    }

    fn move_status(&self, id: &str, to: &Column, reason: &str) -> Result<Option<StatusMove>> {
        if !self.is_local(id) {
            return self.tracker.move_status(id, to, reason);
        }
        let mv = self.local.move_status(id, to, reason)?;
        self.after_local_move(id, &mv);
        Ok(mv)
    }

    fn set_priority(&self, id: &str, pos: PrioMove) -> Result<()> {
        let Some(target) = self.get(id)? else {
            return Err(Error::Other(format!("issue `{id}` not found")));
        };
        let status = target.task.column.clone();
        let mut cards = self.column_cards(&status)?;
        let has_local = cards.iter().any(|c| c.key.is_none());
        let has_tracker = cards.iter().any(|c| c.key.is_some());
        let local_target = target.home.is_local();
        // A column with one half in it orders as that half does: hand the
        // move over as it came (the tracker reads its own live order).
        if !has_local && !local_target {
            return self.tracker.set_priority(id, pos);
        }
        if !has_tracker && cards.iter().all(|c| c.tf.task.rank().is_none()) {
            return self.local.set_priority(id, pos);
        }
        let idx = match cards.iter().position(|c| c.tf.task.id == id) {
            Some(i) => i,
            None => {
                // A list that lags a just-created issue: it is last.
                cards.push(if local_target { Card::local(target) } else { Card::tracker(target) });
                cards.len() - 1
            }
        };
        let last = cards.len() - 1;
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
        let card = cards.remove(idx);
        cards.insert(dest, card);
        if !local_target {
            // The tracker card's place among the tracker cards, written in the
            // tracker's own order; then the local cards keep their neighbours.
            let among = cards[..dest].iter().filter(|c| c.key.is_some()).count();
            self.tracker.set_priority(id, PrioMove::Set(among as u32))?;
            self.refresh_tracker_keys(&mut cards)?;
        }
        self.anchor_local_ranks(&cards)
    }

    fn set_fields(&self, id: &str, fields: IssueFields) -> Result<()> {
        if let Some(deps) = &fields.depends_on {
            if let Some(mut tf) = self.get(id)? {
                tf.task.depends_on = deps.clone();
                self.check_depends_on(&tf.task)?;
            }
        }
        self.home(id).set_fields(id, fields)
    }

    fn cancel(&self, id: &str, reason: &str) -> Result<Option<StatusMove>> {
        self.home(id).cancel(id, reason)
    }

    fn move_status_and_unassign(
        &self,
        id: &str,
        to: &Column,
        reason: &str,
    ) -> Result<Option<StatusMove>> {
        if !self.is_local(id) {
            return self.tracker.move_status_and_unassign(id, to, reason);
        }
        let mv = self.local.move_status_and_unassign(id, to, reason)?;
        self.after_local_move(id, &mv);
        Ok(mv)
    }

    fn delete(&self, id: &str) -> Result<()> {
        self.home(id).delete(id)
    }

    fn renumber(&self, status: &Column) -> Result<()> {
        let mut cards = self.column_cards(status)?;
        self.tracker.renumber(status)?;
        if !cards.iter().any(|c| c.key.is_none()) {
            return Ok(());
        }
        self.local.renumber(status)?;
        if !cards.iter().any(|c| c.key.is_some()) {
            return Ok(());
        }
        // The tracker may have rewritten its whole column (GitHub renumbers to
        // 0..N): keep each local card between the neighbours it had.
        self.refresh_tracker_keys(&mut cards)?;
        self.anchor_local_ranks(&cards)
    }

    fn park_review(&self, id: &str) -> Result<Option<String>> {
        self.home(id).park_review(id)
    }

    fn clear_parked(&self, id: &str) -> Result<()> {
        self.home(id).clear_parked(id)
    }

    fn reject_review(
        &self,
        id: &str,
        ready: &Column,
        reason: &str,
        date: &str,
    ) -> Result<Option<StatusMove>> {
        if !self.is_local(id) {
            return self.tracker.reject_review(id, ready, reason, date);
        }
        let mv = self.local.reject_review(id, ready, reason, date)?;
        self.after_local_move(id, &mv);
        Ok(mv)
    }

    fn poll_changes(&self, since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)> {
        let (mut changes, tracker) = self.tracker.poll_changes(&Cursor::half(since.watermark()))?;
        let (local_changes, local) = self
            .local
            .poll_changes(&Cursor::half(since.local_watermark()))?;
        // A tracker copy made local is off the board, its cancel included.
        changes.retain(|c| !matches!(c, IssueChange::Upserted(tf) if moved_away(tf)));
        if !local_changes.is_empty() {
            // A tracker copy of a local id is off the board (D8).
            changes.retain(|c| match c {
                IssueChange::Upserted(tf) => !self.is_local(&tf.task.id),
                IssueChange::CommentAdded { issue_id, .. } => !self.is_local(issue_id),
            });
        }
        changes.extend(local_changes);
        Ok((changes, Cursor::split(tracker.watermark(), local.watermark())))
    }

    fn seed_cursor(&self, board: &[IssueFile]) -> Cursor {
        let high = |local: bool| {
            board
                .iter()
                .filter(|tf| tf.home.is_local() == local)
                .map(|tf| tf.task.updated_at)
                .max()
        };
        Cursor::split(high(false), high(true))
    }

    fn is_native_id(&self, id: &str) -> bool {
        self.tracker.is_native_id(id)
    }

    fn list_comments(&self, id: &str) -> Result<Vec<IssueComment>> {
        self.home(id).list_comments(id)
    }

    fn add_comment(&self, id: &str, body: &str) -> Result<IssueComment> {
        self.home(id).add_comment(id, body)
    }
}

#[cfg(test)]
mod tests;
