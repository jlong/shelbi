//! The worktree marker an agent writes to set its task's review entry point.
//!
//! Workspaces don't run `shelbi` themselves, so like the ready marker and the
//! worker-authored `pr-body.md`, an agent that knows which page the reviewer
//! should land on writes it to `<worktree>/.shelbi/review-path` (one line, such
//! as `/about`). The hub poller reads it, checks it
//! ([`shelbi_core::normalize_review_path`]), records it on the task as its
//! `review_path:` param, and removes the file.
//!
//! Who wins: the review agent's marker (written on a `review`-tagged slot while
//! it loads the branch) always replaces the task's path. A developer's marker
//! (read at its ready handoff) only fills an empty one, so a reviewer's or the
//! user's choice is never overwritten by a later bounce-and-return.

use std::path::PathBuf;

use shelbi_core::{Host, Machine, Project, WorkspaceSpec, ISSUE_REVIEW_PATH_KEY};
use shelbi_state::IssueFields;

use crate::worktree_file::{self, NotTaken, WorktreeFile};

/// The marker's file name under the worktree's `.shelbi/`.
pub const REVIEW_PATH_MARKER: &str = "review-path";

/// `<worktree>/.shelbi/review-path` for `workspace`.
pub fn workspace_review_path_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    crate::workspace::workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join(REVIEW_PATH_MARKER)
}

/// Who wrote the marker, which decides whether it may replace a path the task
/// already has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerSource {
    /// The review agent, on a `review`-tagged slot: always wins.
    Reviewer,
    /// The developer, at its ready handoff: fills an empty path only.
    Developer,
}

/// What a marker's contents call for, given the task's current path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerDecision {
    /// Record this path on the task.
    Set(String),
    /// Nothing to change: the marker is blank, names the path the task already
    /// has, or is a developer's and the task already has one.
    Keep,
    /// The marker names another origin (or is otherwise unusable); it is
    /// dropped with this reason, never followed.
    Refuse(String),
}

/// Decide what a marker holding `contents` does to a task whose stored path is
/// `current` (as stored, unchecked). Only the first non-blank line counts.
pub fn decide(contents: &str, current: Option<&str>, source: MarkerSource) -> MarkerDecision {
    let line = contents.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let path = match shelbi_core::normalize_review_path(line) {
        Ok(Some(path)) => path,
        Ok(None) => return MarkerDecision::Keep,
        Err(e) => return MarkerDecision::Refuse(format!("`{line}`: {e}")),
    };
    let current_ok = current.and_then(|c| shelbi_core::normalize_review_path(c).ok().flatten());
    if current_ok.as_deref() == Some(path.as_str()) {
        return MarkerDecision::Keep;
    }
    // A developer only fills an empty slot; an unusable stored value counts as
    // empty, so a hand-edited bad path doesn't block a good one.
    if source == MarkerSource::Developer && current_ok.is_some() {
        return MarkerDecision::Keep;
    }
    MarkerDecision::Set(path)
}

