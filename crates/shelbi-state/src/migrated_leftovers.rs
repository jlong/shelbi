//! Issue files a migration left behind on a tracker project's local board.
//!
//! `shelbi issue-store migrate` and Connect to an Issue tracker's move both
//! copy a project's `tasks/<id>.md` files into the tracker under the same
//! Shelbi id and leave the source files where they are: until the project
//! switches, those files are still its board. Once it reads the tracker,
//! `tasks/` is the local half of its board (`Plans/tracker-per-workflow.md`
//! D6), and a copied file that stayed there came back as a live local issue,
//! shadowing the tracker issue it was copied into (D8: the local one wins).
//! An old `todo` copy of an issue since closed in the tracker then counted
//! as ready work, and `zen scan` offered it for dispatch.
//!
//! A **leftover** is a local issue whose id the tracker also holds, in a copy
//! made from it: the tracker copy was created after the local one. That is
//! what tells a migration's leftover apart from the two other ways an id ends
//! up in both halves:
//!
//! - an issue made local (`issue_move`) copies the tracker issue's
//!   `created_at` onto the local file and stamps `moved: local` on the
//!   tracker copy, so it is never a leftover, even when the stamp failed;
//! - an issue moved to the tracker deletes its local file once the tracker
//!   copy is made; a leftover is exactly what a failed delete leaves.
//!
//! [`archive_local_issues`] moves leftovers out of `tasks/` into a dated
//! `tasks.migrated-<date>/` beside it (their comments too), which no board
//! read scans, so the board, `zen scan` and the digest all lose them at once.
//! Nothing is deleted. [`heal_migrated_leftovers`] is the hub's pass over a
//! tracker project that finds and archives them; `issue-store migrate`
//! archives its own right after a run into the tracker the project reads.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use shelbi_core::Result;

use crate::issue_store::{is_terminal_column, IssueStore};
use crate::split_store::moved_away;
use crate::IssueFile;

/// The prefix of an archive directory's name, beside `tasks/`.
pub const ARCHIVE_PREFIX: &str = "tasks.migrated-";

/// How much later than the local copy its tracker copy must have been made to
/// count as made from it: a tracker's `createdAt` has second precision, and
/// an issue made local carries the tracker's `created_at` over exactly.
const COPY_SLACK: Duration = Duration::seconds(1);

/// How many local ids one [`heal_migrated_leftovers`] pass looks up in the
/// tracker, so a board of many local issues spreads its first check over
/// several ticks instead of one burst of searches.
pub const LOOKUPS_PER_PASS: usize = 20;

/// Whether `local` is a leftover copy of `tracker`: the same id, `tracker` a
/// tracker issue that wasn't made local, and made after `local` was. See the
/// module docs.
pub fn is_leftover_of(local: &IssueFile, tracker: &IssueFile) -> bool {
    local.task.id == tracker.task.id
        && !tracker.home.is_local()
        && !moved_away(tracker)
        && local.task.created_at + COPY_SLACK < tracker.task.created_at
}

/// The ids in `local` that are leftover copies of an issue in `tracker`,
/// sorted.
pub fn leftover_ids(local: &[IssueFile], tracker: &[IssueFile]) -> Vec<String> {
    let by_id: HashMap<&str, &IssueFile> = tracker.iter().map(|tf| (tf.task.id.as_str(), tf)).collect();
    let mut out: Vec<String> = local
        .iter()
        .filter(|l| by_id.get(l.task.id.as_str()).is_some_and(|t| is_leftover_of(l, t)))
        .map(|l| l.task.id.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What [`archive_local_issues`] moved, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedLeftovers {
    /// The archive directory (`<project_dir>/tasks.migrated-<date>/`).
    pub dir: PathBuf,
    /// The ids whose files moved there, sorted.
    pub ids: Vec<String>,
}

/// The archive directory a pass on `now`'s date writes into.
pub fn archive_dir(project: &str, now: DateTime<Utc>) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(format!("{ARCHIVE_PREFIX}{}", now.format("%Y-%m-%d"))))
}

