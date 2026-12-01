//! Handing a subtask back to its worker when the hub can't merge it because
//! the branch no longer rebases onto its parent.
//!
//! A subtask hands off by writing its ready marker; a handoff-less subtask
//! workflow then merges the branch straight into its parent (`in-progress ->
//! done` along a `merge` edge). Under one umbrella every sibling merge moves
//! the parent, so a subtask that last rebased before a sibling landed no
//! longer descends from it. The merge tries to rebase it, and when that
//! conflicts it refuses ([`shelbi_core::Error::RebaseConflict`]). Only the
//! worker can resolve those conflicts, and by then it has ended its turn and
//! sits idle at its prompt.
//!
//! [`hand_back`] turns that refusal into something both sides can act on:
//!
//! - a `merge ... status=failed reason=rebase_conflict tip=<sha>` line on
//!   `events.log`, distinct from any other failed merge and from an ordinary
//!   idle worker, for the orchestrator;
//! - the worker's worktree back on its branch (the handoff detached it);
//! - the ready marker cleared, so the poller stops re-running the handoff
//!   (and re-detaching the worktree) while the worker is mid-rebase;
//! - a directive to the worker naming the parent, its new tip and the steps,
//!   typed into its session as a prompt when the session is up so an idle
//!   worker wakes, else left on its durable message log for its next turn.

use std::path::Path;

use shelbi_core::{Column, Error, Host, Machine, Project, WorkspaceSpec};

use crate::session_backend::SessionTarget;

/// A hub-side merge that refused the branch because rebasing it onto its
/// parent (the merge target) conflicted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseConflict {
    /// The subtask's branch.
    pub branch: String,
    /// The branch it merges into (the umbrella's branch).
    pub parent: String,
    /// `origin/<parent>` when the rebase conflicted, if it could be read.
    pub parent_tip: Option<String>,
}

impl RebaseConflict {
    /// The conflict a merge error reports, or `None` for any other failure.
    pub fn from_error(e: &Error) -> Option<Self> {
        match e {
            Error::RebaseConflict {
                branch,
                target,
                target_tip,
            } => Some(Self {
                branch: branch.clone(),
                parent: target.clone(),
                parent_tip: target_tip.clone(),
            }),
            _ => None,
        }
    }

    /// The one-line directive the worker gets. One line because it may be
    /// typed into the worker's prompt, where a newline would submit early.
    ///
    /// `reattached` says whether the hub put the worktree back on the branch;
    /// when it couldn't, the worker is told to check the branch out first.
    /// `marker` is the ready marker the worker writes again when it is done.
    pub fn directive(&self, task_id: &str, reattached: bool, marker: &Path) -> String {
        let RebaseConflict {
            branch,
            parent,
            parent_tip,
        } = self;
        let moved = match parent_tip.as_deref() {
            Some(tip) => format!("moved to `{}`", short_sha(tip)),
            None => "moved".to_string(),
        };
        let checkout = if reattached {
            format!("Your worktree is back on `{branch}`.")
        } else {
            format!("First run `git checkout {branch}` (the handoff detached your worktree).")
        };
        let dir = marker
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map_or_else(|| ".".into(), |d| d.to_string_lossy().into_owned());
        let marker = marker.to_string_lossy();
        let tmp = format!("{marker}.tmp");
        format!(
            "Shelbi could not merge `{task_id}`: its parent branch `{parent}` {moved} since you \
             last rebased, and rebasing `{branch}` onto it conflicts. The task is still in \
             progress and its ready marker was cleared. {checkout} Run `git fetch origin && \
             git rebase origin/{parent}`, resolve the conflicts, re-run your checks, push with \
             `git push --force-with-lease origin {branch}`, then write the ready marker again: \
             mkdir -p {dir} && printf '%s\\n' {task_id} > {tmp} && mv {tmp} {marker}"
        )
    }
}

/// Short form of a commit SHA for prose.
fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Hand a subtask whose merge hit a [`RebaseConflict`] back to the worker
/// assigned to it. See the module docs for what it does and why. `marker` is
/// the ready marker the handoff read; `detail` is the merge error's text.
#[allow(clippy::too_many_arguments)]
pub fn hand_back(
    project: &Project,
    workspace: &WorkspaceSpec,
    machine: &Machine,
    host: &Host,
    addr: &SessionTarget,
    marker: &Path,
    task_id: &str,
    conflict: &RebaseConflict,
    detail: &str,
) {
    if let Err(e) = shelbi_state::append_merge_conflict_event(
        task_id,
        &workspace.name,
        &conflict.parent,
        conflict.parent_tip.as_deref(),
        detail,
    ) {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_merge_conflict_event failed");
    }

    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let reattached =
        crate::workspace::reattach_workspace_worktree(host, &worktree, &conflict.branch);

    // Retrying is pointless until the worker rebases, and harmful while it
    // does: every retry re-runs the handoff's rebase and push and detaches the
    // worktree again. The worker writes the marker again when it is done.
    if let Err(e) = crate::workspace::clear_ready_marker(host, marker) {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "clear_ready_marker after rebase conflict failed; the merge will retry next tick");
    }

    let canonical_marker = crate::workspace::workspace_ready_marker(machine, workspace);
    let body = conflict.directive(task_id, reattached, &canonical_marker);
    deliver(project, workspace, host, addr, &worktree, task_id, body);

    tracing::warn!(
        workspace = %workspace.name,
        task = %task_id,
        branch = %conflict.branch,
        parent = %conflict.parent,
        reattached,
        "subtask merge hit a rebase conflict; handed the task back to its worker",
    );
}

