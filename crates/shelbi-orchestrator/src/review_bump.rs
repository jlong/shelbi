//! Bump a queued review issue onto a review workspace that is already serving
//! another one (`bump-queued-review`).
//!
//! The user picks a review workspace for a Queued for review issue. A free one
//! loads at once ([`crate::load::load_review_task`]). An occupied one is a
//! *bump*: the issue it serves goes back to Queued for review (still in the
//! Review column, neither accepted nor rejected) and the bumped issue loads
//! there. A bump never tears down a review agent mid-turn:
//!
//! - [`request_bump`] (the daemon's `ReviewSessionOp::Bump`) swaps at once
//!   when the workspace's agent is idle, and otherwise records a pending bump
//!   ([`shelbi_state::review_bumps`]) and returns [`BumpOutcome::Waiting`].
//! - [`advance_review_bumps`] (every supervisor tick, before the review
//!   auto-loader) completes a pending bump once the agent has read idle on two
//!   ticks running, loads straight away when the slot frees up or the issue
//!   it waited on leaves Review, and drops it quietly when the bumped issue
//!   leaves Review. A failure stays on the record for the clients to show.
//! - [`cancel_bump`] (`ReviewSessionOp::CancelBump`) drops the wait, changing
//!   nothing else.
//!
//! The hub owns the wait, so it survives closing the window. The swap itself
//! is [`crate::load`]'s eviction and load under one hold of the review-load
//! lock, the same as `load_review_task_evicting`.

use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use shelbi_core::{Column, Error, Project, Result, WorkspaceSpec};
use shelbi_state::review_bumps::{self, Displaced};
use shelbi_state::{IssueFile, ReviewBump};

use crate::load;
use crate::offline::StartedBy;
use crate::poller::{sample_agent_turn, AgentTurn};

/// How many supervisor ticks running a waited-on agent must read idle before
/// the swap: one reading can be a mid-repaint frame that missed the busy
/// footer, and a swap tears the agent's session down.
pub const IDLE_TICKS: u32 = 2;

/// The pause between the two readings [`request_bump`] takes before it swaps
/// at once, for the same reason.
const RESAMPLE: Duration = Duration::from_millis(400);

/// How a bump request landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BumpOutcome {
    /// The issue is loading on the workspace now. `evicted` is the issue that
    /// went back to Queued for review, if one was there.
    Loaded {
        evicted: Option<String>,
        displaced: Displaced,
    },
    /// The workspace's agent is mid-turn: the swap waits for it.
    Waiting { displaced: Displaced },
}

/// Bump queued issue `task_id` onto review workspace `workspace_name`: swap at
/// once when its agent is idle or the slot is free, else wait (see the module
/// docs). Blocking: a swap checks out and boots the review.
pub fn request_bump(project_name: &str, task_id: &str, workspace_name: &str) -> Result<BumpOutcome> {
    request_bump_with(project_name, task_id, workspace_name, &mut |project, ws, task| {
        let first = sample_agent_turn(project, ws, Some(task));
        if !first.can_swap() {
            return first;
        }
        std::thread::sleep(RESAMPLE);
        sample_agent_turn(project, ws, Some(task))
    })
}