/// Move each of `ids`' `tasks/<id>.md` (and `comments/<id>/`) out of
/// `project`'s board into its dated archive directory. An id with no file is
/// skipped; an archived file of the same name already there (a second pass
/// on one day) is kept, the newcomer taking a `-2`, `-3`… suffix. `None` when
/// nothing moved.
pub fn archive_local_issues(project: &str, ids: &[String], now: DateTime<Utc>) -> Result<Option<ArchivedLeftovers>> {
    let dir = archive_dir(project, now)?;
    let comments = crate::project_dir(project)?.join("comments");
    let _lock = crate::lock_tasks(project)?;
    let mut moved = Vec::new();
    for id in ids {
        let src = crate::task_path(project, id)?;
        if !src.exists() {
            continue;
        }
        crate::ensure_dir(&dir)?;
        let name = free_name(&dir, id, ".md");
        std::fs::rename(&src, dir.join(format!("{name}.md")))?;
        let src_comments = comments.join(id);
        if src_comments.is_dir() {
            let dest = dir.join("comments");
            crate::ensure_dir(&dest)?;
            let cname = free_name(&dest, &name, "");
            std::fs::rename(&src_comments, dest.join(cname))?;
        }
        moved.push(id.clone());
    }
    if moved.is_empty() {
        return Ok(None);
    }
    moved.sort();
    Ok(Some(ArchivedLeftovers { dir, ids: moved }))
}

/// `stem`, or the first of `stem-2`, `stem-3`… with no `<stem><ext>` in `dir`.
fn free_name(dir: &Path, stem: &str, ext: &str) -> String {
    if !dir.join(format!("{stem}{ext}")).exists() {
        return stem.to_string();
    }
    (2..)
        .map(|n| format!("{stem}-{n}"))
        .find(|s| !dir.join(format!("{s}{ext}")).exists())
        .expect("an unused suffix")
}

/// One heal pass over tracker project `project`: find the open local issues a
/// migration left behind and archive them, with every other leftover (done
/// and canceled ones too) once there is one.
///
/// `tracker` is the tracker half (uncached is fine) and `published` the board
/// the hub last published for it, which answers for the open tracker issues
/// for free; an id it lacks (an issue since closed in the tracker) is looked
/// up, at most [`LOOKUPS_PER_PASS`] a pass. `verified` holds the ids already
/// found to be genuinely local, so a steady board costs nothing: the caller
/// keeps it between passes. An id whose lookup failed is retried next pass.
///
/// Only open issues start a pass, since those are the ones a board, `zen scan`
/// and the digest show; a terminal leftover is archived with them, found by
/// one full read of the tracker, or left in place when that read fails.
pub fn heal_migrated_leftovers(
    project: &str,
    tracker: &dyn IssueStore,
    published: &[IssueFile],
    verified: &mut HashSet<String>,
    now: DateTime<Utc>,
) -> Result<Option<ArchivedLeftovers>> {
    let local = crate::list_tasks(project)?;
    let open: Vec<&IssueFile> = local
        .iter()
        .filter(|tf| !is_terminal_column(&tf.task.column) && !verified.contains(&tf.task.id))
        .collect();
    if open.is_empty() {
        return Ok(None);
    }
    let open_ids: HashSet<&str> = open.iter().map(|tf| tf.task.id.as_str()).collect();
    let mut seen: Vec<IssueFile> = published
        .iter()
        .filter(|tf| open_ids.contains(tf.task.id.as_str()))
        .cloned()
        .collect();
    let on_board: HashSet<String> = seen.iter().map(|tf| tf.task.id.clone()).collect();
    let lookups: Vec<&str> = open
        .iter()
        .map(|tf| tf.task.id.as_str())
        .filter(|id| !on_board.contains(*id))
        .take(LOOKUPS_PER_PASS)
        .collect();
    let mut answered: HashSet<String> = on_board;
    if !lookups.is_empty() {
        let (found, failed) = tracker.fetch_many_partial(&lookups)?;
        let failed: HashSet<String> = failed.into_iter().collect();
        answered.extend(lookups.iter().map(|id| id.to_string()).filter(|id| !failed.contains(id)));
        seen.extend(found);
    }
    let open_local: Vec<IssueFile> = open.into_iter().cloned().collect();
    let found = leftover_ids(&open_local, &seen);
    for id in answered.into_iter().filter(|id| !found.contains(id)) {
        verified.insert(id);
    }
    if found.is_empty() {
        return Ok(None);
    }
    // A migration left files here: archive every one of them, not just the
    // open ones that showed it. A failed full read archives the open ones.
    let mut ids = found;
    if let Ok(all) = tracker.list() {
        ids.extend(leftover_ids(&local, &all));
        ids.sort();
        ids.dedup();
    }
    archive_local_issues(project, &ids, now)
}

#[cfg(test)]
mod tests;
