//! The on-demand done/canceled history page (`<project_dir>/done-history.json`).
//!
//! Phase 2 §4 of `Plans/github-issue-caching-and-rate-limits.md`: the done and
//! canceled columns are history — hundreds of closed issues that only the Issues
//! board ever shows — so they must never ride the refresh tick. This module owns
//! the **format and IO** of the first-page cache the terminal columns are served
//! from: the type, the atomic write, the read, freshness against a long TTL, and
//! the write-through patch a merge/cancel applies.
//!
//! ## Why a separate file from `board-index.json`
//!
//! The daemon-owned [`crate::board_index`] is the *open* board, rewritten every
//! tick. Closed history is the opposite: nearly static, expensive to sweep, and
//! read only by the Issues board / `issue list --status done|canceled` / the Zen
//! done-history judgment. Caching it here — separately, with its own `fetched_at`
//! and a ten-minute TTL — keeps the frequently-rewritten open index lean and lets
//! a cold CLI one-shot serve the terminal columns straight from disk without a
//! backend request, as long as the page is under ten minutes old. A merge or
//! cancel done through shelbi patches the just-completed issue in immediately
//! (write-through), so the operator's own completion shows at the top of the
//! column before the TTL expires. A page past its TTL is still shown, while
//! [`crate::done_refresh`] reads a new one behind it.
//!
//! This is a single **page** (the first 50, newest-closed first — see
//! [`crate::issue_store::ClosedPage`]); "load more" pages fetched interactively
//! are live and uncached. The page is exactly what the store produced, so it is
//! stored as a `Vec<IssueFile>` for the same reasons [`crate::board_index`]
//! documents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use shelbi_core::Result;

use crate::issue_store::{is_terminal_column, ClosedPage};
use crate::IssueFile;

/// Basename of the on-demand closed-history page, under the project's state dir
/// (`<shelbi-root>/projects/<project>/`). JSON so a torn write is a clean parse
/// failure (→ treated as absent), the same discipline the board index uses.
pub const DONE_HISTORY_FILE: &str = "done-history.json";

/// How long a cached done-history page is served before a fresh backend fetch is
/// due — ten minutes (`Plans/github-issue-caching-and-rate-limits.md` §4). The
/// page is still shown while that fetch runs, and when it fails. Far
/// longer than the open board's cadence: the terminal history barely changes,
/// only the Issues board reads it, and a closed sweep is expensive. A merge or
/// cancel through shelbi patches the page immediately (write-through), so an
/// operator's own completion never waits out this window.
pub const DONE_HISTORY_TTL: Duration = Duration::from_secs(600);

/// The on-disk first-page cache of the terminal `done`/`canceled` history.
///
/// Written whenever the first page is fetched from the backend, read by every
/// terminal-column consumer, and patched in place by a merge/cancel write-through.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoneHistory {
    /// The first page of closed issues, newest-closed (`updatedAt`) first.
    pub issues: Vec<IssueFile>,
    /// Cursor for the next page, or `None` when the first page is the whole
    /// history. Carried so a consumer knows whether to offer "load more".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// RFC3339 timestamp of the read that produced this page. The freshness
    /// signal: a page younger than [`DONE_HISTORY_TTL`] is served without a
    /// backend request.
    pub fetched_at: String,
    /// The tracker the page was read from, as [`crate::board_index`] stamps its
    /// index (`github.com/<owner>/<repo>`, a Linear team and its filters). A
    /// page from a tracker the project no longer uses is never served
    /// ([`belongs_to`](Self::belongs_to)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Remaining API budget on the token behind the read, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// Unix epoch seconds at which the token's budget resets, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<i64>,
}

impl DoneHistory {
    /// Wrap a freshly-fetched [`ClosedPage`] with a `fetched_at` of now.
    pub fn from_page(page: &ClosedPage) -> Self {
        Self {
            issues: page.issues.clone(),
            next_cursor: page.next_cursor.clone(),
            fetched_at: Utc::now().to_rfc3339(),
            repo: None,
            remaining: page.remaining,
            reset: page.reset,
        }
    }

    /// Reconstruct the [`ClosedPage`] a consumer serves from this cached page.
    pub fn to_page(&self) -> ClosedPage {
        ClosedPage {
            issues: self.issues.clone(),
            next_cursor: self.next_cursor.clone(),
            remaining: self.remaining,
            reset: self.reset,
            stale: None,
        }
    }