/// [`request_bump`] with the agent sample injected (tests).
pub(crate) fn request_bump_with(
    project_name: &str,
    task_id: &str,
    workspace_name: &str,
    sample: &mut dyn FnMut(&Project, &WorkspaceSpec, &str) -> AgentTurn,
) -> Result<BumpOutcome> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    load::check_user_load(project_name, task_id, workspace_name)?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    let project = shelbi_state::load_project(project_name)?;
    let ws = review_workspace(&project, workspace_name)
        .ok_or_else(|| Error::Other(not_a_review_workspace(workspace_name)))?;
    let board = load::overlay_resolved_board(&project)?;
    let task = board
        .iter()
        .find(|tf| tf.task.id == task_id && tf.task.column == Column::review())
        .ok_or_else(|| Error::Other(format!("`{task_id}` is no longer in Review")))?;
    if let Some(slot) = review_slot_of(&project, task) {
        return Err(Error::Other(format!("`{task_id}` is already loaded on `{slot}`")));
    }
    let occupant = occupant_of(&board, workspace_name, task_id);

    let swap_now = match occupant {
        None => true,
        Some(occ) => sample(&project, &ws, &occ.task.id).can_swap(),
    };
    if swap_now {
        let evicted = load::evict_review_slot_locked(project_name, workspace_name, task_id)?;
        let _ = shelbi_state::append_dispatch_event(
            project_name,
            task_id,
            workspace_name,
            "review-load",
            "bumping onto review slot",
        );
        load::load_review_task_locked(project_name, task_id, workspace_name, StartedBy::User)?;
        // It loaded: it replaces the workspace's pending bump and any other
        // wait of this issue.
        let displaced = Displaced {
            same_workspace: review_bumps::take_review_bump(project_name, workspace_name)?
                .filter(|b| b.task_id != task_id),
            same_issue: review_bumps::take_review_bumps_of(project_name, task_id)?.into_iter().next(),
        };
        return Ok(BumpOutcome::Loaded { evicted, displaced });
    }

    let occ = occupant.expect("an occupant when not swapping");
    let displaced = review_bumps::put_review_bump(
        project_name,
        ReviewBump {
            workspace: workspace_name.to_string(),
            task_id: task_id.to_string(),
            title: task.task.title.clone(),
            waiting_for: Some(occ.task.id.clone()),
            waiting_for_title: Some(occ.task.title.clone()),
            requested_at: Utc::now(),
            error: None,
        },
    )?;
    let _ = shelbi_state::append_dispatch_event(
        project_name,
        task_id,
        workspace_name,
        "review-bump-waiting",
        &format!("waiting for {} to finish its turn", occ.task.id),
    );
    Ok(BumpOutcome::Waiting { displaced })
}

/// Stop the wait on `workspace_name`, if it is `task_id`'s (or dismiss its
/// failure). Changes nothing else. Returns the dropped bump.
pub fn cancel_bump(project_name: &str, task_id: &str, workspace_name: &str) -> Result<Option<ReviewBump>> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    let pending = review_bumps::review_bumps(project_name)?;
    match pending.get(workspace_name) {
        Some(b) if b.task_id == task_id => review_bumps::take_review_bump(project_name, workspace_name),
        _ => Ok(None),
    }
}

/// What one supervisor tick did with a pending bump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BumpDone {
    /// Loaded onto its workspace.
    Loaded { task_id: String, workspace: String },
    /// Dropped: the bumped issue left Review (or loaded elsewhere).
    Dropped { task_id: String, workspace: String },
    /// The swap failed; the record now says why.
    Failed { task_id: String, workspace: String },
}

/// Work every pending bump of `project_name` once: the poller's pass, run on
/// each supervisor tick before the review auto-loader (so a slot freed for a
/// bump goes to it). `idle_ticks` holds each workspace's run of idle readings
/// across ticks ([`IDLE_TICKS`]); it lives in the poller, so a restart only
/// restarts the count.
pub fn advance_review_bumps(project_name: &str, idle_ticks: &mut HashMap<String, u32>) -> Result<Vec<BumpDone>> {
    advance_review_bumps_with(project_name, idle_ticks, &mut |project, ws, task| {
        sample_agent_turn(project, ws, Some(task))
    })
}

