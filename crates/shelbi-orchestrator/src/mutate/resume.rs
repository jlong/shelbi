//! `resume`: relaunch the assigned workspace on the issue it is already
//! working, without discarding the in-flight worktree. The recovery counterpart
//! to [`start`](super::start): where a start wipes context (a new pane, a clean
//! branch), a resume is for a worker that stalled or was killed, and gets it
//! going again on the same issue with its commits and uncommitted changes
//! intact (see [`crate::workspace::resume_workspace_on_task`]).
//!
//! It runs in the daemon for more than the per-issue queue. A worker on another
//! machine is told where to report when it is launched, and that address is a
//! forward owned by the *process that launched it*
//! ([`shelbi_state::remote_hub_socket_path`]). Only the daemon is still there to
//! open it again after the SSH connection drops.

use shelbi_core::Column;

use crate::offline::StartedBy;

use super::start::{
    await_launch, dispatch_progress_token, dispatch_reason_with_agent, resolve_active_agent_for_dispatch,
    rollback_and_teardown, rollback_start, LaunchWait, LAUNCH_POLL_INTERVAL,
};
use super::{ensure_workspace_dispatchable, issue_store, load_issue, MutateError, OutputSink, Recheck};

/// One `resume` request.
pub struct ResumeParams<'a> {
    pub project: &'a str,
    pub id: &'a str,
    pub workspace: Option<&'a str>,
    pub reason: Option<&'a str>,
    /// `--take`: claim an issue that isn't the user's on the tracker first.
    pub take: bool,
    /// `--fresh`: a new conversation on the same worktree.
    pub fresh: bool,
}