    /// This page, read from the tracker `repo`
    /// ([`crate::board_index::expected_board_repo`]).
    pub fn from_tracker(mut self, repo: Option<String>) -> Self {
        self.repo = repo;
        self
    }

    /// When the page was read; `None` when the stamp doesn't parse.
    pub fn fetched_at(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.fetched_at)
            .ok()
            .map(|ts| ts.with_timezone(&Utc))
    }

    /// Whether this page is the history of the tracker a project uses now:
    /// `repo` on `backend`. A page saved before pages were stamped is, when
    /// each of its issues says it lives in that kind of tracker.
    pub fn belongs_to(&self, repo: Option<&str>, backend: shelbi_core::IssueTrackerBackend) -> bool {
        match (self.repo.as_deref(), repo) {
            (None, Some(_)) => {
                !self.issues.is_empty() && self.issues.iter().all(|f| f.home.backend() == Some(backend))
            }
            (stamped, repo) => stamped == repo,
        }
    }

    /// Whether this page is still fresh — its `fetched_at` is within
    /// [`DONE_HISTORY_TTL`]. An unparseable timestamp is treated as stale (we
    /// can't vouch for its age), so a corrupt value forces a re-fetch rather
    /// than serving indefinitely.
    pub fn is_fresh(&self) -> bool {
        self.fetched_at()
            .is_some_and(|ts| Utc::now().signed_duration_since(ts).to_std().is_ok_and(|a| a < DONE_HISTORY_TTL))
    }
}

/// Why a page is older than [`DONE_HISTORY_TTL`]: the tracker couldn't be read
/// to replace it. Rides the page ([`ClosedPage::stale`]) to whoever shows it,
/// a remote window included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleHistory {
    /// When the page was read.
    pub fetched_at: DateTime<Utc>,
    /// What the last try failed with.
    #[serde(default)]
    pub error: String,
    /// The user asked for another try and it's still running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retrying: bool,
}

impl StaleHistory {
    /// The page's age at `now`, as the board's freshness banner writes one
    /// (`27m`).
    pub fn age(&self, now: DateTime<Utc>) -> String {
        let secs = now.signed_duration_since(self.fetched_at).num_seconds();
        crate::board_index::format_age(secs.try_into().unwrap_or(0))
    }
}

/// The on-disk done-history path for `project`, under its state dir. Errors only
/// when the shelbi root can't be resolved or the name is invalid.
pub fn done_history_path(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(DONE_HISTORY_FILE))
}

/// Persist `history` for `project` atomically (temp file + rename), so a process
/// killed mid-write leaves either the old page or the new one, never a truncated
/// file.
///
/// Holds the sibling `done-history.json.lock` for the write — a full-snapshot,
/// last-writer-wins publish. Reserve it for writing a page constructed from
/// scratch (tests, seeding); a read-modify-replace mutator must route through
/// [`update_done_history`] (or the in-module write-through helpers) so the read
/// and the publish share one critical section and no concurrent update is lost.
pub fn write_done_history(project: &str, history: &DoneHistory) -> Result<()> {
    let path = done_history_path(project)?;
    let _lock = crate::acquire_file_lock(&crate::sibling_lock_path(&path))?;
    write_done_history_to(&path, history)
}

/// Serialize and atomically write `history` at `path`. Callers must already hold
/// the done-history lock — the unlocked inner writer the locked entry points
/// delegate to from inside their critical section, so it never re-acquires the
/// non-reentrant flock.
fn write_done_history_to(path: &Path, history: &DoneHistory) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(history)
        .map_err(|e| shelbi_core::Error::Other(format!("serializing done history: {e}")))?;
    crate::atomic_write(path, &bytes)
}

/// Locked read-modify-publish on `project`'s done-history page: acquires the
/// sibling `done-history.json.lock`, reads the current page (via the lock-free
/// [`read_done_history_at`]), hands it to `f`, and — when `f` returns
/// `Some(page)` — publishes it through the unlocked inner writer, all inside one
/// critical section so a concurrent write-through is never lost. `f` returning
/// `None` writes nothing. `f` must not call another done-history mutator for the
/// same project (the flock is not reentrant).
fn with_done_history_lock<R>(
    project: &str,
    f: impl FnOnce(Option<DoneHistory>) -> Result<(Option<DoneHistory>, R)>,
) -> Result<R> {
    let path = done_history_path(project)?;
    let _lock = crate::acquire_file_lock(&crate::sibling_lock_path(&path))?;
    let current = read_done_history_at(&path);
    let (updated, out) = f(current)?;
    if let Some(history) = updated {
        write_done_history_to(&path, &history)?;
    }
    Ok(out)
}