/// [`advance_review_bumps`] with the agent sample injected (tests).
pub(crate) fn advance_review_bumps_with(
    project_name: &str,
    idle_ticks: &mut HashMap<String, u32>,
    sample: &mut dyn FnMut(&Project, &WorkspaceSpec, &str) -> AgentTurn,
) -> Result<Vec<BumpDone>> {
    // Cheap check first: no bumps, no lock and no board read.
    if review_bumps::review_bumps(project_name)?.values().all(|b| !b.is_waiting()) {
        idle_ticks.clear();
        return Ok(Vec::new());
    }
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    let project = shelbi_state::load_project(project_name)?;
    // A swap evicts an issue: never off a stale read (the rule the reapers and
    // the auto-loader follow). Wait for a warm board.
    let mut board = match shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)? {
        shelbi_state::BoardState::Warm(board) => board,
        shelbi_state::BoardState::Stale(_) | shelbi_state::BoardState::Cold => return Ok(Vec::new()),
    };
    shelbi_state::fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);

    let bumps = review_bumps::review_bumps(project_name)?;
    idle_ticks.retain(|ws, _| bumps.get(ws).is_some_and(ReviewBump::is_waiting));
    let mut done = Vec::new();
    for bump in bumps.into_values().filter(ReviewBump::is_waiting) {
        let ws = review_workspace(&project, &bump.workspace);
        let facts = match &ws {
            None => BumpFacts {
                workspace: bump.workspace.clone(),
                workspace_ok: false,
                ..BumpFacts::default()
            },
            Some(ws) => {
                let occupant = occupant_of(&board, &ws.name, &bump.task_id);
                let turn = occupant.map(|occ| sample(&project, ws, &occ.task.id));
                BumpFacts {
                    workspace: ws.name.clone(),
                    workspace_ok: true,
                    queued: board.iter().any(|tf| {
                        tf.task.id == bump.task_id
                            && tf.task.column == Column::review()
                            && review_slot_of(&project, tf).is_none()
                    }),
                    occupant: occupant.map(|o| (o.task.id.clone(), o.task.title.clone())),
                    other_busy: occupant.is_none()
                        && load::review_slot_busy_with_other(project_name, &ws.name, &bump.task_id)?,
                    turn,
                    idle_ticks: idle_ticks.get(&ws.name).copied().unwrap_or(0),
                }
            }
        };
        let step = plan_bump(&facts);
        let task_id = bump.task_id.clone();
        let workspace = bump.workspace.clone();
        match step {
            BumpStep::Drop => {
                review_bumps::take_review_bump(project_name, &workspace)?;
                idle_ticks.remove(&workspace);
                done.push(BumpDone::Dropped { task_id, workspace });
            }
            BumpStep::Fail(why) => {
                fail(project_name, &bump, why)?;
                idle_ticks.remove(&workspace);
                done.push(BumpDone::Failed { task_id, workspace });
            }
            BumpStep::Wait { idle_ticks: n } => {
                idle_ticks.insert(workspace.clone(), n);
                // Note the issue it waits on now: a slot can change hands
                // while it waits (a manual load once the old one left).
                let occ = facts.occupant.clone();
                if occ.as_ref().map(|o| &o.0) != bump.waiting_for.as_ref() && occ.is_some() {
                    let mut moved = bump.clone();
                    moved.waiting_for = occ.as_ref().map(|o| o.0.clone());
                    moved.waiting_for_title = occ.map(|o| o.1);
                    review_bumps::update_review_bump(project_name, &moved)?;
                }
            }
            BumpStep::Load => {
                idle_ticks.remove(&workspace);
                let loaded = load::evict_review_slot_locked(project_name, &workspace, &task_id).and_then(|_| {
                    let _ = shelbi_state::append_dispatch_event(
                        project_name,
                        &task_id,
                        &workspace,
                        "review-load",
                        "bumping onto review slot now its agent is idle",
                    );
                    load::load_review_task_locked(project_name, &task_id, &workspace, StartedBy::User)
                });
                match loaded {
                    Ok(_) => {
                        review_bumps::take_review_bump(project_name, &workspace)?;
                        done.push(BumpDone::Loaded { task_id, workspace });
                    }
                    // The machine went offline: not the swap's failure. Try
                    // again when it answers.
                    Err(Error::MachineOffline(why)) => {
                        tracing::debug!(project = %project_name, task = %task_id, "review bump put off: {why}");
                    }
                    Err(e) => {
                        fail(project_name, &bump, format!("Couldn't load it onto {workspace}: {e}"))?;
                        done.push(BumpDone::Failed { task_id, workspace });
                    }
                }
            }
        }
    }
    Ok(done)
}