/// Apply `workspace`'s review-path marker to `task_id`, if one is waiting.
/// Best-effort: the marker is removed once handled (recorded, unchanged or
/// refused), and left in place to retry next tick when the task can't be read
/// or written. One that isn't an ordinary file ([`worktree_file`]) is refused
/// and its agent told. Returns what it decided (`None` with no marker, or on a
/// transient failure).
pub(crate) fn apply_review_path_marker(
    project: &Project,
    machine: &Machine,
    workspace: &WorkspaceSpec,
    host: &Host,
    task_id: &str,
    source: MarkerSource,
) -> Option<MarkerDecision> {
    let marker = workspace_review_path_marker(machine, workspace);
    let path = marker.to_string_lossy().into_owned();
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let contents = match worktree_file::read(host, &worktree, &worktree_file::REVIEW_PATH) {
        WorktreeFile::Found(contents) => contents,
        // No marker: the common case, every tick.
        WorktreeFile::Missing | WorktreeFile::Unreadable(_) => return None,
        WorktreeFile::Refused(why) => {
            worktree_file::tell_worker_once(
                host,
                &worktree,
                &worktree_file::REVIEW_PATH,
                task_id,
                &why,
                "It holds one line, the page the review opens on, such as `/about`.",
            );
            // Behind a linked `.shelbi` the file isn't the worktree's to
            // remove, and a folder isn't a marker to drop.
            if !matches!(why, NotTaken::LinkedFolder | NotTaken::Folder) {
                clear(host, &path, workspace);
            }
            return Some(MarkerDecision::Refuse(why.describe(&worktree_file::REVIEW_PATH)));
        }
    };
    let store = match shelbi_state::issue_store_for_project(project) {
        Ok(store) => store,
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "review-path marker: no issue store; retrying next tick");
            return None;
        }
    };
    let tf = match store.get(task_id) {
        Ok(Some(tf)) => tf,
        Ok(None) => {
            // The task is gone: nothing to attach the path to.
            clear(host, &path, workspace);
            return Some(MarkerDecision::Keep);
        }
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "review-path marker: reading the task failed; retrying next tick");
            return None;
        }
    };
    let decision = decide(&contents, tf.task.review_path_raw(), source);
    match &decision {
        MarkerDecision::Set(review_path) => {
            let mut params = std::collections::BTreeMap::new();
            params.insert(
                ISSUE_REVIEW_PATH_KEY.to_string(),
                Some(yaml_serde::Value::String(review_path.clone())),
            );
            if let Err(e) = store.set_fields(task_id, IssueFields { params, ..IssueFields::default() }) {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "review-path marker: recording the path failed; retrying next tick");
                return None;
            }
            tracing::info!(workspace = %workspace.name, task = %task_id, review_path = %review_path, ?source, "recorded the task's review path");
        }
        MarkerDecision::Keep => {}
        MarkerDecision::Refuse(reason) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, "review-path marker refused: {reason}");
        }
    }
    clear(host, &path, workspace);
    Some(decision)
}

fn clear(host: &Host, path: &str, workspace: &WorkspaceSpec) {
    if let Err(e) = shelbi_ssh::run(host, ["rm", "-f", path]) {
        tracing::warn!(workspace = %workspace.name, error = %e, "removing the review-path marker failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reviewer_marker_sets_or_replaces_the_path() {
        use MarkerSource::Reviewer;
        assert_eq!(decide("/about\n", None, Reviewer), MarkerDecision::Set("/about".into()));
        assert_eq!(decide("about", None, Reviewer), MarkerDecision::Set("/about".into()));
        assert_eq!(
            decide("/pricing", Some("/about"), Reviewer),
            MarkerDecision::Set("/pricing".into())
        );
        // Only the first non-blank line counts.
        assert_eq!(
            decide("\n  /settings?tab=billing  \n/other\n", None, Reviewer),
            MarkerDecision::Set("/settings?tab=billing".into())
        );
    }

    #[test]
    fn a_developer_marker_only_fills_an_empty_path() {
        use MarkerSource::Developer;
        assert_eq!(decide("/about", None, Developer), MarkerDecision::Set("/about".into()));
        assert_eq!(decide("/pricing", Some("/about"), Developer), MarkerDecision::Keep);
        // A stored value that is refused reads as empty.
        assert_eq!(
            decide("/about", Some("https://evil.example"), Developer),
            MarkerDecision::Set("/about".into())
        );
    }

    #[test]
    fn a_blank_or_unchanged_marker_keeps_the_path() {
        assert_eq!(decide("", Some("/about"), MarkerSource::Reviewer), MarkerDecision::Keep);
        assert_eq!(decide("  \n", None, MarkerSource::Reviewer), MarkerDecision::Keep);
        assert_eq!(decide("about", Some("/about"), MarkerSource::Reviewer), MarkerDecision::Keep);
    }

    #[test]
    fn a_marker_naming_another_origin_is_refused() {
        for bad in ["https://evil.example/", "//evil.example/x", "javascript:alert(1)"] {
            assert!(
                matches!(decide(bad, None, MarkerSource::Reviewer), MarkerDecision::Refuse(_)),
                "{bad} must be refused"
            );
        }
    }
}