/// Locked read-modify-publish the on-demand cadence fetch publishes through —
/// the done-history twin of [`crate::board_index::update_board_index`]. Acquires
/// the sibling lock, reads the current page, hands it to `f`, publishes the
/// [`DoneHistory`] `f` returns through the unlocked inner writer, drops the
/// guard, and returns `f`'s `R`. The live page fetch happens **before** this
/// call with no lock held; `f` reconciles the fetched page against the page as
/// re-read under the lock (so a write-through that landed mid-fetch survives)
/// and does no IO of its own beyond building the page it returns.
pub fn update_done_history<R>(
    project: &str,
    f: impl FnOnce(Option<DoneHistory>) -> Result<(DoneHistory, R)>,
) -> Result<R> {
    with_done_history_lock(project, |current| {
        let (history, out) = f(current)?;
        Ok((Some(history), out))
    })
}

/// Read and parse `project`'s done-history page. A missing, unreadable, or
/// torn/corrupt file all resolve to `None` — a cache miss the caller recovers
/// from with a live fetch, never an error.
pub fn read_done_history(project: &str) -> Option<DoneHistory> {
    read_done_history_at(&done_history_path(project).ok()?)
}

/// [`read_done_history`] against an explicit path — consumers read by project
/// name; tests read a temp path directly.
pub fn read_done_history_at(path: &Path) -> Option<DoneHistory> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Write-through a freshly-completed issue to the top of the cached page — the
/// §4 write-through so an operator's own merge/cancel shows up immediately
/// instead of waiting out the ten-minute TTL.
///
/// The issue is placed **first** (newest-closed), replacing any existing entry
/// with the same id (a re-completion), so it renders at the top of the column.
/// The page's `fetched_at` and cursor are preserved — only the daemon-cadence
/// fetch advances freshness; this is a targeted splice. A no-op when no page has
/// been cached yet (nothing to patch — the first fetch will include it).
pub fn patch_done_history_issue(project: &str, issue: &IssueFile) -> Result<()> {
    with_done_history_lock(project, |current| {
        let Some(mut history) = current else {
            return Ok((None, ()));
        };
        history.issues.retain(|f| f.task.id != issue.task.id);
        history.issues.insert(0, issue.clone());
        Ok((Some(history), ()))
    })
}

/// Drop an issue from the cached page — the write-through for a card that left
/// the terminal history (a reopen, or a delete). A no-op when no page is cached
/// or the id isn't in it.
pub fn remove_done_history_issue(project: &str, id: &str) -> Result<()> {
    with_done_history_lock(project, |current| {
        let Some(mut history) = current else {
            return Ok((None, ()));
        };
        let before = history.issues.len();
        history.issues.retain(|f| f.task.id != id);
        if history.issues.len() == before {
            return Ok((None, ()));
        }
        Ok((Some(history), ()))
    })
}