/// Get `body` to the worker serving `task_id` on `workspace`.
///
/// A worker that handed off has usually ended its turn, and its durable
/// message log is only read when a turn ends, so a live session gets the
/// directive as a prompt (the same verified send a job report uses). That send
/// blocks for seconds, so it runs on its own thread. It is dropped if the task
/// moved on by the time the workspace's lock is free, and lands on the durable
/// log instead if it couldn't be confirmed. A session that isn't up (or can't
/// be asked) gets the durable log straight away, which it reads when it
/// resumes.
fn deliver(
    project: &Project,
    workspace: &WorkspaceSpec,
    host: &Host,
    addr: &SessionTarget,
    worktree: &Path,
    task_id: &str,
    body: String,
) {
    let live = matches!(crate::workspace::workspace_pane_alive(host, addr), Ok(true));
    if !live {
        crate::workspace::push_worker_directive(host, worktree, task_id, &body);
        return;
    }

    #[cfg(test)]
    if test_prompts::record(&workspace.name, &body).is_some() {
        return;
    }

    let project_name = project.name.clone();
    let ws = workspace.name.clone();
    let task = task_id.to_string();
    let host = host.clone();
    let worktree = worktree.to_path_buf();
    let send = move || {
        let sent = crate::agent_send::send_to_workspace_if(&project_name, &ws, &body, |p| {
            still_serving(p, &ws, &task)
        });
        match sent {
            Ok(Some(_)) => {}
            Ok(None) => {
                tracing::info!(project = %project_name, workspace = %ws, task = %task, "rebase-conflict directive dropped: the workspace moved on from the task");
            }
            Err(e) => {
                tracing::warn!(project = %project_name, workspace = %ws, task = %task, error = %e, "rebase-conflict directive not confirmed in the session; leaving it on the message log");
                crate::workspace::push_worker_directive(&host, &worktree, &task, &body);
            }
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name(format!("rebase-conflict-{task_id}"))
        .spawn(send)
    {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "no thread to prompt the worker; leaving the directive on its message log");
    }
}

/// Whether `workspace` still serves `task`: it is still assigned and still in
/// progress. A directive for a task that moved on would only confuse whatever
/// the workspace does next.
fn still_serving(project: &Project, workspace: &str, task: &str) -> bool {
    let issue = shelbi_state::issue_store_for_project(project).and_then(|store| store.get(task));
    matches!(
        issue,
        Ok(Some(tf)) if tf.task.assigned_to.as_deref() == Some(workspace)
            && tf.task.column == Column::in_progress()
    )
}

/// Test seam for the live-session path: records the prompt instead of sending
/// it, so a test can see the directive a live worker would have been typed.
#[cfg(test)]
pub(crate) mod test_prompts {
    use std::cell::RefCell;

    thread_local! {
        static PROMPTS: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
    }

    /// Start recording on this thread (replacing anything recorded so far).
    pub(crate) fn capture() {
        PROMPTS.with(|p| *p.borrow_mut() = Some(Vec::new()));
    }

    /// Stop recording and return `(workspace, body)` for each prompt.
    pub(crate) fn take() -> Vec<(String, String)> {
        PROMPTS.with(|p| p.borrow_mut().take()).unwrap_or_default()
    }

    /// `Some(())` when recording, so the caller skips the real send.
    pub(super) fn record(workspace: &str, body: &str) -> Option<()> {
        PROMPTS.with(|p| {
            p.borrow_mut()
                .as_mut()
                .map(|v| v.push((workspace.to_string(), body.to_string())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(tip: Option<&str>) -> RebaseConflict {
        RebaseConflict {
            branch: "jlong/settings-redesign-c06".into(),
            parent: "jlong/settings-redesign".into(),
            parent_tip: tip.map(str::to_string),
        }
    }

    #[test]
    fn only_a_rebase_conflict_error_is_one() {
        let e = Error::RebaseConflict {
            branch: "b".into(),
            target: "p".into(),
            target_tip: Some("abc".into()),
        };
        assert_eq!(
            RebaseConflict::from_error(&e),
            Some(RebaseConflict {
                branch: "b".into(),
                parent: "p".into(),
                parent_tip: Some("abc".into())
            })
        );
        assert_eq!(RebaseConflict::from_error(&Error::Other("rebase conflict".into())), None);
    }

    #[test]
    fn the_directive_names_the_parent_its_tip_and_every_step_on_one_line() {
        let marker = Path::new("/w/wt/hotel/.shelbi/shelbi-ready");
        let body = conflict(Some("0123456789abcdef0123")).directive("c06", true, marker);
        assert!(!body.contains('\n'), "must be one line: {body}");
        for needle in [
            "`jlong/settings-redesign` moved to `0123456789ab`",
            "Your worktree is back on `jlong/settings-redesign-c06`.",
            "git fetch origin && git rebase origin/jlong/settings-redesign",
            "resolve the conflicts",
            "re-run your checks",
            "git push --force-with-lease origin jlong/settings-redesign-c06",
            "mkdir -p /w/wt/hotel/.shelbi && printf '%s\\n' c06 > /w/wt/hotel/.shelbi/shelbi-ready.tmp \
             && mv /w/wt/hotel/.shelbi/shelbi-ready.tmp /w/wt/hotel/.shelbi/shelbi-ready",
        ] {
            assert!(body.contains(needle), "missing {needle:?} in {body}");
        }
    }

    #[test]
    fn a_still_detached_worktree_is_told_to_check_the_branch_out() {
        let body = conflict(None).directive("c06", false, Path::new("/m"));
        assert!(body.contains("`jlong/settings-redesign` moved since"), "{body}");
        assert!(
            body.contains("First run `git checkout jlong/settings-redesign-c06`"),
            "{body}"
        );
    }
}