/// Record a bump's failure on its record and in `events.log`.
fn fail(project_name: &str, bump: &ReviewBump, why: String) -> Result<()> {
    let _ = shelbi_state::append_dispatch_event(
        project_name,
        &bump.task_id,
        &bump.workspace,
        "review-bump-failed",
        &why,
    );
    let mut failed = bump.clone();
    failed.error = Some(why);
    review_bumps::update_review_bump(project_name, &failed)
}

/// What [`plan_bump`] decides on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BumpFacts {
    /// The bump's workspace.
    workspace: String,
    /// The workspace is still a declared review workspace.
    workspace_ok: bool,
    /// The bumped issue is still in Review and on no review slot.
    queued: bool,
    /// The Review issue loaded on the workspace now: `(id, title)`.
    occupant: Option<(String, String)>,
    /// With no Review occupant, the slot still holds other live work.
    other_busy: bool,
    /// The occupant's agent, sampled this tick.
    turn: Option<AgentTurn>,
    /// Idle readings in a row before this tick.
    idle_ticks: u32,
}

/// What to do with one pending bump this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BumpStep {
    /// The bumped issue left Review: cancel quietly.
    Drop,
    /// Can't happen any more; say why.
    Fail(String),
    /// Keep waiting, with this many idle readings in a row.
    Wait { idle_ticks: u32 },
    /// Swap now (evicting the occupant, if any).
    Load,
}

/// The pure decision for one pending bump.
pub(crate) fn plan_bump(f: &BumpFacts) -> BumpStep {
    if !f.workspace_ok {
        return BumpStep::Fail(format!(
            "{} is no longer a review workspace. Pick another one from Queued for review.",
            f.workspace
        ));
    }
    if !f.queued {
        return BumpStep::Drop;
    }
    match (&f.occupant, f.turn) {
        // The slot freed up, or the issue it waited on left Review.
        (None, _) if !f.other_busy => BumpStep::Load,
        (None, _) => BumpStep::Wait { idle_ticks: 0 },
        (Some(_), Some(turn)) if turn.can_swap() => {
            let n = f.idle_ticks + 1;
            if turn == AgentTurn::Gone || n >= IDLE_TICKS {
                BumpStep::Load
            } else {
                BumpStep::Wait { idle_ticks: n }
            }
        }
        (Some(_), _) => BumpStep::Wait { idle_ticks: 0 },
    }
}

/// `workspace_name` when it is a declared review workspace.
fn review_workspace(project: &Project, workspace_name: &str) -> Option<WorkspaceSpec> {
    project
        .workspace(workspace_name)
        .filter(|w| project.effective_tags(w).contains("review"))
        .cloned()
}

/// The review workspace `tf` is loaded on, if any.
fn review_slot_of(project: &Project, tf: &IssueFile) -> Option<String> {
    tf.task
        .assigned_to
        .as_deref()
        .and_then(|name| review_workspace(project, name))
        .map(|w| w.name)
}

/// The Review issue (other than `keep`) loaded on `workspace`.
fn occupant_of<'a>(board: &'a [IssueFile], workspace: &str, keep: &str) -> Option<&'a IssueFile> {
    board.iter().find(|tf| {
        tf.task.column == Column::review()
            && tf.task.id != keep
            && tf.task.assigned_to.as_deref() == Some(workspace)
    })
}

/// The request's "slot went away" refusal.
fn not_a_review_workspace(workspace: &str) -> String {
    format!("`{workspace}` is not a declared review workspace")
}

#[cfg(test)]
#[path = "review_bump_tests.rs"]
mod tests;
