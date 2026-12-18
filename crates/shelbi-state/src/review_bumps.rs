//! Pending review bumps: a user asked to load a queued review issue onto a
//! review workspace that is already serving another issue, and the swap waits
//! for that workspace's review agent to finish its turn.
//!
//! One record per review workspace, in `<project_dir>/review-bumps.json`
//! (`{ workspace -> ReviewBump }`). The hub owns the wait: the daemon writes a
//! record when a bump can't swap at once, and the poller completes it when the
//! agent goes idle, so the wait outlives the window that asked for it. The
//! sidebar model reads the records so both clients can show the wait.
//!
//! Every read-modify-write here runs with the project's review-load lock held
//! ([`crate::lock_review_load`]): the bump swap is a review load, and the lock
//! is what keeps the record, the eviction and the load one step.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use shelbi_core::Result;

use crate::{atomic_write, ensure_dir, project_dir};

/// One pending bump: load `task_id` onto `workspace` once the review agent
/// there is idle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBump {
    /// The review workspace the issue goes onto.
    pub workspace: String,
    /// The queued issue being bumped in.
    pub task_id: String,
    /// Its title, for the waiting message.
    #[serde(default)]
    pub title: String,
    /// The issue the workspace was serving when the bump was asked for: the
    /// one it waits on. `None` once nothing occupies the slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// That issue's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for_title: Option<String>,
    /// When the bump was asked for.
    pub requested_at: DateTime<Utc>,
    /// Why the swap failed, once it has. A failed bump is no longer worked on:
    /// it stays so the clients can say so, until the user dismisses it or asks
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ReviewBump {
    /// Still waiting (not failed).
    pub fn is_waiting(&self) -> bool {
        self.error.is_none()
    }
}

fn bumps_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("review-bumps.json"))
}

/// Every pending bump of `project`, keyed by workspace. No file → empty.
pub fn review_bumps(project: &str) -> Result<BTreeMap<String, ReviewBump>> {
    let path = bumps_path(project)?;
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| shelbi_core::Error::Other(format!("review-bumps.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

fn write_all(project: &str, bumps: &BTreeMap<String, ReviewBump>) -> Result<()> {
    let path = bumps_path(project)?;
    if bumps.is_empty() {
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(shelbi_core::Error::Io(e)),
        };
    }
    ensure_dir(&project_dir(project)?)?;
    let bytes = serde_json::to_vec_pretty(bumps)
        .map_err(|e| shelbi_core::Error::Other(format!("review-bumps.json: {e}")))?;
    atomic_write(&path, &bytes)
}

/// What [`put_review_bump`] displaced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Displaced {
    /// The bump that was waiting on the same workspace for another issue.
    pub same_workspace: Option<ReviewBump>,
    /// The same issue's bump onto another workspace (an issue waits for one
    /// workspace at a time).
    pub same_issue: Option<ReviewBump>,
}

/// Record `bump`, replacing any bump on its workspace and any other bump of
/// its issue. Returns what it replaced, so the caller can say so. Run with the
/// review-load lock held.
pub fn put_review_bump(project: &str, bump: ReviewBump) -> Result<Displaced> {
    let mut all = review_bumps(project)?;
    let same_issue_ws = all
        .iter()
        .find(|(ws, b)| b.task_id == bump.task_id && **ws != bump.workspace)
        .map(|(ws, _)| ws.clone());
    let same_issue = same_issue_ws.and_then(|ws| all.remove(&ws));
    let task_id = bump.task_id.clone();
    // A re-ask for the same issue on the same workspace isn't a replacement.
    let same_workspace = all
        .insert(bump.workspace.clone(), bump)
        .filter(|prev| prev.task_id != task_id);
    write_all(project, &all)?;
    Ok(Displaced {
        same_workspace,
        same_issue,
    })
}

/// Replace the record on `bump.workspace` in place (the poller noting a new
/// occupant or a failure). Run with the review-load lock held.
pub fn update_review_bump(project: &str, bump: &ReviewBump) -> Result<()> {
    let mut all = review_bumps(project)?;
    all.insert(bump.workspace.clone(), bump.clone());
    write_all(project, &all)
}

/// Drop the bump on `workspace`, returning it. Idempotent. Run with the
/// review-load lock held.
pub fn take_review_bump(project: &str, workspace: &str) -> Result<Option<ReviewBump>> {
    let mut all = review_bumps(project)?;
    let taken = all.remove(workspace);
    if taken.is_some() {
        write_all(project, &all)?;
    }
    Ok(taken)
}

/// Drop every bump of issue `task_id`, returning them. Idempotent. Run with
/// the review-load lock held.
pub fn take_review_bumps_of(project: &str, task_id: &str) -> Result<Vec<ReviewBump>> {
    let mut all = review_bumps(project)?;
    let (taken, kept): (BTreeMap<_, _>, BTreeMap<_, _>) =
        std::mem::take(&mut all).into_iter().partition(|(_, b)| b.task_id == task_id);
    if !taken.is_empty() {
        write_all(project, &kept)?;
    }
    Ok(taken.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK as TEST_LOCK;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-review-bumps-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn bump(ws: &str, task: &str) -> ReviewBump {
        ReviewBump {
            workspace: ws.into(),
            task_id: task.into(),
            title: format!("{task} title"),
            waiting_for: Some("OCC".into()),
            waiting_for_title: Some("Occupant".into()),
            requested_at: Utc::now(),
            error: None,
        }
    }

    #[test]
    fn records_replace_by_workspace_and_by_issue() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert!(review_bumps("demo").unwrap().is_empty(), "no file reads empty");

        let d = put_review_bump("demo", bump("review", "A")).unwrap();
        assert_eq!(d, Displaced::default());

        // A second issue onto the same workspace replaces the first.
        let d = put_review_bump("demo", bump("review", "B")).unwrap();
        assert_eq!(d.same_workspace.map(|b| b.task_id), Some("A".into()));
        assert!(d.same_issue.is_none());

        // The same issue onto another workspace moves it.
        let d = put_review_bump("demo", bump("review2", "B")).unwrap();
        assert_eq!(d.same_issue.map(|b| b.workspace), Some("review".into()));
        assert!(d.same_workspace.is_none());
        let all = review_bumps("demo").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all["review2"].task_id, "B");

        // Asking again for the same pair replaces nothing.
        let d = put_review_bump("demo", bump("review2", "B")).unwrap();
        assert_eq!(d, Displaced::default());

        let mut failed = bump("review2", "B");
        failed.error = Some("boom".into());
        update_review_bump("demo", &failed).unwrap();
        assert!(!review_bumps("demo").unwrap()["review2"].is_waiting());

        assert_eq!(take_review_bump("demo", "nope").unwrap(), None);
        put_review_bump("demo", bump("review", "C")).unwrap();
        assert_eq!(take_review_bumps_of("demo", "C").unwrap().len(), 1);
        assert_eq!(take_review_bump("demo", "review2").unwrap().map(|b| b.task_id), Some("B".into()));
        assert!(!bumps_path("demo").unwrap().exists(), "the last take removes the file");

        std::env::remove_var("SHELBI_HOME");
    }
}