pub(crate) fn resume(
    params: &ResumeParams<'_>,
    sink: &mut dyn OutputSink,
    recheck: Recheck<'_>,
) -> Result<(), MutateError> {
    let ResumeParams { project, id, workspace: workspace_arg, reason, take, fresh } = *params;

    let project_yaml = shelbi_state::load_project(project).map_err(MutateError::backend)?;
    let store = issue_store(project)?;
    let tf = load_issue(store.as_ref(), id)?;

    // Resolve workspace: explicit --workspace wins; otherwise reuse the issue's
    // existing assignment. A resume without either has nothing to relaunch.
    let workspace_name = workspace_arg
        .map(str::to_string)
        .or_else(|| tf.task.assigned_to.clone())
        .ok_or_else(|| {
            MutateError::Backend(format!(
                "issue `{id}` has no assigned workspace — pass `--workspace NAME` (the \
                 workspace whose worktree holds the in-flight work)"
            ))
        })?;
    let workspace = project_yaml.workspace(&workspace_name).ok_or_else(|| {
        MutateError::Backend(format!(
            "workspace `{workspace_name}` not declared in project `{project}` (known: {})",
            project_yaml
                .workspaces
                .iter()
                .map(|w| w.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;

    // Refuse to clobber a DIFFERENT in-flight issue on the same workspace:
    // resuming onto it would leave two agents racing one worktree.
    ensure_workspace_dispatchable(project, &workspace_name, id)?;

    // The client's view, checked before the first write (the claim).
    recheck()?;

    // The same ownership gate as `start`: on a remote tracker, resume only an
    // issue assigned to the user (or claim it first on an explicit `--take`).
    let claim = shelbi_state::ownership::ensure_owned_for_dispatch(
        project,
        &project_yaml.issue_tracker,
        store.as_ref(),
        &tf,
        take,
    )
    .map_err(MutateError::Backend)?;
    if let shelbi_state::ownership::Claim::Took { login } = claim {
        sink.out(&format!("✓ took {id}: assigned to @{login} on the issue tracker"));
    }

    // Resolve the branch WITHOUT cutting or resetting it: the branch already
    // exists (the worker created + committed on it). A `produces: result`
    // issue has none; its worktree is the base, detached.
    let workflow = shelbi_state::load_task_workflow(project, &project_yaml, &tf.task)
        .map_err(MutateError::backend)?;
    let checkout = crate::branch::checkout_for_task(&project_yaml, &workflow, &tf.task)
        .map_err(MutateError::backend)?;
    let agent_name = resolve_active_agent_for_dispatch(project, &tf.task, sink)?;

    // Restore `in_progress` if the card drifted out of it (a killed worker
    // whose card someone moved back). Persist BEFORE the relaunch, as `start`
    // does. `original` snapshots the pre-move frontmatter for the rollback.
    let original = tf.task.clone();
    let prev_column = tf.task.column.clone();
    let moved_into_progress = prev_column != Column::in_progress();
    if moved_into_progress {
        store
            .move_status(id, &Column::in_progress(), reason.unwrap_or("user:cli"))
            .map_err(MutateError::backend)?;
    }
    store
        .set_fields(
            id,
            shelbi_state::IssueFields {
                assigned_to: Some(Some(workspace_name.clone())),
                branch: checkout.branch().map(|b| Some(b.to_string())),
                ..Default::default()
            },
        )
        .map_err(MutateError::backend)?;

    let on = match &checkout {
        crate::branch::Checkout::Branch(b) => format!("branch: {b}"),
        crate::branch::Checkout::Detached { base } => format!("no branch, {base} detached"),
        crate::branch::Checkout::NoGit => "no Git".to_string(),
    };
    sink.out(&format!("→ resuming {workspace_name} on {id} ({on}, agent: {agent_name})"));

    // On a thread of its own and bounded like `start`'s, so a launch stuck on
    // git or ssh can't hold the issue's lock, or the daemon's shutdown, forever.
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let (project, workspace, task) = (project_yaml.clone(), workspace.clone(), tf.task.clone());
        let (checkout, body, agent) = (checkout.clone(), tf.body.clone(), agent_name.clone());
        std::thread::spawn(move || {
            let spec = crate::workspace::StartSpec {
                project: &project,
                workspace: &workspace,
                task_id: &task.id,
                checkout: &checkout,
                task_body: &body,
                agent: Some(agent.as_str()),
                launch_override: task.launch.as_ref(),
                // Without `--fresh`, the stranded session coming back.
                fresh_dispatch: fresh,
                started_by: StartedBy::User,
            };
            let _ = tx.send(if fresh {
                crate::workspace::relaunch_workspace_fresh(spec, "manual")
            } else {
                crate::workspace::resume_workspace_on_task(spec, shelbi_state::ResumeReason::Manual)
            });
        });
    }
    let deadline = crate::workspace::launch_timeout();
    let launched = match await_launch(&rx, deadline, LAUNCH_POLL_INTERVAL, || {
        dispatch_progress_token(project, id, &workspace_name)
    }) {
        LaunchWait::Completed(addr) => Ok(addr),
        LaunchWait::SpawnFailed(e) => Err(e.to_string()),
        LaunchWait::Panicked => Err("the launch ended unexpectedly before reporting a result".to_string()),
        LaunchWait::IdleTimeout => {
            // The abandoned launch stands down at its next check instead of
            // starting an agent later (`rt-daemon-cancellation`).
            crate::cancel::bump_workspace(project, &workspace_name);
            // A card going back must not leave an agent half started behind it.
            if moved_into_progress {
                rollback_and_teardown(
                    project, &project_yaml, workspace, &original, &tf.body, prev_column.clone(), id, sink,
                );
            }
            return Err(MutateError::Backend(format!(
                "resuming workspace: `{workspace_name}` on `{id}` timed out after {}s with no \
                 completion signal. The launch likely blocked on git/ssh or a stale lock; check the \
                 workspace, then resume it again.",
                deadline.as_secs(),
            )));
        }
    };
    let addr = match launched {
        Ok(addr) => addr,
        Err(e) => {
            // Roll the card back only if we moved it: a resume of an
            // already-in-progress issue left the board untouched.
            if moved_into_progress {
                if let Err(re) = rollback_start(project, &original, &tf.body, prev_column.clone()) {
                    sink.warn(&format!(
                        "warning: `{id}` was restored to in_progress but the resume failed and \
                         the rollback also failed ({re}); run `shelbi issue move {id} --to \
                         {prev_column}` to recover"
                    ));
                }
            }
            return Err(MutateError::Backend(format!("resuming workspace: {e}")));
        }
    };

    // Only a card we actually moved records a dispatch event: a resume of an
    // already-in-progress issue leaves no misleading transition line.
    if moved_into_progress {
        let dispatched_reason = dispatch_reason_with_agent(reason.unwrap_or("user:cli:resume"), &agent_name);
        let workflow = shelbi_state::resolve_task_workflow_name(&project_yaml, &tf.task);
        if let Err(e) = shelbi_state::append_task_event(
            project,
            id,
            workflow,
            prev_column.clone(),
            Column::in_progress(),
            &dispatched_reason,
        ) {
            sink.warn(&format!("warning: append_task_event failed: {e}"));
        }
        if let Err(e) = shelbi_state::record_zen_user_move(
            project,
            id,
            &prev_column,
            &Column::in_progress(),
            &dispatched_reason,
        ) {
            sink.warn(&format!("warning: saving Zen's record of the move failed: {e}"));
        }
    }

    sink.out(&format!("✓ {id} resumed on {workspace_name} ({})", addr.label()));
    Ok(())
}