/// The terminal cards from a cached page filtered to one `status` column — what
/// `list_in_status(done)` / `list_in_status(canceled)` serve. Relative order
/// (newest-closed first) is preserved.
pub fn page_in_status(page: &ClosedPage, status: &shelbi_core::Column) -> Vec<IssueFile> {
    page.issues
        .iter()
        .filter(|f| &f.task.column == status && is_terminal_column(&f.task.column))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::{Column, Issue};

    fn issue(id: &str, column: &str) -> IssueFile {
        let task: Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: 0\n\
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

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "shelbi-done-history-{}-{}.json",
            std::process::id(),
            tag
        ))
    }

    fn page(issues: Vec<IssueFile>, next: Option<&str>) -> ClosedPage {
        ClosedPage {
            issues,
            next_cursor: next.map(str::to_string),
            remaining: None,
            reset: None,
            stale: None,
        }
    }

    #[test]
    fn write_then_read_round_trips_through_disk() {
        let path = temp_path("round-trip");
        let _ = std::fs::remove_file(&path);
        let history = DoneHistory::from_page(&page(
            vec![issue("a", "done"), issue("b", "canceled")],
            Some("cursor-2"),
        ));
        let bytes = serde_json::to_vec_pretty(&history).unwrap();
        crate::atomic_write(&path, &bytes).unwrap();

        let back = read_done_history_at(&path).expect("round-trips");
        assert_eq!(back.issues.len(), 2);
        assert_eq!(back.next_cursor.as_deref(), Some("cursor-2"));
        assert_eq!(back.fetched_at, history.fetched_at);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_torn_page_reads_as_absent_not_an_error() {
        let path = temp_path("torn");
        std::fs::write(&path, b"{\"issues\": [ {\"task\": {\"id\": \"a\", tru").unwrap();
        assert!(read_done_history_at(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_fresh_page_is_fresh_and_an_old_one_is_not() {
        let fresh = DoneHistory::from_page(&page(vec![issue("a", "done")], None));
        assert!(fresh.is_fresh(), "a just-fetched page is fresh");

        let mut old = fresh.clone();
        old.fetched_at = (Utc::now() - chrono::Duration::seconds(601)).to_rfc3339();
        assert!(!old.is_fresh(), "a page older than the 10-minute TTL is stale");

        let mut garbage = fresh;
        garbage.fetched_at = "not-a-timestamp".into();
        assert!(!garbage.is_fresh(), "an unparseable timestamp is stale");
    }

    #[test]
    fn page_in_status_filters_to_one_terminal_column() {
        let p = page(
            vec![issue("d1", "done"), issue("c1", "canceled"), issue("d2", "done")],
            None,
        );
        let done = page_in_status(&p, &Column::done());
        assert_eq!(done.len(), 2);
        assert!(done.iter().all(|f| f.task.column == Column::done()));
        assert_eq!(page_in_status(&p, &Column::canceled()).len(), 1);
    }

    // ----- write-through --------------------------------------------------

    /// An isolated `SHELBI_HOME` so a test's done-history writes land in a temp
    /// dir, never the developer's real `~/.shelbi`. Holds the crate-wide test
    /// lock because `set_var` is process-global.
    struct IsolatedHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<String>,
        home: PathBuf,
    }
    impl IsolatedHome {
        fn new(tag: &str) -> Self {
            let lock = crate::test_lock::LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = std::env::temp_dir().join(format!(
                "shelbi-done-history-home-{tag}-{}-{}",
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

    #[test]
    fn patch_places_a_completion_at_the_top_and_dedupes() {
        let _iso = IsolatedHome::new("patch");
        let original = DoneHistory::from_page(&page(
            vec![issue("old", "done"), issue("older", "done")],
            None,
        ));
        write_done_history("proj", &original).unwrap();

        // A just-merged task lands at the top.
        patch_done_history_issue("proj", &issue("fresh", "done")).unwrap();
        let back = read_done_history("proj").unwrap();
        assert_eq!(back.issues[0].task.id, "fresh", "the merge shows at the top");
        assert_eq!(back.issues.len(), 3);
        // fetched_at is preserved (only the cadence fetch advances freshness).
        assert_eq!(back.fetched_at, original.fetched_at);

        // Re-completing an already-present card moves it to the top, no dup.
        patch_done_history_issue("proj", &issue("older", "canceled")).unwrap();
        let back = read_done_history("proj").unwrap();
        assert_eq!(back.issues[0].task.id, "older");
        assert_eq!(back.issues[0].task.column.as_str(), "canceled");
        assert_eq!(back.issues.len(), 3, "no duplicate entry");
    }

    #[test]
    fn remove_drops_a_reopened_card_and_is_a_noop_for_unknown() {
        let _iso = IsolatedHome::new("remove");
        write_done_history(
            "proj",
            &DoneHistory::from_page(&page(vec![issue("a", "done"), issue("b", "done")], None)),
        )
        .unwrap();

        remove_done_history_issue("proj", "a").unwrap();
        let back = read_done_history("proj").unwrap();
        assert_eq!(back.issues.len(), 1);
        assert_eq!(back.issues[0].task.id, "b");

        remove_done_history_issue("proj", "ghost").unwrap();
        assert_eq!(read_done_history("proj").unwrap().issues.len(), 1);
    }

    #[test]
    fn patch_and_remove_are_noops_when_no_page_is_cached() {
        let _iso = IsolatedHome::new("nopage");
        patch_done_history_issue("proj", &issue("a", "done")).unwrap();
        remove_done_history_issue("proj", "a").unwrap();
        assert!(read_done_history("proj").is_none());
    }
}
