//! Generic task-load onto a tag-matched workspace.
//!
//! The workspace-neutral replacement for the retired review-specific load
//! path: given a task, resolve the status it currently sits in, take that
//! status's **required tags**, and load the task onto a free workspace whose
//! [effective tags](shelbi_core::Project::effective_tags) are a superset of
//! them — then dispatch the status's `agent:` there. Nothing here branches on
//! the name "review"; a status that declares `tags: [review]` routes to
//! `review`-tagged workspaces purely by the generic superset query.
//!
//! Serving is a separate concern: it comes from the status's enter-transition
//! `run:` / `ready:` commands (Phase 1), fired when the task moves into the
//! status — not from this loader.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use shelbi_core::{Column, Error, Project, Result, Issue, WorkspaceSpec, Workflow};
use shelbi_state::{IssueFile, ReviewLoadFailure};

use crate::branch;
use crate::offline::{check_before_start, refuse_if_not_ready, StartedBy};
use crate::supervision::{BASE_BACKOFF, CRASH_LOOP_WINDOW, MAX_RESTARTS_IN_WINDOW};
use crate::workspace::{start_workspace_on_task, StartSpec};

/// The cards with a live worker on their slot ([`shelbi_state::SlotOccupancy::is_busy`]),
/// in board order: what the review-slot picker lists as each slot's occupant.
fn active_board(project: &Project) -> Result<Vec<IssueFile>> {
    let occupancy = shelbi_state::BoardOccupancy::read(project)?;
    Ok(occupancy
        .working()
        .chain(occupancy.serving())
        .cloned()
        .collect())
}

/// Read `project`'s open board and resolve every card's `assigned_to` from the
/// authoritative local assignment overlay before returning it.
///
/// The daemon-owned `board-index.json`'s `assigned_to` is a *publish-time* fold
/// of that overlay, so it lags a fresh (review) load: the load writes the new
/// slot to the overlay immediately, but an overlay write never bumps a GitHub
/// `updatedAt` and a parked / rate-limit-throttled daemon stops re-publishing
/// entirely, so the index keeps naming the slot that previously owned the card
/// (the dev slot that built it). A loader that decided occupancy from the index
/// alone then read a just-served review slot as free and re-dispatched onto it
/// every supervisor tick. Every occupancy / "is this task still queued?"
/// decision in this module reads through here (the `BoardState`-gated autoloader
/// read folds the overlay inline, for the same reason) so none of them mistake
/// a just-loaded slot for free. The overlay is authoritative — an id with no
/// marker resolves to no owner — and the direct store `get`/`list` paths already
/// apply it, so this only normalizes the index path to match. A no-op for a
/// local (`file_system`) backend, whose `assigned_to` lives authoritatively in
/// the card frontmatter the board was read from.
pub(crate) fn overlay_resolved_board(project: &Project) -> Result<Vec<IssueFile>> {
    let mut board =
        shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)?.into_issues();
    shelbi_state::fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);
    Ok(board)
}

/// Load `task_id` onto a free workspace whose effective tags satisfy the
/// task's current status's required tags, dispatching that status's agent.
/// Returns the tmux target (`session:window`) of the pane the caller should
/// focus.
///
/// The workspace is chosen by:
/// 1. reusing the slot this task is already assigned to, if it still matches;
/// 2. otherwise the first free (not holding another active task) matching
///    workspace in declaration order.
///
/// Fails when no declared workspace matches the required tags, or when every
/// matching workspace is busy. The assignment is persisted before dispatch and
/// rolled back if the dispatch fails, so a failed load never strands the card
/// pinned to a workspace that isn't running.
pub fn load_task_by_id(project_name: &str, task_id: &str) -> Result<String> {
    // Review activation persists assignment/branch and starts a workspace.
    // Both sidebar and palette converge here, so keep the mismatch guard at
    // this shared boundary rather than relying on every UI surface to remember.
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;

    // Resolve the status the task currently sits in and its routing tags +
    // agent. A missing/invalid workflow falls back to the built-in default
    // (no required tags → any free workspace), so a transient config typo
    // doesn't wedge the load.
    let workflow = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .unwrap_or_else(|_| shelbi_core::default_workflow());
    let status_id = tf.task.column.as_str();
    let status = workflow.status(status_id);
    let required: BTreeSet<String> = status
        .map(|s| s.tags.iter().cloned().collect())
        .unwrap_or_default();
    let agent = status.and_then(|s| s.agent.clone());

    let candidates = project.workspaces_matching(&required);
    if candidates.is_empty() {
        return Err(Error::Other(format!(
            "no workspace matches the tags {required:?} required by status \
             `{status_id}` — declare one (e.g. `tags: {required:?}`) or drop the \
             requirement from the workflow status"
        )));
    }

    // Busy = holding some *other* active or handoff task. A status with no tags
    // can put a review on a dev slot, so a handoff card's slot stays off limits
    // here even though a dev dispatch may reuse it. Read from the daemon-owned
    // index, not the backend (§5).
    let busy = shelbi_state::BoardOccupancy::read(&project)?.claimed_slots(Some(task_id));

    let chosen = candidates
        .iter()
        .find(|w| tf.task.assigned_to.as_deref() == Some(w.name.as_str()))
        .or_else(|| candidates.iter().find(|w| !busy.contains(w.name.as_str())))
        .ok_or_else(|| {
            Error::Other(format!(
                "every workspace matching {required:?} is busy — free one or wait"
            ))
        })?;
    let ws = (*chosen).clone();
    check_before_start(&project, &ws, task_id, StartedBy::User, &mut |_| {})?;

    // A load starts a new session, even on the slot the issue already names
    // (a bounced issue coming back to its workspace).
    dispatch_task_onto(project_name, &project, &workflow, tf, &ws, agent, true, StartedBy::User)
}

/// Idle `review`-tagged workspaces for `project_name`, in declaration order.
///
/// "Idle" = not [`shelbi_state::SlotOccupancy::is_busy`]. The sidebar's "Load
/// onto a review workspace?" confirm dialog reads this to pick the slot it will
/// load onto, and to report "none free" when every review slot is busy.
pub fn free_review_workspaces(project_name: &str) -> Result<Vec<WorkspaceSpec>> {
    let project = shelbi_state::load_project(project_name)?;
    let review_tag: BTreeSet<String> = std::iter::once("review".to_string()).collect();
    let busy = shelbi_state::BoardOccupancy::read(&project)?.busy_slots(None);
    Ok(project
        .workspaces_matching(&review_tag)
        .into_iter()
        .filter(|w| !busy.contains(w.name.as_str()))
        .cloned()
        .collect())
}

/// One review-tagged workspace and the active task (if any) loaded on it;
/// the type lives in `shelbi_app::source` so a project source can return it.
pub use shelbi_app::source::{ReviewSlot, ReviewSlotOccupant};

/// Every `review`-tagged workspace for `project_name`, in declaration order,
/// each paired with the active task currently loaded on it (`None` when free).
///
/// The picker/confirm dialog's data source: unlike [`free_review_workspaces`]
/// it lists occupied slots too, so a human can deliberately reuse one (evicting
/// its current task back to the queue). "Occupied" is the same occupancy the
/// busy check reads, so the two never disagree.
///
/// Each occupant carries whether its review agent is mid-turn, sampled off its
/// pane now (a serving slot's `status.yaml` reads `serving` either way), and
/// each slot the issue a pending bump waits to load there: the bump picker
/// shows both.
pub fn review_slots(project_name: &str) -> Result<Vec<ReviewSlot>> {
    let project = shelbi_state::load_project(project_name)?;
    let active = active_board(&project)?;
    let mut slots = review_slots_from(&project, &active);
    let bumps = shelbi_state::review_bumps::review_bumps(project_name).unwrap_or_default();
    for slot in &mut slots {
        slot.pending = bumps
            .get(&slot.name)
            .filter(|b| b.is_waiting())
            .map(|b| if b.title.is_empty() { b.task_id.clone() } else { b.title.clone() });
        let Some(occupant) = slot.occupant.as_mut() else {
            continue;
        };
        if let Some(ws) = project.workspace(&slot.name) {
            let turn = crate::poller::sample_agent_turn(&project, ws, Some(&occupant.task_id));
            occupant.busy = Some(!turn.can_swap());
        }
    }
    Ok(slots)
}

/// Pure slot enumeration for [`review_slots`]: map each `review`-tagged
/// workspace (declaration order) to the active task assigned to it. Split out
/// with no I/O so the free/occupied labeling is unit-testable on in-memory
/// fixtures.
fn review_slots_from(project: &Project, active: &[IssueFile]) -> Vec<ReviewSlot> {
    let review_tag: BTreeSet<String> = std::iter::once("review".to_string()).collect();
    project
        .workspaces_matching(&review_tag)
        .into_iter()
        .map(|w| ReviewSlot {
            name: w.name.clone(),
            occupant: active
                .iter()
                .find(|tf| tf.task.assigned_to.as_deref() == Some(w.name.as_str()))
                .map(|tf| ReviewSlotOccupant {
                    task_id: tf.task.id.clone(),
                    title: tf.task.title.clone(),
                    busy: None,
                }),
            pending: None,
        })
        .collect()
}

/// Load a Queued-for-Review task onto a *specific* review workspace.
///
/// The workspace-targeted counterpart to [`load_task_by_id`]: the caller (the
/// sidebar's confirm dialog) has already picked a free `review`-tagged slot
/// from [`free_review_workspaces`], so this never consults — and never
/// re-seeds — the task's dev `assigned_to`. That distinction is the whole
/// point. A handoff task sitting in Review still carries the dev workspace
/// that built it in `assigned_to`; the generic loader's "reuse the assigned
/// slot" step would bounce it straight back to that dev pane. Here the target
/// is explicit, so the dev workspace is never a candidate.
///
/// Validates that `workspace_name` is a declared `review`-tagged slot, then
/// reassigns the task, resolves the branch, and dispatches the status's agent
/// — persisting the assignment before dispatch and rolling it back on failure,
/// exactly as [`load_task_by_id`] does.
pub fn load_review_task(project_name: &str, task_id: &str, workspace_name: &str) -> Result<String> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    check_user_load(project_name, task_id, workspace_name)?;
    // Serialize the claim against the daemon auto-loader and any other manual
    // load so two evaluations can't load two tasks onto one slot (or this task
    // onto two). The guards inside the locked body then reject a slot already
    // taken, or a task already serving elsewhere, that a race snuck in.
    let _guard = shelbi_state::lock_review_load(project_name)?;
    load_review_task_locked(project_name, task_id, workspace_name, StartedBy::User)
}

/// A load the user asked for, checked before the review-load lock is taken
/// (an offline machine can take 10 seconds not to answer) and before anything
/// is evicted for it.
pub(crate) fn check_user_load(project_name: &str, task_id: &str, workspace_name: &str) -> Result<()> {
    let project = shelbi_state::load_project(project_name)?;
    match project.workspace(workspace_name) {
        Some(ws) => check_before_start(&project, ws, task_id, StartedBy::User, &mut |_| {}),
        // The load itself says so.
        None => Ok(()),
    }
}

/// Relaunch the review session `workspace_name` is running for `task_id` (a
/// provider switch): [`load_review_task`], except that the slot's live session
/// is replaced instead of being taken as already serving.
pub(crate) fn relaunch_review_task(project_name: &str, task_id: &str, workspace_name: &str) -> Result<String> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    check_user_load(project_name, task_id, workspace_name)?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    load_review_task_onto(project_name, task_id, workspace_name, StartedBy::User, LiveSession::Replace)
}

/// Resume a stranded review slot: re-load `task_id` onto the `workspace_name`
/// it's still assigned to, **only if the slot is still dead** once the
/// review-load lock is held. Returns `Ok(None)` when it found the slot alive and
/// did nothing, and `Ok(Some(target))` when it relaunched.
///
/// This is the poller's resume entry point, and the recheck under the lock is
/// the point. A review load persists the slot assignment *before* it spawns the
/// pane, and the checkout / deploy in between takes seconds. A resume pass that
/// ticks in that window sees "assigned, no window", reads it as stranded, and
/// blocks on the lock behind the in-flight load. Once that load returns, an
/// unguarded resume would kill the freshly booted pane and dispatch again. That
/// was the repeated seed delivery and mid-load respawn seen when a load followed
/// an orphan reap.
pub fn resume_review_task(
    project_name: &str,
    task_id: &str,
    workspace_name: &str,
) -> Result<Option<String>> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    let project = shelbi_state::load_project(project_name)?;
    let ws = project
        .workspace(workspace_name)
        .cloned()
        .ok_or_else(|| Error::Other(format!("unknown workspace `{workspace_name}`")))?;
    let machine = project
        .machine(&ws.machine)
        .ok_or_else(|| Error::UnknownMachine(ws.machine.clone()))?;
    let addr = crate::workspace::workspace_target(&project, &ws)?;
    // A probe error reads as alive, matching the resume pass's own gate: never
    // clobber a pane we can't prove is gone.
    if crate::workspace::workspace_slot_alive(&machine.host(), &addr).unwrap_or(true) {
        return Ok(None);
    }
    load_review_task_locked(project_name, task_id, workspace_name, StartedBy::Shelbi).map(Some)
}

/// Load `task_id` onto `workspace_name`, first **evicting** whatever other task
/// currently occupies that review slot back to the review queue.
///
/// The reuse-an-occupied-slot counterpart to [`load_review_task`]: the sidebar
/// picker lets a human target a slot already serving another task, so this
/// clears the occupant (un-serves it and drops its review-slot assignment, so
/// it re-appears as Queued/Pending — not accepted or rejected) *before* the
/// [`load_review_task_locked`] busy guard would otherwise reject the slot. Both
/// the eviction and the load run under one hold of the review-load lock, so no
/// concurrent claim can slip a third task onto the freed slot in between.
///
/// A no-op eviction (the slot is free, or already holds `task_id` itself — the
/// same-slot resume case) leaves this identical to [`load_review_task`], which
/// is why the non-evicting callers can route through it unchanged.
pub fn load_review_task_evicting(
    project_name: &str,
    task_id: &str,
    workspace_name: &str,
) -> Result<String> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    check_user_load(project_name, task_id, workspace_name)?;
    let _guard = shelbi_state::lock_review_load(project_name)?;
    evict_review_slot_locked(project_name, workspace_name, task_id)?;
    load_review_task_locked(project_name, task_id, workspace_name, StartedBy::User)
}

/// Return whatever review-column task currently occupies `workspace_name`
/// (other than `keep`) to the review queue, so the caller can load a new task
/// onto the freed slot. Returns the evicted task's id, or `None` when the slot
/// is free / already holds `keep`.
///
/// "Return to the queue" mirrors how a review slot is otherwise cleared: tear
/// the serving session down ([`crate::review_ui::close_review_window`], the
/// same close the accept path uses) and drop the task's review-slot
/// `assigned_to` so [`crate::load`]'s split reads it as Queued/Pending again.
/// The task stays in the Review column — it is neither accepted nor rejected,
/// just un-loaded. The teardown is best-effort (a missing/dead window must not
/// block the eviction's authoritative board change); the assignment clear is
/// not. Runs with the review-load lock already held (see
/// [`load_review_task_evicting`]).
pub(crate) fn evict_review_slot_locked(
    project_name: &str,
    workspace_name: &str,
    keep: &str,
) -> Result<Option<String>> {
    let store = shelbi_state::issue_store_for(project_name)?;
    let project = shelbi_state::load_project(project_name)?;
    // Only review-column tasks are "loaded for review"; an in-progress task on
    // the slot (an odd state) isn't ours to bounce back to the review queue —
    // leave it for `load_review_task_locked`'s busy guard to reject. The occupant
    // is found from the daemon-owned index (§5) with ownership resolved from the
    // authoritative overlay (see [`overlay_resolved_board`]), so a lagging index
    // can't hide the real occupant; the `store` is kept for the assignment-clear
    // write below.
    let review: Vec<IssueFile> = overlay_resolved_board(&project)?
        .into_iter()
        .filter(|tf| tf.task.column == Column::review())
        .collect();
    let Some(occupant) = review
        .into_iter()
        .find(|tf| tf.task.id != keep && tf.task.assigned_to.as_deref() == Some(workspace_name))
    else {
        return Ok(None);
    };
    let evicted_id = occupant.task.id.clone();

    // Tear down the occupant's serving window first, while its `assigned_to`
    // still names the slot (that's what `close_review_window` derives from).
    // Best-effort: a slot whose window already died (or a test env with no
    // tmux) must still have its board state cleared below.
    if let Err(e) = crate::review_ui::close_review_window(project_name, &evicted_id) {
        tracing::warn!(
            project = %project_name,
            task = %evicted_id,
            workspace = %workspace_name,
            error = %e,
            "review-slot eviction: tearing down the occupant's window failed; \
             clearing its assignment anyway",
        );
    }

    // Drop the review-slot assignment, keeping the task in Review → it
    // re-appears as Queued/Pending for a later free slot or another manual load.
    // `set_fields` does the locked load→clear→save, so no separate read is
    // needed to keep the body authoritative.
    store.set_fields(
        &evicted_id,
        shelbi_state::IssueFields {
            assigned_to: Some(None),
            ..Default::default()
        },
    )?;

    let _ = shelbi_state::append_dispatch_event(
        project_name,
        &evicted_id,
        workspace_name,
        "review-evict",
        "returned to review queue so the slot could be reused",
    );
    Ok(Some(evicted_id))
}

/// The body of [`load_review_task`], run with the project-scoped review-load
/// lock already held. Split out so the daemon auto-loader
/// ([`autoload_review_queue`]) can hold the lock once across a whole batch of
/// loads and call this per task without re-acquiring it (a second `flock` on the
/// same file from the same process would deadlock, not recurse).
pub(crate) fn load_review_task_locked(
    project_name: &str,
    task_id: &str,
    workspace_name: &str,
    started_by: StartedBy,
) -> Result<String> {
    load_review_task_onto(project_name, task_id, workspace_name, started_by, LiveSession::Keep)
}

/// What a load does with a slot whose live session already serves the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveSession {
    /// Nothing: it's loaded.
    Keep,
    /// Replace it.
    Replace,
}

fn load_review_task_onto(
    project_name: &str,
    task_id: &str,
    workspace_name: &str,
    started_by: StartedBy,
    live: LiveSession,
) -> Result<String> {
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let ws = project
        .workspace(workspace_name)
        .filter(|w| project.effective_tags(w).contains("review"))
        .cloned()
        .ok_or_else(|| {
            Error::Other(format!(
                "`{workspace_name}` is not a declared review-tagged workspace"
            ))
        })?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;

    // Guard: a result issue has nothing for a review slot to serve. Its review
    // opens from its result, with no workspace and no Review agent.
    if shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .is_ok_and(|wf| crate::result_handoff::is_result_issue(project_name, &wf, task_id))
    {
        return Err(Error::Other(format!(
            "`{task_id}` hands off a result, so its review opens without a review workspace"
        )));
    }

    // Guard: this task is already assigned to a review slot *other than* the
    // target. A race (the auto-loader placed it between a human opening the
    // confirm and pressing Enter) must not re-dispatch it onto a *second*
    // slot. Reject rather than move it — the card is already loaded where it
    // is. Re-loading onto the SAME slot it already owns is NOT a conflict: it
    // is a resume of a stranded slot (its pane died on `quit`/crash while the
    // assignment persisted on disk), and `start_workspace_on_task` kills any
    // stale pane and relaunches, so a same-slot re-load is safe and
    // idempotent. Callers only reach it for a genuinely dead slot — the
    // auto-loader gates on pane liveness, and the sidebar only re-loads a
    // Ready row whose window needs launching.
    if let Some(other) = conflicting_review_slot(&project, &tf.task, workspace_name) {
        return Err(Error::Other(format!(
            "`{task_id}` is already loaded on review slot `{other}`"
        )));
    }

    // Guard: the target slot is already serving a *different* active task. The
    // slot-selection that picked it may have raced another claim; refuse rather
    // than clobber the pane already running there.
    if review_slot_busy_with_other(project_name, workspace_name, task_id)? {
        return Err(Error::Other(format!(
            "review slot `{workspace_name}` is already serving another task"
        )));
    }

    // Independent safety net: a re-load onto the SAME slot this task already
    // owns is a no-op when that slot's pane is still alive — it is already
    // serving this task, so re-dispatching would needlessly kill and respawn
    // the live review pane (the per-tick churn this guards against, orthogonal
    // to the overlay-fold fix that already stops the auto-loader planning the
    // re-load). Only a *positively* confirmed live slot short-circuits; a dead
    // slot (quit/crash) or an unprobeable one falls through to the relaunch
    // below, which is the legitimate stranded-slot resume, so this never blocks
    // a genuine recovery. `tf`'s `assigned_to` is overlay-authoritative (the
    // store applies the overlay on `get`), so "assigned to the target + pane
    // alive" uniquely means "serving this task on this slot".
    if live == LiveSession::Keep && tf.task.assigned_to.as_deref() == Some(workspace_name) {
        let machine = project
            .machine(&ws.machine)
            .ok_or_else(|| Error::UnknownMachine(ws.machine.clone()))?;
        let addr = crate::workspace::workspace_target(&project, &ws)?;
        if crate::workspace::workspace_slot_alive(&machine.host(), &addr).unwrap_or(false) {
            tracing::debug!(
                project = %project_name,
                task = %task_id,
                workspace = %workspace_name,
                "review-load no-op: slot already serving this task (live pane)",
            );
            return Ok(addr.label());
        }
    }

    let workflow = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .unwrap_or_else(|_| shelbi_core::default_workflow());
    let agent = workflow
        .status(tf.task.column.as_str())
        .and_then(|s| s.agent.clone());
    // A re-load onto the slot this issue already owns is that slot's session
    // coming back (a stranded slot's resume, a provider switch's relaunch);
    // a load onto any other slot starts a new one. A rejected issue's next
    // review load is fresh: its dev re-dispatch reassigned it in between.
    let fresh_dispatch = tf.task.assigned_to.as_deref() != Some(workspace_name);
    dispatch_task_onto(project_name, &project, &workflow, tf, &ws, agent, fresh_dispatch, started_by)
}

/// If `task` is currently assigned to a review slot *other than* `target`,
/// return that slot's name — loading here would give the same task a second,
/// conflicting review slot and must be rejected.
///
/// Returns `None` when the task is unassigned, assigned to a non-review (dev)
/// slot, or assigned to `target` itself. That last case is the load-bearing
/// one: a task whose `assigned_to` already names `target` is being re-loaded
/// onto the SAME slot it owns — a resume of a stranded review slot whose pane
/// died on `quit`/crash — which is allowed, not a double-load.
fn conflicting_review_slot(project: &Project, task: &Issue, target: &str) -> Option<String> {
    task.assigned_to
        .as_deref()
        .filter(|name| *name != target)
        .and_then(|name| project.workspace(name))
        .filter(|w| project.effective_tags(w).contains("review"))
        .map(|w| w.name.clone())
}

/// True iff `workspace_name` is busy with a task other than `task_id`. The same
/// "busy" definition [`free_review_workspaces`] uses, but asked of one slot: the
/// race guard for a targeted load.
pub(crate) fn review_slot_busy_with_other(
    project_name: &str,
    workspace_name: &str,
    task_id: &str,
) -> Result<bool> {
    let project = shelbi_state::load_project(project_name)?;
    Ok(shelbi_state::BoardOccupancy::read(&project)?
        .of_other_than(workspace_name, task_id)
        .is_busy())
}

/// Auto-load queued review tasks onto idle review slots, one claim per free
/// slot in board order, until slots or queued tasks run out. Returns the
/// `(task, workspace)` pairs actually loaded.
///
/// This is the daemon's headless equivalent of a human pressing Enter on each
/// Queued-for-Review row: it re-derives state from disk (task board +
/// assignments), so it works identically on a fresh poller tick, after
/// `shelbi reload`, and after `shelbi quit` + restart — no live TUI session
/// need have witnessed anything. "Queued" is a review-column task not already
/// assigned to a review-tagged slot (a handoff card still pinned to the dev
/// slot that built it, or one with no assignment yet); a task already serving
/// on a review slot is skipped. It holds the project-scoped review-load lock
/// across the whole batch and dispatches through the same
/// [`load_review_task_locked`] the manual path uses, so the emitted events and
/// the booted Review agent are identical, and a concurrent manual Enter can't
/// interleave to double-load a slot.
pub fn autoload_review_queue(project_name: &str) -> Result<Vec<AutoLoadedReview>> {
    autoload_review_queue_at(project_name, chrono::Utc::now().timestamp())
}

/// [`autoload_review_queue`] at `now_secs` (unix seconds), the clock the
/// failure backoff is judged and recorded against. Tests pass a fixed one so
/// a slow dispatch can't carry a tick past the backoff window.
pub(crate) fn autoload_review_queue_at(project_name: &str, now_secs: i64) -> Result<Vec<AutoLoadedReview>> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    // One lock across the whole batch: the free slots computed below stay valid
    // for the duration because no other claim (manual or a second tick) can
    // proceed until we release it.
    let _guard = shelbi_state::lock_review_load(project_name)?;

    let project = shelbi_state::load_project(project_name)?;
    // Require a WARM read of the daemon-owned index (§5) before consuming a
    // scarce review slot. A stale index (the daemon lagging or rate-limit
    // parked), a cold one (none published yet), or a failed read cannot prove a
    // task is still sitting in review awaiting a slot; auto-loading off one would
    // dispatch against untrusted state. Skip the tick and retry when the index
    // is warm again — the same "no destructive action on a stale read" rule the
    // poller's reapers follow.
    let review_tasks: Vec<IssueFile> =
        match shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)? {
        shelbi_state::BoardState::Warm(mut board) => {
            // Resolve ownership from the authoritative overlay before deciding
            // which review cards are still queued vs already serving: the
            // index's `assigned_to` lags a fresh review load (see
            // [`overlay_resolved_board`]), so without this fold the planner
            // reads a just-loaded card as still queued and re-grabs its slot
            // every tick — the loop this fixes.
            shelbi_state::fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);
            board
                .into_iter()
                // Board order (priority, then id) — the same order the sidebar shows.
                .filter(|tf| tf.task.column == Column::review())
                .collect()
        }
        shelbi_state::BoardState::Stale(_) | shelbi_state::BoardState::Cold => {
            return Ok(Vec::new())
        }
    };
    // Only tasks whose workflow review status is *review-tagged* may be
    // auto-grabbed onto a scarce review slot. A handoff status that declares no
    // `review` tag (an orchestrator-owned `review` status, the bare default
    // workflow) is left in the review column for a human sidebar load — routing
    // it here would consume a review slot purely for being idle, diverging from
    // the model where loading onto a review workspace is a deliberate action.
    // Only the user's own issues are auto-loaded: on a shared remote tracker a
    // teammate's card reaching review is theirs to load, not this hub's (the
    // shared ownership gate, index-only so the tick adds no tracker request).
    // A local issue on a tracker project is always the user's.
    let policy = shelbi_state::StartPolicy::from_index(project_name, &project.issue_tracker)?;
    let eligible: Vec<IssueFile> = review_tasks
        .into_iter()
        .filter(|tf| policy.is_mine(tf))
        .filter(|tf| {
            let workflow = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
                .unwrap_or_else(|_| shelbi_core::default_workflow());
            // A result issue is reviewed from its result, with no slot, even
            // in a status tagged `review`.
            status_routes_to_review(&workflow, tf.task.column.as_str())
                && !crate::result_handoff::is_result_issue(project_name, &workflow, &tf.task.id)
        })
        .collect();
    // Idle review slots in declaration order (never lists a dev slot). One on
    // an offline machine can't take a load, so it isn't offered, and the issue
    // can go to another.
    // With No Git a review slot has no branch to serve: the issue's changes
    // are already in the project's folder (`crate::folder::require_load`).
    if project.no_git() {
        return Ok(Vec::new());
    }
    let mut free = free_review_workspaces(project_name)?;
    let offline = shelbi_state::tailnet::offline_machines(&project);
    free.retain(|w| !offline.contains_key(&w.machine));
    // A slot a pending bump waits for is the bumped issue's, and that issue
    // waits for the slot the user picked (`crate::review_bump`): neither is
    // the auto-loader's to hand out. A failed bump holds nothing.
    let bumps: Vec<shelbi_state::ReviewBump> = shelbi_state::review_bumps::review_bumps(project_name)?
        .into_values()
        .filter(shelbi_state::ReviewBump::is_waiting)
        .collect();
    free.retain(|w| !bumps.iter().any(|b| b.workspace == w.name));
    let eligible: Vec<IssueFile> = eligible
        .into_iter()
        .filter(|tf| !bumps.iter().any(|b| b.task_id == tf.task.id))
        .collect();
    // Tasks an operator deliberately unloaded (`shelbi workspace stop` /
    // `task unassign`). Skipped so a parked task stays unloaded instead of
    // being re-grabbed on the next tick.
    let parked = shelbi_state::parked_review_tasks(project_name)?;
    // Per-`(task, slot)` failure ledger: a load that keeps failing for a
    // durable reason (its branch checked out in another worktree, say) backs
    // off and eventually gives up instead of retrying identically forever. Read
    // once for the whole batch; the planner drops any pair still inside its
    // backoff or already given up.
    let failures = shelbi_state::review_load_failures(project_name)?;
    let plan = plan_review_autoload(&eligible, &project, &free, &parked, &failures, now_secs);
    if plan.is_empty() {
        return Ok(Vec::new());
    }

    let mut loaded = Vec::with_capacity(plan.len());
    for (task_id, workspace) in plan {
        // Mirror the manual path's observable event exactly (`dispatch task=…
        // workspace=… status=review-load …`) so the two are indistinguishable
        // in `events.log`.
        let _ = shelbi_state::append_dispatch_event(
            project_name,
            &task_id,
            &workspace,
            "review-load",
            "auto-loading branch onto idle review slot",
        );
        match load_review_task_locked(project_name, &task_id, &workspace, StartedBy::Shelbi) {
            Ok(_) => loaded.push(AutoLoadedReview {
                task_id,
                workspace,
            }),
            // It went offline since `free` was read. Not a failure to count.
            Err(Error::MachineOffline(why)) => {
                tracing::debug!(project = %project_name, task = %task_id, "auto review-load put off: {why}");
            }
            Err(e) => {
                // Surface the failure in events.log, not just the logs: an
                // auto-load that rejects a slot (busy, conflicting assignment)
                // or fails to dispatch is otherwise invisible to the
                // orchestrator, which is exactly the "no observable event"
                // gap that let a stalled review-load go unnoticed. The
                // dispatch primitive already logs sync/branch failures; this
                // covers every other rejection before it.
                let _ = shelbi_state::append_dispatch_event(
                    project_name,
                    &task_id,
                    &workspace,
                    "review-load-failed",
                    &e.to_string(),
                );
                tracing::warn!(
                    project = %project_name,
                    task = %task_id,
                    workspace = %workspace,
                    error = %e,
                    "auto review-load failed for one slot",
                );
                // Record the failure so a durably-failing pair backs off and
                // eventually gives up, instead of the planner re-deriving the
                // same doomed attempt every ~5s tick forever. On the attempt
                // that trips the crash-loop cap, emit ONE `supervision=gave-up`
                // line (the same shape the stranded-slot resume path emits) so
                // the orchestrator gets one actionable signal, then stay quiet.
                let prior = failures
                    .get(&task_id)
                    .and_then(|m| m.get(&workspace))
                    .cloned()
                    .unwrap_or_default();
                let (updated, gave_up_now) = note_autoload_failure(&prior, now_secs);
                if let Err(re) = shelbi_state::record_review_load_failure(
                    project_name,
                    &task_id,
                    &workspace,
                    &updated,
                ) {
                    tracing::warn!(
                        project = %project_name,
                        task = %task_id,
                        workspace = %workspace,
                        error = %re,
                        "recording review-load failure for backoff failed",
                    );
                }
                if gave_up_now {
                    let _ = shelbi_state::append_supervision_event(
                        project_name,
                        Some(&workspace),
                        "gave-up",
                        "review-load-crash-loop",
                    );
                    tracing::warn!(
                        project = %project_name,
                        task = %task_id,
                        workspace = %workspace,
                        "gave up auto-loading review slot after the crash-loop cap; left for the user",
                    );
                }
            }
        }
    }
    Ok(loaded)
}

/// True iff `workflow`'s status `status_id` carries the `review` tag — the gate
/// for whether the auto-loader may consume a review slot for a task sitting in
/// that status.
///
/// The auto-loader's counterpart to the generic superset match in
/// [`load_task_by_id`]: a review status that declares `tags: [review]` routes
/// to review slots, so a handed-off task in it is auto-served; one that does not
/// (an orchestrator-owned `user` handoff status, the bare default workflow) must
/// NOT be auto-grabbed onto a scarce review slot merely for being idle — it
/// stays in the review column for a deliberate human sidebar load.
fn status_routes_to_review(workflow: &Workflow, status_id: &str) -> bool {
    workflow
        .status(status_id)
        .is_some_and(|s| s.tags.iter().any(|t| t == "review"))
}

/// Whether a retry of a `(task, slot)` auto-load is currently suppressed, given
/// its failure record and the current wall-clock (`now_secs`, unix seconds).
///
/// Suppressed while the pair has given up (latched — leave it for the user), or
/// while it is still inside the exponential backoff since its last failed
/// attempt (`BASE_BACKOFF * 2^(attempts-1)`), so no identical attempt is
/// re-emitted more than once per backoff window. A record whose last attempt is
/// older than [`CRASH_LOOP_WINDOW`] has aged out and is not suppressed: its
/// counter restarts on the next failure, so a slow drip never accumulates into
/// a give-up.
fn autoload_retry_suppressed(rec: &ReviewLoadFailure, now_secs: i64) -> bool {
    if rec.gave_up {
        return true;
    }
    if rec.attempts == 0 {
        return false;
    }
    let since = now_secs.saturating_sub(rec.last_attempt);
    if since >= CRASH_LOOP_WINDOW.as_secs() as i64 {
        return false;
    }
    // `attempts` is capped by the give-up latch above (a given-up record never
    // reaches here), but clamp the shift regardless so a hand-edited/corrupt
    // record can't overflow.
    let shift = (rec.attempts - 1).min(16);
    let wait = BASE_BACKOFF.as_secs() as i64 * (1i64 << shift);
    since < wait
}

/// Fold a fresh failed attempt at `now_secs` into `rec`, returning the updated
/// record and whether this failure *trips* give-up (so the caller emits the
/// gave-up event exactly once).
///
/// An attempt landing outside [`CRASH_LOOP_WINDOW`] resets the counter first —
/// only a genuine tight loop trips the cap. Give-up latches once the attempt
/// count reaches [`MAX_RESTARTS_IN_WINDOW`]; `trips` is true only on the
/// transition into give-up, never again, so the event fires once.
fn note_autoload_failure(rec: &ReviewLoadFailure, now_secs: i64) -> (ReviewLoadFailure, bool) {
    let aged_out = rec.attempts > 0
        && now_secs.saturating_sub(rec.last_attempt) >= CRASH_LOOP_WINDOW.as_secs() as i64;
    let base = if aged_out { 0 } else { rec.attempts };
    let attempts = base.saturating_add(1);
    let gave_up = attempts >= MAX_RESTARTS_IN_WINDOW as u32;
    let trips = gave_up && !rec.gave_up;
    (
        ReviewLoadFailure {
            attempts,
            last_attempt: now_secs,
            gave_up,
        },
        trips,
    )
}

/// Pure slot-selection for [`autoload_review_queue`]: pair each queued review
/// task (board order) with one idle review slot (declaration order), capping at
/// `min(queued, free)`. "Queued" is a review-column task not already assigned to
/// a review-tagged slot — a handoff card still pinned to the dev slot that built
/// it, or one with no assignment; a task already serving on a review slot is
/// dropped. A task in `parked` (deliberately unloaded by the operator) is also
/// dropped, so a parked task stays unloaded instead of being re-grabbed on the
/// next tick.
///
/// A `(task, slot)` pair currently suppressed by the failure ledger (`failures`,
/// evaluated against `now_secs`) is skipped **for that slot only**: a pair in
/// backoff, or one that has given up, does not consume the slot, and the slot is
/// offered to the next queued task instead — so one durably-failing task never
/// blocks a slot other tasks could use, and the loader stops re-attempting the
/// same doomed pair every tick. Split out with no I/O so board order, capacity
/// limiting, the parked skip, and failure suppression are unit-testable on
/// in-memory fixtures.
fn plan_review_autoload(
    review_tasks: &[IssueFile],
    project: &Project,
    free: &[WorkspaceSpec],
    parked: &BTreeSet<String>,
    failures: &BTreeMap<String, BTreeMap<String, ReviewLoadFailure>>,
    now_secs: i64,
) -> Vec<(String, String)> {
    let queued: Vec<&IssueFile> = review_tasks
        .iter()
        .filter(|tf| !parked.contains(&tf.task.id))
        .filter(|tf| {
            let on_review_slot = tf
                .task
                .assigned_to
                .as_deref()
                .and_then(|name| project.workspace(name))
                .is_some_and(|w| project.effective_tags(w).contains("review"));
            !on_review_slot
        })
        .collect();

    // Greedy pairing: for each free slot (declaration order) take the first
    // still-unplaced queued task (board order) that isn't suppressed for THIS
    // slot. A pair suppressed for one slot stays available for a later one, so
    // suppression is truly per-`(task, slot)` rather than dropping the task
    // wholesale.
    let mut out: Vec<(String, String)> = Vec::new();
    let mut placed: HashSet<usize> = HashSet::new();
    for slot in free {
        for (i, tf) in queued.iter().enumerate() {
            if placed.contains(&i) {
                continue;
            }
            let suppressed = failures
                .get(&tf.task.id)
                .and_then(|m| m.get(&slot.name))
                .is_some_and(|rec| autoload_retry_suppressed(rec, now_secs));
            if suppressed {
                continue;
            }
            out.push((tf.task.id.clone(), slot.name.clone()));
            placed.insert(i);
            break;
        }
    }
    out
}

/// One task auto-loaded onto a review slot by [`autoload_review_queue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoLoadedReview {
    pub task_id: String,
    pub workspace: String,
}

/// Load `task_id` onto the review slot it should serve on, for callers that
/// only hold a task id (the command palette, the review-interface fallback).
///
/// The id-only counterpart to [`load_review_task`]: reuse the review-tagged
/// slot the task is already on, else the first free review slot. Unlike the
/// generic [`load_task_by_id`], it never reuses a task's *dev* `assigned_to`
/// (a handoff task still points at the workspace that built it) and never
/// depends on the workflow declaring `tags: [review]` on its handoff status —
/// the live `site`/`app` workflows don't. Routing purely through the
/// `review`-tag query keeps a review load off the dev slot, and dispatch
/// through [`dispatch_task_onto`] launches the Review agent.
pub fn load_task_for_review(project_name: &str, task_id: &str) -> Result<String> {
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;
    let already = tf
        .task
        .assigned_to
        .as_deref()
        .and_then(|name| project.workspace(name))
        .filter(|w| project.effective_tags(w).contains("review"))
        .map(|w| w.name.clone());
    let target = match already {
        Some(name) => name,
        None => free_review_workspaces(project_name)?
            .into_iter()
            .next()
            .map(|w| w.name)
            .ok_or_else(|| {
                Error::Other(
                    "no free review workspace to load onto — free one or wait".to_string(),
                )
            })?,
    };
    load_review_task(project_name, task_id, &target)
}

/// Resolve which agent a load dispatches onto `ws`, given the workflow
/// status's declared `agent:` (`status_agent`).
///
/// A review-tagged workspace exists to *serve* the branch for a human to run —
/// that is the Review agent's job (install / build / boot / health-check), and
/// it explicitly does not rebase or open a PR. The status's `agent:` is NOT who
/// serves there: on a `user`-owned review status it is a Zen-automation hint
/// ("who may auto-accept under Zen", commonly `orchestrator`), which the
/// generic loader would otherwise dispatch onto the review slot — launching the
/// orchestrator/developer instead of the reviewer (the bug this fixes). So any
/// load onto a review slot dispatches the Review agent regardless of the
/// status's declared agent. Non-review loads keep the status's agent untouched.
fn dispatch_agent_for(
    project: &Project,
    ws: &WorkspaceSpec,
    status_agent: Option<String>,
) -> Option<String> {
    if project.effective_tags(ws).contains("review") {
        Some(shelbi_state::REVIEW_AGENT.to_string())
    } else {
        status_agent
    }
}

/// Persist the assignment of `tf`'s task to `ws`, resolve its branch, and
/// dispatch `agent` there. The assignment is written before dispatch so a
/// concurrent load can't grab the same slot, and rolled back if the dispatch
/// fails. Returns the tmux target (`session:window`) to focus. Shared by
/// [`load_task_by_id`] and [`load_review_task`]. `fresh_dispatch` is
/// [`StartSpec::fresh_dispatch`], and `started_by` is [`StartSpec::started_by`]:
/// one of Shelbi's own is refused here, before the assignment is written.
#[allow(clippy::too_many_arguments)]
fn dispatch_task_onto(
    project_name: &str,
    project: &Project,
    workflow: &Workflow,
    mut tf: IssueFile,
    ws: &WorkspaceSpec,
    agent: Option<String>,
    fresh_dispatch: bool,
    started_by: StartedBy,
) -> Result<String> {
    crate::folder::require_load(project, ws, &tf.task.id)?;
    if started_by == StartedBy::Shelbi {
        refuse_if_not_ready(project, ws, &tf.task.id)?;
    }
    // Refuse to launch when the workflow's templated `base_branch` can't be
    // fully resolved from this task's frontmatter — a first-class guard at the
    // dispatch chokepoint, not an incidental side effect of branch naming. A
    // subtask filed without its `feature:`/`task:`/`update:` link leaves a
    // `{{var}}` in the base template unresolved; degrading the base (historically
    // to `main`) and launching anyway cuts the worker's branch from the wrong
    // base, and a later squash-merge into the parent can revert already-merged
    // sibling subtasks. Fail loudly, naming the missing field(s), before
    // persisting any assignment or touching a pane, so the task stays put in its
    // ready status. Scoped to a fresh cut (`branch` not yet pinned): a re-serve
    // / resume of an existing branch needs no base to cut from. `resolve_git`
    // returns `Ok(None)` for a workflow with no `git:` block and `Ok(Some(_))`
    // when the base resolves, so a fully-resolved task dispatches unchanged.
    if tf.task.branch.is_none() {
        workflow.resolve_git(&tf.task.string_params())?;
    }

    // A `produces: result` issue has no branch: the slot checks out the base
    // detached and nothing is saved on the issue.
    let checkout = branch::checkout_for_task(project, workflow, &tf.task)?;

    let agent = dispatch_agent_for(project, ws, agent);
    let store = shelbi_state::issue_store_for_project(project)?;

    // Persist the assignment before dispatch so a concurrent load can't pick
    // the same slot, and roll it back on a dispatch failure. `set_fields` does
    // the locked read-modify-write, so a concurrent writer touching another
    // field on the same card can't be clobbered by this assignment.
    let original = tf.task.clone();
    tf.task.assigned_to = Some(ws.name.clone());
    if let Some(b) = checkout.branch() {
        tf.task.branch = Some(b.to_string());
    }
    store.set_fields(
        &tf.task.id,
        shelbi_state::IssueFields {
            assigned_to: Some(Some(ws.name.clone())),
            branch: checkout.branch().map(|b| Some(b.to_string())),
            ..Default::default()
        },
    )?;

    // Any fresh dispatch/assignment un-parks the task: an operator-parked task
    // that is now being loaded again (manually, or re-dispatched for rework)
    // must stop being skipped by the auto-loader. Best-effort — a stale marker
    // only ever suppresses an auto-load, never blocks this explicit dispatch.
    let _ = store.clear_parked(&tf.task.id);

    let addr = match start_workspace_on_task(StartSpec {
        project,
        workspace: ws,
        task_id: &tf.task.id,
        checkout: &checkout,
        task_body: &tf.body,
        agent: agent.as_deref(),
        launch_override: tf.task.launch.as_ref(),
        fresh_dispatch,
        started_by,
    }) {
        Ok(addr) => addr,
        Err(e) => {
            let task_id = &tf.task.id;
            // Restore the pre-dispatch assignment/branch so the card isn't left
            // pinned to a slot whose launch never happened.
            if let Err(re) = store.set_fields(
                task_id,
                shelbi_state::IssueFields {
                    assigned_to: Some(original.assigned_to.clone()),
                    branch: Some(original.branch.clone()),
                    ..Default::default()
                },
            ) {
                eprintln!(
                    "shelbi: load for `{task_id}` failed and the assignment rollback \
                     also failed ({re}); run `shelbi task assign {task_id} --to \
                     <workspace>` to fix the board"
                );
            }
            return Err(e);
        }
    };

    // The load succeeded, so the branch is loadable again: drop any review-load
    // failure history for the task, so a pair that failed transiently and now
    // recovers is never left permanently backed-off / given-up by the
    // auto-loader. Only success clears — a failed attempt keeps its counter so
    // the backoff/give-up still trips. Best-effort; it only ever gates the
    // auto-loader.
    let _ = shelbi_state::clear_review_load_failures_for_task(project_name, &tf.task.id);

    Ok(addr.label())
}

/// One task auto-dispatched onto a workspace by [`dispatch_active_gate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedGate {
    pub task_id: String,
    pub workspace: String,
}

/// Pick the workspace an agent-owned active **gate** should launch on: the
/// first *free eligible* workspace in declaration order — tag-matched to the
/// gate status's `tags:`, not a `review`-tagged slot (a gate agent is not the
/// reviewer), and not already `busy` ([`shelbi_state::BoardOccupancy::busy_slots`]).
///
/// Deliberately **does not** reuse the gate task's `assigned_to`, which after a
/// ready-marker handoff still names the finishing developer workspace that has
/// just been released. Reusing it (as [`load_task_by_id`] does for a resume)
/// would pin the gate back onto the released dev slot; the gate is a *fresh*
/// dispatch, so it takes the next free slot and the stale prior assignee is
/// torn down by the caller. Pure (no I/O) so the selection policy is unit
/// testable without a live pane.
fn plan_active_gate_workspace<'a>(
    project: &'a Project,
    required: &BTreeSet<String>,
    busy: &HashSet<String>,
) -> Option<&'a WorkspaceSpec> {
    project
        .workspaces_matching(required)
        .into_iter()
        .find(|w| {
            !project.effective_tags(w).contains("review") && !busy.contains(w.name.as_str())
        })
}

/// Dispatch the declared agent of an agent-owned active **gate** onto a free
/// eligible workspace, for a task parked in that gate with no live worker.
///
/// The deterministic counterpart to the orchestrator's prose reaction rule for
/// a `to_category=active` wake: the daemon's active-gate pass
/// (`maybe_dispatch_parked_active_gates`) calls this so a card promoted into an
/// `adversarial-review` gate launches that gate's own agent without depending on
/// the orchestrator model to run `shelbi issue start`. The card stays in the
/// gate (this never moves the board); only a worker is spawned onto it.
///
/// Selection is "first free eligible in declaration order"
/// ([`plan_active_gate_workspace`]) — it ignores the card's stale `assigned_to`
/// (the released developer slot), so that value never suppresses the dispatch.
/// After the new pane is confirmed up, the finishing developer workspace — if a
/// *different* slot, and not since re-dispatched to another card — is released
/// with a best-effort pane teardown, so it is not left orphaned (the ready
/// handoff normally already killed it; this covers the swallowed-wake /
/// manual-drag paths). Returns the `(task, workspace)` pair.
pub fn dispatch_active_gate(project_name: &str, task_id: &str) -> Result<DispatchedGate> {
    shelbi_state::ensure_daemon_matches_for_mutation()?;
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;

    let workflow = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .unwrap_or_else(|_| shelbi_core::default_workflow());
    let status_id = tf.task.column.as_str();
    // Guard: only an agent-owned active gate is dispatchable here. A caller
    // racing the card out of the gate (a human accepted it, or the gate's agent
    // already finished and advanced it) must not trigger a spurious dispatch.
    if !workflow.is_agent_active_gate(status_id) {
        return Err(Error::Other(format!(
            "issue `{task_id}` is not parked in an agent-owned active gate (status `{status_id}`)"
        )));
    }
    // Ownership gate: on a shared remote tracker a teammate's card can sit in
    // a gate too; only the user's own issues are dispatched. Never takes.
    shelbi_state::ownership::ensure_owned_for_dispatch(
        project_name,
        &project.issue_tracker,
        store.as_ref(),
        &tf,
        false,
    )
    .map_err(Error::Other)?;
    let status = workflow.status(status_id);
    let required: BTreeSet<String> = status
        .map(|s| s.tags.iter().cloned().collect())
        .unwrap_or_default();
    let agent = status.and_then(|s| s.agent.clone());

    let busy = shelbi_state::BoardOccupancy::read(&project)?.busy_slots(Some(task_id));
    let offline = shelbi_state::tailnet::offline_machines(&project);
    let down = project.workspaces.iter().filter(|w| offline.contains_key(&w.machine));
    let unavailable = busy.iter().cloned().chain(down.map(|w| w.name.clone())).collect();
    let chosen = plan_active_gate_workspace(&project, &required, &unavailable);
    if chosen.is_none() {
        if let Some(ws) = plan_active_gate_workspace(&project, &required, &busy) {
            // The only ones free are offline.
            refuse_if_not_ready(&project, ws, task_id)?;
        }
    }
    let chosen = chosen
        .ok_or_else(|| {
            Error::Other(format!(
                "no free eligible workspace to dispatch the `{status_id}` gate for `{task_id}` \
                 (required tags {required:?})"
            ))
        })?
        .clone();
    let prior = tf.task.assigned_to.clone();

    // Mirror the review auto-loader's observable event so a headless gate
    // dispatch is visible in `events.log` (not just the tracing logs) and the
    // orchestrator sees the same `dispatch task=… workspace=…` line a manual
    // `issue start` would emit.
    let _ = shelbi_state::append_dispatch_event(
        project_name,
        task_id,
        &chosen.name,
        "active-gate",
        "auto-dispatching the gate's agent onto a free workspace",
    );

    let target = dispatch_task_onto(project_name, &project, &workflow, tf, &chosen, agent, true, StartedBy::Shelbi)?;

    // Release the finishing developer workspace when the gate landed on a
    // *different* slot — best-effort, so a stale/dead prior pane never blocks
    // the dispatch that already succeeded.
    if let Some(prev) = prior {
        if prev != chosen.name {
            release_prior_assignee(&project, task_id, &prev, release_supplanted_workspace);
        }
    }

    tracing::info!(
        project = %project_name,
        task = %task_id,
        workspace = %chosen.name,
        target = %target,
        "auto-dispatched an agent-owned active gate",
    );
    Ok(DispatchedGate {
        task_id: task_id.to_string(),
        workspace: chosen.name,
    })
}

/// Run `release` on the gate card's prior assignee only when that slot is still
/// on this card or idle: the check `issue start` makes before its own supplant
/// release. A slot that has moved on to another card keeps its live worker, with
/// a `skipped` event saying why, and a slot we can't confirm is left alone too,
/// since an orphaned pane is recoverable and a killed worker is not.
fn release_prior_assignee(
    project: &Project,
    task_id: &str,
    prev: &str,
    release: impl FnOnce(&Project, &str),
) {
    match crate::mutate::workspace_busy_with_other(&project.name, prev, task_id) {
        Ok(None) => release(project, prev),
        Ok(Some(busy)) => {
            let _ = shelbi_state::append_dispatch_event(
                &project.name,
                task_id,
                prev,
                "skipped",
                &format!(
                    "prior assignee is now active on `{}`; its pane was left running",
                    busy.id
                ),
            );
        }
        Err(e) => tracing::warn!(
            project = %project.name,
            workspace = %prev,
            task = %task_id,
            error = %e,
            "active-gate dispatch: couldn't confirm the prior assignee is free; leaving its pane alone",
        ),
    }
}

/// Best-effort teardown of a workspace pane supplanted by a gate dispatch (the
/// released developer slot). A missing machine/workspace or a failed kill is
/// logged and swallowed — the authoritative gate dispatch has already landed.
fn release_supplanted_workspace(project: &Project, workspace_name: &str) {
    let Some(ws) = project.workspace(workspace_name) else {
        return;
    };
    let Some(machine) = project.machine(&ws.machine) else {
        return;
    };
    let host = machine.host();
    let Ok(addr) = crate::workspace::workspace_target(project, ws) else {
        return;
    };
    if let Err(e) = crate::workspace::kill_workspace_pane(
        &project.name,
        &host,
        &addr,
        workspace_name,
        crate::session_backend::KillReason::Handoff,
    ) {
        tracing::warn!(
            project = %project.name,
            workspace = %workspace_name,
            error = %e,
            "active-gate dispatch: releasing the supplanted developer workspace failed",
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use shelbi_core::{
        AgentRunnerSpec, GitConfig, Machine, MachineKind, MergeStrategy, OrchestratorSpec, Project,
        Issue, WorkspaceSpec,
    };
    use std::collections::BTreeMap;

    /// A fresh `todo` task with no branch cut yet — the shape a subtask is in
    /// before dispatch. `params` seeds the frontmatter the workflow templates
    /// resolve against.
    fn todo_task(id: &str, params: &[(&str, &str)]) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_string(), yaml_serde::Value::from(*v)))
                .collect(),
            created_at: now,
            updated_at: now,
        }
    }

    /// The default workflow with a `git.base_branch` template (may carry
    /// `{{var}}` placeholders) so dispatch has a templated base to resolve.
    fn wf_with_templated_base(base: &str) -> Workflow {
        let mut wf = shelbi_core::default_workflow();
        wf.git = Some(GitConfig {
            host: None,
            base_branch: Some(base.to_string()),
            branch: None,
            branch_prefix: None,
            merge_strategy: MergeStrategy::Squash,
        });
        wf
    }

    /// A review-column task assigned to `assigned_to` — the shape a
    /// Queued-for-Review card is in (still pinned to the slot that built it).
    pub(crate) fn review_task(id: &str, assigned_to: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::review(),
            priority: 0,
            assigned_to: Some(assigned_to.into()),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// A hub project with one dev slot (`alpha`, no tags) and two
    /// `review`-tagged slots. Saved to `SHELBI_HOME` so the on-disk load
    /// paths can read it back.
    pub(crate) fn tagged_project() -> Project {
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "demo".into(),
            label: None,
            display_name: None,
            repo: "git@example:demo.git".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/tmp/demo".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![
                WorkspaceSpec {
                    name: "alpha".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
                WorkspaceSpec {
                    name: "review-1".into(),
                    machine: "hub".into(),
                    tags: vec!["review".into()],
                    slot: None,
                },
                WorkspaceSpec {
                    name: "review-2".into(),
                    machine: "hub".into(),
                    tags: vec!["review".into()],
                    slot: None,
                },
            ],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: shelbi_core::ZenConfig::default(),
            heartbeat: shelbi_core::HeartbeatConfig::default(),
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        }
    }

    pub(crate) fn fresh_home() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-load-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// A `github` tracker config — a remote backend whose board the daemon owns,
    /// so the load/autoload scans must read `board-index.json`, not the backend.
    fn github_cfg() -> shelbi_core::IssueTrackerConfig {
        shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        }
    }

    fn ifile(task: Issue) -> IssueFile {
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn active_board_reads_the_daemon_index_not_the_backend() {
        // Autoload planning reads its busy/occupancy scan from the daemon-owned
        // index (§5). On a `github` project with a seeded index and no `gh` on
        // hand, `active_board`/`free_review_workspaces` still resolve — the
        // sentinel ids exist on no backend, so returning them proves the file
        // (not a `gh` list) was the source.
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut project = tagged_project();
        project.issue_tracker = github_cfg();
        shelbi_state::save_project(&project).unwrap();

        let mut inprog = todo_task("sentinel-active", &[]);
        inprog.column = Column::in_progress();
        inprog.assigned_to = Some("alpha".into());
        let mut idx = shelbi_state::BoardIndex::fresh(vec![
            ifile(inprog),
            ifile(review_task("sentinel-review", "review-1")),
            // A todo card must be excluded from the active (in-progress +
            // review) scan.
            ifile(todo_task("sentinel-todo", &[])),
        ]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("demo", &idx).unwrap();
        // The occupancy scan resolves ownership from the authoritative overlay
        // (the index's `assigned_to` is only a publish-time fold of it), so the
        // markers the daemon would have folded in must be present for the slot
        // to read busy. Mirror them here.
        shelbi_state::set_task_assignment("demo", "sentinel-active", Some("alpha")).unwrap();
        shelbi_state::set_task_assignment("demo", "sentinel-review", Some("review-1")).unwrap();

        let active = active_board(&project).unwrap();
        let ids: Vec<&str> = active.iter().map(|t| t.task.id.as_str()).collect();
        assert!(ids.contains(&"sentinel-active"), "in-progress card from index");
        assert!(ids.contains(&"sentinel-review"), "review card from index");
        assert!(!ids.contains(&"sentinel-todo"), "todo is not active");

        // review-1 reads busy (from the index), so only review-2 is offered.
        let free: Vec<String> = free_review_workspaces("demo")
            .unwrap()
            .into_iter()
            .map(|w| w.name)
            .collect();
        assert_eq!(free, vec!["review-2".to_string()]);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn occupancy_scan_resolves_a_lagging_index_from_the_overlay() {
        // The reported bug: a review load wrote the review slot to the local
        // assignment overlay, but the daemon-owned `board-index.json` still
        // names the dev slot that built the card (an overlay write never bumps
        // GitHub's `updatedAt`, and a parked daemon stops re-publishing). The
        // occupancy scan must trust the overlay, not the lagging index —
        // otherwise the review slot reads free and the auto-loader re-grabs the
        // task onto it every ~10s tick (the per-tick `review-load` loop).
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut project = tagged_project();
        project.issue_tracker = github_cfg();
        shelbi_state::save_project(&project).unwrap();

        // Index: the card is still pinned to the dev slot `alpha` (the lag the
        // daemon hasn't re-published away yet).
        let mut idx =
            shelbi_state::BoardIndex::fresh(vec![ifile(review_task("t-served", "alpha"))]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("demo", &idx).unwrap();
        // Overlay: the fresh review load already moved it onto `review-1`.
        shelbi_state::set_task_assignment("demo", "t-served", Some("review-1")).unwrap();

        // The active scan resolves ownership from the overlay: the card reads as
        // on `review-1`, not the index's stale `alpha`.
        let active = active_board(&project).unwrap();
        let served = active.iter().find(|t| t.task.id == "t-served").unwrap();
        assert_eq!(
            served.task.assigned_to.as_deref(),
            Some("review-1"),
            "overlay must win over the lagging index assignment",
        );

        // So `review-1` reads busy and only `review-2` is offered — the slot is
        // never mistaken for free, so the auto-loader won't re-load onto it.
        let free: Vec<String> = free_review_workspaces("demo")
            .unwrap()
            .into_iter()
            .map(|w| w.name)
            .collect();
        assert_eq!(free, vec!["review-2".to_string()]);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn free_review_workspaces_lists_only_idle_review_slots() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // No active tasks yet → both review slots are free; the dev slot
        // (`alpha`) never appears because it isn't review-tagged.
        let free = free_review_workspaces("demo").unwrap();
        let names: Vec<&str> = free.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["review-1", "review-2"]);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn free_review_workspaces_drops_a_busy_review_slot() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // A review task loaded on review-1 marks that slot busy; only the
        // other review slot is offered.
        shelbi_state::save_task("demo", &review_task("t-loaded", "review-1"), "body").unwrap();

        let free = free_review_workspaces("demo").unwrap();
        let names: Vec<&str> = free.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["review-2"]);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn load_review_task_rejects_a_non_review_workspace() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // Still pinned to the dev slot that built it — exactly the state a
        // Queued-for-Review card is in.
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();

        // Targeting the dev slot is refused before any dispatch — the guard
        // that stops a handoff task being re-seeded to the dev pane.
        let err = load_review_task("demo", "t-queued", "alpha").unwrap_err();
        assert!(
            err.to_string().contains("not a declared review-tagged workspace"),
            "got: {err}"
        );
        // The task is untouched: still assigned to the dev slot, no branch
        // written by the aborted load.
        let after = shelbi_state::load_task("demo", "t-queued").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dispatch_refuses_when_templated_base_branch_is_unresolved() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let project = tagged_project();
        shelbi_state::save_project(&project).unwrap();

        // A fresh subtask (no branch cut yet) filed without the `feature:` link
        // its workflow's `base_branch: feature/{{feature}}` needs to resolve.
        let task = todo_task("orphan-subtask", &[]);
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let tf = shelbi_state::load_task("demo", "orphan-subtask").unwrap();

        let wf = wf_with_templated_base("feature/{{feature}}");
        let ws = project.workspace("alpha").unwrap().clone();

        // Dispatch refuses loudly, naming the missing frontmatter field, before
        // launching the worker or touching the board.
        let err = dispatch_task_onto("demo", &project, &wf, tf, &ws, None, true, StartedBy::User).unwrap_err();
        assert!(
            err.to_string().contains("feature"),
            "error should name the missing `feature` field, got: {err}"
        );

        // The task never left its ready status and was neither assigned nor
        // branch-stamped by the aborted dispatch.
        let after = shelbi_state::load_task("demo", "orphan-subtask").unwrap();
        assert_eq!(after.task.column, Column::todo());
        assert_eq!(after.task.assigned_to, None);
        assert_eq!(after.task.branch, None);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dispatch_agent_for_review_slot_forces_the_review_agent() {
        let project = tagged_project();
        let review = project.workspace("review-1").unwrap();

        // The status's declared agent (a Zen hint like `orchestrator`, or even
        // `developer`, or none) is overridden: a review-slot load always
        // dispatches the Review agent that serves the branch.
        for status_agent in [
            Some("orchestrator".to_string()),
            Some("developer".to_string()),
            None,
        ] {
            assert_eq!(
                dispatch_agent_for(&project, review, status_agent),
                Some(shelbi_state::REVIEW_AGENT.to_string()),
            );
        }
    }

    #[test]
    fn dispatch_agent_for_non_review_slot_keeps_the_status_agent() {
        let project = tagged_project();
        let dev = project.workspace("alpha").unwrap();

        // A non-review load is untouched — the generic status agent flows
        // through exactly as declared.
        assert_eq!(
            dispatch_agent_for(&project, dev, Some("developer".to_string())),
            Some("developer".to_string()),
        );
        assert_eq!(dispatch_agent_for(&project, dev, None), None);
    }

    #[test]
    fn load_task_for_review_needs_a_free_review_slot() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // Both review slots busy with *other* tasks; the queued task can't be
        // placed, so the id-only review loader reports it rather than silently
        // re-seeding the dev slot.
        shelbi_state::save_task("demo", &review_task("t-a", "review-1"), "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-b", "review-2"), "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();

        let err = load_task_for_review("demo", "t-queued").unwrap_err();
        assert!(
            err.to_string().contains("no free review workspace"),
            "got: {err}"
        );
        // Untouched: still on the dev slot, never bounced back to a dev pane.
        let after = shelbi_state::load_task("demo", "t-queued").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A review-column task with a chosen priority and optional assignment —
    /// lets a test spell out board order and the queued-vs-serving shape.
    fn review_task_pri(id: &str, assigned_to: Option<&str>, priority: u32) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::review(),
            priority,
            assigned_to: assigned_to.map(Into::into),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    fn tf(task: Issue) -> IssueFile {
        IssueFile {
            task,
            body: "body".into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    // -- auto-load selection (pure) -----------------------------------------

    #[test]
    fn plan_pairs_queued_tasks_with_free_slots_in_board_order() {
        let project = tagged_project();
        // Two queued review cards (one still on the dev slot, one unassigned)
        // and two idle review slots → both pair up, input (board) order kept.
        let review = [
            tf(review_task_pri("t-1", Some("alpha"), 0)),
            tf(review_task_pri("t-2", None, 1)),
        ];
        let free = vec![
            project.workspace("review-1").unwrap().clone(),
            project.workspace("review-2").unwrap().clone(),
        ];
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0);
        assert_eq!(
            plan,
            vec![
                ("t-1".to_string(), "review-1".to_string()),
                ("t-2".to_string(), "review-2".to_string()),
            ]
        );
    }

    /// The CLI `task start`/`task assign` review-slot guard (which refuses to
    /// route a normal dev task onto a `review`-tagged slot without `--force`)
    /// lives in the CLI handlers only. The autoload review path never goes
    /// through them: a review-routed task (unassigned, or still on its dev slot)
    /// is planned straight onto a free review slot with no `--force` involved.
    /// This pins that the guard leaves the legitimate review-load path alone.
    #[test]
    fn plan_routes_review_task_onto_review_slot_without_force() {
        let project = tagged_project();
        // A queued review card still pointing at its dev slot, plus one still
        // unassigned — both belong on a review slot, and the planner puts them
        // there directly (the autoloader never consults the CLI guard).
        let review = [
            tf(review_task_pri("from-dev", Some("alpha"), 0)),
            tf(review_task_pri("unassigned", None, 1)),
        ];
        let free = vec![
            project.workspace("review-1").unwrap().clone(),
            project.workspace("review-2").unwrap().clone(),
        ];
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0);
        assert_eq!(
            plan,
            vec![
                ("from-dev".to_string(), "review-1".to_string()),
                ("unassigned".to_string(), "review-2".to_string()),
            ],
            "autoload must still place review-routed tasks onto review slots",
        );
    }

    #[test]
    fn plan_skips_tasks_already_serving_on_a_review_slot() {
        let project = tagged_project();
        // `t-serving` is already on review-1 (serving) → dropped; only the
        // genuinely queued `t-queued` is paired, onto the one free slot.
        let review = [
            tf(review_task_pri("t-serving", Some("review-1"), 0)),
            tf(review_task_pri("t-queued", Some("alpha"), 1)),
        ];
        let free = vec![project.workspace("review-2").unwrap().clone()];
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0);
        assert_eq!(plan, vec![("t-queued".to_string(), "review-2".to_string())]);
    }

    #[test]
    fn plan_caps_at_min_of_slots_and_queued() {
        let project = tagged_project();
        // Three queued cards, one free slot → only the first (board order) is
        // paired; the rest stay queued.
        let review = [
            tf(review_task_pri("t-1", None, 0)),
            tf(review_task_pri("t-2", None, 1)),
            tf(review_task_pri("t-3", None, 2)),
        ];
        let free = vec![project.workspace("review-1").unwrap().clone()];
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0);
        assert_eq!(plan, vec![("t-1".to_string(), "review-1".to_string())]);

        // No free slots → nothing planned even with queued work.
        assert!(plan_review_autoload(&review, &project, &[], &BTreeSet::new(), &BTreeMap::new(), 0).is_empty());
        // No queued work → nothing planned even with free slots.
        let serving = [tf(review_task_pri("t-x", Some("review-1"), 0))];
        assert!(plan_review_autoload(&serving, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0).is_empty());
    }

    #[test]
    fn plan_skips_a_parked_task_and_still_serves_the_rest() {
        let project = tagged_project();
        // Two queued cards, two free slots. `t-parked` was deliberately
        // unloaded by the operator, so it must NOT be re-grabbed even though a
        // slot is free — the other queued card is still served.
        let review = [
            tf(review_task_pri("t-parked", None, 0)),
            tf(review_task_pri("t-queued", Some("alpha"), 1)),
        ];
        let free = vec![
            project.workspace("review-1").unwrap().clone(),
            project.workspace("review-2").unwrap().clone(),
        ];
        let parked: BTreeSet<String> = std::iter::once("t-parked".to_string()).collect();
        let plan = plan_review_autoload(&review, &project, &free, &parked, &BTreeMap::new(), 0);
        // The parked card is dropped; the queued one lands on the first slot.
        assert_eq!(plan, vec![("t-queued".to_string(), "review-1".to_string())]);

        // With only the parked card queued, nothing loads at all.
        let only_parked = [tf(review_task_pri("t-parked", None, 0))];
        assert!(plan_review_autoload(&only_parked, &project, &free, &parked, &BTreeMap::new(), 0).is_empty());
    }

    // -- conflicting-slot guard (pure) --------------------------------------

    #[test]
    fn conflicting_review_slot_flags_only_a_different_review_slot() {
        let project = tagged_project();

        // Assigned to a DIFFERENT review slot → conflict (a second slot).
        let on_review_1 = review_task("t", "review-1");
        assert_eq!(
            conflicting_review_slot(&project, &on_review_1, "review-2"),
            Some("review-1".to_string()),
        );

        // Assigned to the SAME slot we're targeting → NOT a conflict: this is
        // the resume-onto-the-same-slot case a stranded (dead-pane) review
        // slot needs, so it must be allowed through to dispatch.
        assert_eq!(
            conflicting_review_slot(&project, &on_review_1, "review-1"),
            None,
        );

        // Assigned to a dev slot (a queued handoff card still pinned to the
        // slot that built it) → not a review-slot conflict.
        let on_dev = review_task("t", "alpha");
        assert_eq!(conflicting_review_slot(&project, &on_dev, "review-1"), None);

        // Unassigned → nothing to conflict with.
        let mut unassigned = review_task("t", "alpha");
        unassigned.assigned_to = None;
        assert_eq!(
            conflicting_review_slot(&project, &unassigned, "review-1"),
            None,
        );
    }

    #[test]
    fn load_review_task_allows_resume_onto_the_same_slot() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // A task stranded on review-1 (its pane died on quit) is still
        // assigned there on disk. Re-loading onto review-1 is a resume, so the
        // "already loaded on review slot" guard must NOT fire — the load
        // proceeds past the guard and only fails later at dispatch (no tmux in
        // the test env), never with the conflicting-slot rejection.
        shelbi_state::save_task("demo", &review_task("t-stranded", "review-1"), "body").unwrap();

        let err = load_review_task("demo", "t-stranded", "review-1").unwrap_err();
        assert!(
            !err.to_string().contains("already loaded on review slot"),
            "same-slot resume must clear the conflicting-slot guard, got: {err}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }



    // -- auto-load / manual race guards (on disk, reject before dispatch) ----

    #[test]
    fn load_review_task_rejects_a_task_already_serving_on_a_review_slot() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // The task was auto-loaded onto review-1 between a human opening the
        // confirm and pressing Enter. A manual load targeting review-2 must not
        // re-dispatch it onto a second slot — the guard rejects before dispatch.
        shelbi_state::save_task("demo", &review_task("t-x", "review-1"), "body").unwrap();

        let err = load_review_task("demo", "t-x", "review-2").unwrap_err();
        assert!(
            err.to_string().contains("already loaded on review slot"),
            "got: {err}"
        );
        // Untouched: still on the slot it was already serving from.
        let after = shelbi_state::load_task("demo", "t-x").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("review-1"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn load_review_task_rejects_a_slot_already_serving_another_task() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // review-1 is already busy with another review task; a second claim of
        // it (a poller tick and a human racing for the same slot) is refused
        // before dispatch, so two tasks can't land on one slot.
        shelbi_state::save_task("demo", &review_task("t-loaded", "review-1"), "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();

        let err = load_review_task("demo", "t-queued", "review-1").unwrap_err();
        assert!(
            err.to_string().contains("already serving another task"),
            "got: {err}"
        );
        // The queued task is untouched — still on the dev slot, no branch written.
        let after = shelbi_state::load_task("demo", "t-queued").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));
        assert!(after.task.branch.is_none());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- picker enumeration + eviction (reuse an occupied slot) -------------

    #[test]
    fn review_slots_lists_every_slot_with_its_free_or_occupied_state() {
        let project = tagged_project();
        // review-1 holds a task, review-2 is free. Both review slots appear in
        // declaration order (the dev slot `alpha` never does), each carrying
        // its occupant (or `None`) — the picker's data source.
        let active = [tf(review_task_pri("t-x", Some("review-1"), 0))];
        let slots = review_slots_from(&project, &active);
        assert_eq!(
            slots,
            vec![
                ReviewSlot {
                    name: "review-1".into(),
                    occupant: Some(ReviewSlotOccupant {
                        task_id: "t-x".into(),
                        title: "t-x".into(),
                        busy: None,
                    }),
                    pending: None,
                },
                ReviewSlot {
                    name: "review-2".into(),
                    occupant: None,
                    pending: None,
                },
            ]
        );
    }

    #[test]
    fn evict_review_slot_returns_the_occupant_to_the_queue() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // review-1 is serving `t-loaded`; a picker choice targets it for a new
        // task, so `t-loaded` must be bounced back to the queue first.
        shelbi_state::save_task("demo", &review_task("t-loaded", "review-1"), "body").unwrap();

        let evicted = evict_review_slot_locked("demo", "review-1", "t-queued").unwrap();
        assert_eq!(evicted.as_deref(), Some("t-loaded"));

        // Bounced back, not accepted/rejected: still in the Review column, but
        // its review-slot assignment is dropped so it reads as Queued/Pending.
        let after = shelbi_state::load_task("demo", "t-loaded").unwrap();
        assert_eq!(after.task.column, Column::review());
        assert_eq!(after.task.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn evict_review_slot_is_a_noop_for_a_free_slot_or_the_same_task() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // `t-self` already owns review-1 (a same-slot resume, keep == occupant)
        // and review-2 is free. Neither is an eviction: nobody else to bounce.
        shelbi_state::save_task("demo", &review_task("t-self", "review-1"), "body").unwrap();

        assert_eq!(
            evict_review_slot_locked("demo", "review-1", "t-self").unwrap(),
            None,
            "the slot's own occupant is never evicted (same-slot resume)"
        );
        assert_eq!(
            evict_review_slot_locked("demo", "review-2", "t-new").unwrap(),
            None,
            "a free slot has nothing to evict"
        );
        // `t-self` is untouched by either no-op eviction.
        let after = shelbi_state::load_task("demo", "t-self").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("review-1"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- startup / reload re-evaluation (disk-derived, no live session) ------

    #[test]
    fn autoload_review_queue_is_a_noop_when_every_review_slot_is_busy() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // Both review slots already serving, plus a queued card that can't be
        // placed. Capacity is respected: nothing loads (no dispatch attempted),
        // and the queued card is left untouched for a later free slot.
        shelbi_state::save_task("demo", &review_task("t-a", "review-1"), "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-b", "review-2"), "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();

        let loaded = autoload_review_queue("demo").unwrap();
        assert!(loaded.is_empty(), "expected no auto-loads, got {loaded:?}");
        let after = shelbi_state::load_task("demo", "t-queued").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn autoload_review_queue_leaves_a_parked_task_unloaded() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // A queued review card the operator deliberately unloaded (parked) —
        // still in the review column, on the dev slot, with a free review slot
        // available. The end-to-end auto-loader must skip it, so it stays
        // unloaded rather than being re-grabbed on the next tick (the churn
        // this fixes). No dispatch is attempted, so the assertion holds even
        // without tmux.
        shelbi_state::save_task("demo", &review_task("t-parked", "alpha"), "body").unwrap();
        shelbi_state::set_task_parked("demo", "t-parked").unwrap();

        let loaded = autoload_review_queue("demo").unwrap();
        assert!(loaded.is_empty(), "parked task must not auto-load, got {loaded:?}");
        let after = shelbi_state::load_task("demo", "t-parked").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));
        assert!(after.task.branch.is_none());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn autoload_review_queue_skips_a_non_warm_github_board() {
        // Freshness guard (plan Phase 0): auto-load must not consume a scarce
        // review slot off a stale/cold/failed board. A `github` project whose
        // board never warms (a failing `gh` runner, standing in for a rate-limit
        // park) must produce no auto-loads and no dispatch — the tick is skipped
        // and retried when the board is warm again.
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut project = tagged_project();
        project.name = "ghguard-autoload".into();
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::set_test_gh_runner(|_| Err(shelbi_core::Error::Other("boom".into())));

        let loaded = autoload_review_queue("ghguard-autoload").unwrap();
        assert!(
            loaded.is_empty(),
            "a non-warm board must yield no auto-loads, got {loaded:?}"
        );

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn autoload_review_queue_plans_from_disk_on_a_fresh_evaluation() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // The state a poller sees on the first tick after `shelbi reload` /
        // `quit`+restart: a queued review card and a free slot, re-derived from
        // disk with no live TUI session. The disk-derived plan (list_column +
        // free_review_workspaces, exactly what `autoload_review_queue` runs)
        // pairs them, proving the startup path would load without a keystroke.
        shelbi_state::save_task("demo", &review_task_pri("t-queued", Some("alpha"), 0), "body")
            .unwrap();

        let project = shelbi_state::load_project("demo").unwrap();
        let review = shelbi_state::list_column("demo", Column::review()).unwrap();
        let free = free_review_workspaces("demo").unwrap();
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &BTreeMap::new(), 0);
        assert_eq!(plan, vec![("t-queued".to_string(), "review-1".to_string())]);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- review-status routing gate (pure) ----------------------------------

    #[test]
    fn status_routes_to_review_gates_on_the_review_tag() {
        // The shipped `task` workflow tags its `review` status `[review]` → an
        // auto-load onto a review slot is permitted.
        assert!(status_routes_to_review(
            &shelbi_core::task_workflow(),
            "review"
        ));
        // The bare default workflow's `review` status carries no tag → it must
        // NOT be auto-grabbed onto a scarce review slot; it stays in the review
        // column for a deliberate human sidebar load.
        assert!(!status_routes_to_review(
            &shelbi_core::default_workflow(),
            "review"
        ));
        // An unknown status id is never review-routed.
        assert!(!status_routes_to_review(
            &shelbi_core::task_workflow(),
            "no-such-status"
        ));
    }

    // -- failure backoff / give-up (pure) -----------------------------------

    fn failure(attempts: u32, last_attempt: i64, gave_up: bool) -> ReviewLoadFailure {
        ReviewLoadFailure {
            attempts,
            last_attempt,
            gave_up,
        }
    }

    #[test]
    fn autoload_retry_suppressed_holds_off_within_backoff_then_releases() {
        let backoff = BASE_BACKOFF.as_secs() as i64;
        let window = CRASH_LOOP_WINDOW.as_secs() as i64;

        // A given-up pair is suppressed forever (left for the user).
        assert!(autoload_retry_suppressed(&failure(9, 0, true), 10_000));
        // A never-failed pair is free to attempt.
        assert!(!autoload_retry_suppressed(&failure(0, 0, false), 0));

        // One failure: suppressed until BASE_BACKOFF has elapsed since it.
        assert!(autoload_retry_suppressed(&failure(1, 100, false), 100 + backoff - 1));
        assert!(!autoload_retry_suppressed(&failure(1, 100, false), 100 + backoff));
        // Two failures: the window doubles (BASE_BACKOFF * 2).
        assert!(autoload_retry_suppressed(
            &failure(2, 100, false),
            100 + 2 * backoff - 1
        ));
        assert!(!autoload_retry_suppressed(
            &failure(2, 100, false),
            100 + 2 * backoff
        ));
        // A last attempt older than the crash-loop window has aged out: the
        // counter is stale, so the pair is retryable again (a fresh start).
        assert!(!autoload_retry_suppressed(&failure(2, 100, false), 100 + window));
    }

    #[test]
    fn note_autoload_failure_counts_backs_off_then_trips_giveup_once() {
        let window = CRASH_LOOP_WINDOW.as_secs() as i64;

        // Climb toward the cap: each failure within the window increments the
        // counter and does not give up until the cap is reached.
        let mut rec = ReviewLoadFailure::default();
        let mut t = 100;
        for n in 1..MAX_RESTARTS_IN_WINDOW {
            let (r, trips) = note_autoload_failure(&rec, t);
            assert_eq!(r, failure(n as u32, t, false));
            assert!(!trips, "no give-up before the cap (attempt {n})");
            rec = r;
            t += 10;
        }

        // The cap-th failure reaches the cap → latches give-up and trips the
        // event exactly once.
        let (rcap, trips_cap) = note_autoload_failure(&rec, t);
        assert_eq!(rcap, failure(MAX_RESTARTS_IN_WINDOW as u32, t, true));
        assert!(trips_cap, "reaching the cap must trip the gave-up event");

        // A further failure while already given up does not re-trip the event.
        let (r_after, trips_after) = note_autoload_failure(&rcap, t + 10);
        assert!(r_after.gave_up);
        assert!(!trips_after, "give-up fires once, never again");

        // A failure landing outside the crash-loop window resets the counter,
        // so a slow drip never accumulates to a give-up.
        let (drip, trips_drip) = note_autoload_failure(&failure(2, 100, false), 100 + window);
        assert_eq!(drip, failure(1, 100 + window, false));
        assert!(!trips_drip);
    }

    #[test]
    fn plan_suppresses_a_given_up_pair_but_still_places_it_on_another_slot() {
        let project = tagged_project();
        // t-1 has given up on review-1 specifically. t-2 is fresh.
        let review = [
            tf(review_task_pri("t-1", None, 0)),
            tf(review_task_pri("t-2", None, 1)),
        ];
        let free = vec![
            project.workspace("review-1").unwrap().clone(),
            project.workspace("review-2").unwrap().clone(),
        ];
        let mut failures: BTreeMap<String, BTreeMap<String, ReviewLoadFailure>> = BTreeMap::new();
        failures
            .entry("t-1".into())
            .or_default()
            .insert("review-1".into(), failure(3, 0, true));

        // review-1: t-1 is suppressed there, so the slot goes to t-2 instead.
        // review-2: t-1 is NOT suppressed there (per-`(task, slot)`), so it
        // still lands on the other slot rather than being abandoned wholesale.
        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &failures, 10_000);
        assert_eq!(
            plan,
            vec![
                ("t-2".to_string(), "review-1".to_string()),
                ("t-1".to_string(), "review-2".to_string()),
            ]
        );
    }

    #[test]
    fn plan_drops_a_given_up_pair_when_it_is_the_only_slot() {
        let project = tagged_project();
        // The bug's resting state: one queued task, one review slot, and the
        // pair has given up. Nothing is planned — no identical retry is emitted.
        let review = [tf(review_task_pri("t-doomed", None, 0))];
        let free = vec![project.workspace("review-1").unwrap().clone()];
        let mut failures: BTreeMap<String, BTreeMap<String, ReviewLoadFailure>> = BTreeMap::new();
        failures
            .entry("t-doomed".into())
            .or_default()
            .insert("review-1".into(), failure(3, 0, true));

        let plan = plan_review_autoload(&review, &project, &free, &BTreeSet::new(), &failures, 10_000);
        assert!(plan.is_empty(), "a given-up pair must not be re-planned");
    }

    // -- routing gate + failure ledger (on disk, end-to-end) ----------------

    #[test]
    fn autoload_skips_a_task_whose_review_status_is_not_review_tagged() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();

        // No workflows scaffolded → the task resolves to the bare default
        // workflow, whose `review` status carries no `review` tag. A free review
        // slot is available, but the loader must leave the task in the review
        // column rather than consuming a slot for an untagged handoff status.
        shelbi_state::save_task("demo", &review_task("t-untagged", "alpha"), "body").unwrap();

        let loaded = autoload_review_queue("demo").unwrap();
        assert!(loaded.is_empty(), "an untagged review status must not auto-load");
        // It was never even attempted, so no failure was recorded.
        assert!(shelbi_state::review_load_failures("demo").unwrap().is_empty());
        // Untouched on the dev slot.
        let after = shelbi_state::load_task("demo", "t-untagged").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A result issue in a `review`-tagged status is never auto-loaded: its
    /// review needs no slot. A `changes` issue beside it in the same status is
    /// (the attempt fails at dispatch here, which records it).
    #[test]
    fn autoload_leaves_a_result_issue_off_the_review_slots() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();
        shelbi_state::scaffold_project_statuses("demo").unwrap();
        shelbi_state::scaffold_project_workflow("demo").unwrap();
        let path = shelbi_state::workflow_path("demo", "deploy").unwrap();
        std::fs::write(
            &path,
            "name: deploy\nproduces: result\nstatuses:\n  \
             - { id: in-progress, owner: agent, agent: developer }\n  \
             - { id: review, owner: user, tags: [review] }\n  - { id: done, owner: user }\n",
        )
        .unwrap();
        let mut result_task = review_task("t-result", "alpha");
        result_task.workflow = Some("deploy".into());
        shelbi_state::save_task("demo", &result_task, "body").unwrap();
        shelbi_state::save_task("demo", &review_task("t-changes", "alpha"), "body").unwrap();

        let now = chrono::Utc::now().timestamp();
        assert!(autoload_review_queue_at("demo", now).unwrap().is_empty());
        let failures = shelbi_state::review_load_failures("demo").unwrap();
        assert!(!failures.contains_key("t-result"), "never attempted: {failures:?}");
        assert!(failures.contains_key("t-changes"), "the changes issue was attempted: {failures:?}");
        let after = shelbi_state::load_task("demo", "t-result").unwrap();
        assert_eq!(after.task.assigned_to.as_deref(), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn autoload_records_a_failure_and_backs_off_a_doomed_load() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();
        // Scaffold the shipped `task`/`subtask` workflows + statuses so the task
        // resolves to the review-tagged `task` workflow and is eligible to load.
        shelbi_state::scaffold_project_statuses("demo").unwrap();
        shelbi_state::scaffold_project_workflow("demo").unwrap();

        // Occupy review-2 so review-1 is the *only* free slot — otherwise a
        // pair backed off on review-1 would (correctly, per-`(task, slot)`)
        // spill onto review-2, which is a different pairing. Pinning to one slot
        // isolates the backoff-of-the-same-pair behavior under test.
        shelbi_state::save_task("demo", &review_task("t-occupied", "review-2"), "body").unwrap();

        // A queued, review-eligible task with the one free slot. Every load
        // attempt fails at dispatch (no tmux in the test env) — the
        // durable-failure shape the fix targets.
        shelbi_state::save_task("demo", &review_task("t-doomed", "alpha"), "body").unwrap();

        // Both ticks run on an injected clock, so the second lands inside the
        // backoff however long the failing dispatch took (on a loaded machine
        // it can take longer than `BASE_BACKOFF` to fail).
        let now = chrono::Utc::now().timestamp();

        // First tick: the pair is attempted and fails, so a failure record is
        // written. No success is ever reported.
        let loaded = autoload_review_queue_at("demo", now).unwrap();
        assert!(loaded.is_empty());
        let after_first = shelbi_state::review_load_failures("demo").unwrap();
        let rec = after_first
            .get("t-doomed")
            .and_then(|m| m.get("review-1"))
            .expect("the failed pair must be recorded for backoff");
        assert_eq!(rec.attempts, 1, "one attempt recorded on the first failure");
        assert!(!rec.gave_up);

        // Second tick within the backoff window: the planner suppresses the
        // pair, so it is NOT re-attempted and the counter does not climb — the
        // identical retry the bug emitted every tick is gone.
        let loaded = autoload_review_queue_at("demo", now + 1).unwrap();
        assert!(loaded.is_empty());
        let after_second = shelbi_state::review_load_failures("demo").unwrap();
        assert_eq!(
            after_second["t-doomed"]["review-1"].attempts, 1,
            "a within-backoff tick must not re-attempt the same pair"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `project` with every workspace on an SSH machine that Tailscale says is
    /// offline, saved in a home of its own.
    fn offline_home(mut project: Project) -> (std::path::PathBuf, Project) {
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        project.machines[0].kind = MachineKind::Ssh;
        project.machines[0].host = Some("devbox".into());
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::scaffold_project_statuses("demo").unwrap();
        shelbi_state::scaffold_project_workflow("demo").unwrap();
        let offline = shelbi_state::test_support::tailscale_offline(120);
        shelbi_state::test_support::write_tailnet_file(&home, 1, "devbox", offline);
        (home, project)
    }

    #[test]
    fn a_review_load_waits_for_an_offline_machine() {
        let _g = crate::test_lock::acquire();
        let (home, project) = offline_home(tagged_project());
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();
        let events = || std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();

        // Tick after tick, nothing is tried, logged or counted.
        for tick in 0..20 {
            let now = chrono::Utc::now().timestamp() + tick * 60;
            assert!(autoload_review_queue_at("demo", now).unwrap().is_empty());
        }
        assert!(shelbi_state::review_load_failures("demo").unwrap().is_empty());
        assert_eq!(events(), "");

        // Even past that filter, a load of Shelbi's own writes nothing.
        let refused = load_review_task_locked("demo", "t-queued", "review-1", StartedBy::Shelbi);
        assert!(matches!(refused, Err(Error::MachineOffline(_))), "{refused:?}");
        let issue = shelbi_state::load_task("demo", "t-queued").unwrap().task;
        assert_eq!(issue.assigned_to.as_deref(), Some("alpha"));

        // With one review slot on this computer, the issue goes there.
        let mut project = project;
        project.machines.push(Machine {
            name: "here".into(),
            kind: MachineKind::Local,
            work_dir: home.join("work"),
            host: None,
            tags: Vec::new(),
            forward: None,
        });
        project.workspaces[2].machine = "here".into();
        shelbi_state::save_project(&project).unwrap();
        autoload_review_queue_at("demo", chrono::Utc::now().timestamp()).unwrap();
        assert!(events().contains("review-2"), "{}", events());
        assert!(!events().contains("review-1"), "{}", events());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_gate_waits_for_an_offline_machine() {
        let _g = crate::test_lock::acquire();
        let (home, _) = offline_home(gate_project());
        write_gated_workflow();
        shelbi_state::save_task("demo", &gate_task("t-gate", None), "body").unwrap();
        let before = shelbi_state::load_task("demo", "t-gate").unwrap().task;

        for _ in 0..3 {
            let error = dispatch_active_gate("demo", "t-gate").unwrap_err();
            assert!(matches!(error, Error::MachineOffline(_)), "{error}");
        }
        assert_eq!(shelbi_state::load_task("demo", "t-gate").unwrap().task, before);
        assert!(!shelbi_state::events_log_path().unwrap().exists(), "an event every tick would say nothing");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A project with three dev slots (`alpha`, `beta`, `gamma`, no tags) plus a
    /// `review`-tagged slot declared *first*, so the tests can prove the gate
    /// picker skips review slots and honors declaration order among dev slots.
    fn gate_project() -> Project {
        let mut project = tagged_project();
        project.workspaces = vec![
            WorkspaceSpec {
                name: "review-1".into(),
                machine: "hub".into(),
                tags: vec!["review".into()],
                slot: None,
            },
            WorkspaceSpec {
                name: "alpha".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            },
            WorkspaceSpec {
                name: "beta".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            },
            WorkspaceSpec {
                name: "gamma".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            },
        ];
        project
    }

    /// A task parked in the `adversarial-review` gate, still pinned to the
    /// developer slot that built it (the stale assignment the fix must not let
    /// suppress the gate dispatch).
    fn gate_task(id: &str, stale_assignee: Option<&str>) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::from_status_id("adversarial-review"),
            priority: 0,
            assigned_to: stale_assignee.map(str::to_string),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    fn busy_set(slots: &[&str]) -> HashSet<String> {
        slots.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plan_active_gate_workspace_takes_the_first_free_dev_slot_skipping_review() {
        // No required tags, nothing busy: the picker takes the first free slot in
        // declaration order, skipping the `review`-tagged one declared ahead of
        // the dev slots (a gate agent is not the reviewer).
        let project = gate_project();
        let required = BTreeSet::new();
        let chosen = plan_active_gate_workspace(&project, &required, &busy_set(&[]));
        assert_eq!(chosen.map(|w| w.name.as_str()), Some("alpha"));
    }

    #[test]
    fn plan_active_gate_workspace_ignores_the_stale_dev_assignment() {
        // The gate card still names `gamma` in `assigned_to` (the released dev
        // slot) — but the released dev slot is NOT busy (its worker is gone), so
        // the busy set is empty. The picker must NOT reuse the stale assignee; a
        // gate is a fresh dispatch, so it takes the first free slot (`alpha`).
        let project = gate_project();
        let required = BTreeSet::new();
        // The stale `assigned_to=gamma` is deliberately absent from `busy`:
        // `busy_slots` never counts the gate task's own assignment — see
        // `gate_picker_counts_active_gates_but_not_a_ready_preassignment`.
        let chosen = plan_active_gate_workspace(&project, &required, &busy_set(&[]));
        assert_eq!(
            chosen.map(|w| w.name.as_str()),
            Some("alpha"),
            "a stale assigned_to must not be reused (nor suppress) the gate dispatch",
        );
    }

    /// Whether [`release_prior_assignee`] released `alpha` for the gate card
    /// `t-gate`, given the board already seeded on disk.
    fn released_prior_assignee() -> bool {
        let mut released = false;
        release_prior_assignee(&tagged_project(), "t-gate", "alpha", |_, workspace| {
            assert_eq!(workspace, "alpha");
            released = true;
        });
        released
    }

    fn with_gate_board(seed: impl FnOnce()) -> std::path::PathBuf {
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();
        write_gated_workflow();
        // Card A: its gate has just been dispatched onto `beta`, away from `alpha`.
        shelbi_state::save_task("demo", &gate_task("t-gate", Some("beta")), "body").unwrap();
        seed();
        home
    }

    /// The incident shape: `alpha` handed card A off and has since been
    /// re-dispatched to card B. The gate dispatch for A must leave B's worker up.
    #[test]
    fn a_gate_dispatch_doesnt_kill_a_prior_slot_thats_now_working_on_another_card() {
        let _g = crate::test_lock::acquire();
        let home = with_gate_board(|| {
            let mut other = todo_task("t-other", &[]);
            other.column = Column::in_progress();
            other.assigned_to = Some("alpha".into());
            shelbi_state::save_task("demo", &other, "body").unwrap();
        });

        assert!(!released_prior_assignee(), "card B's worker must survive");
        let events =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(
            events.contains("skipped") && events.contains("t-other"),
            "the non-release must be visible on events.log: {events}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_gate_dispatch_doesnt_kill_a_prior_slot_running_another_gate() {
        let _g = crate::test_lock::acquire();
        let home = with_gate_board(|| {
            shelbi_state::save_task("demo", &gate_task("t-other-gate", Some("alpha")), "body")
                .unwrap();
        });

        assert!(!released_prior_assignee());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_gate_dispatch_releases_a_prior_slot_with_no_other_card() {
        let _g = crate::test_lock::acquire();
        let home = with_gate_board(|| {});

        assert!(released_prior_assignee(), "nothing else holds the slot");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A queued review keeps naming the dev slot that built it, but that slot's
    /// worker closed at the handoff, so a gate may land there.
    #[test]
    fn a_queued_review_doesnt_keep_its_dev_slot_from_a_gate() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&gate_project()).unwrap();
        write_gated_workflow();
        shelbi_state::save_task("demo", &review_task("t-queued", "alpha"), "body").unwrap();

        let busy = shelbi_state::BoardOccupancy::read(&gate_project())
            .unwrap()
            .busy_slots(Some("t-gate"));
        let project = gate_project();
        let chosen = plan_active_gate_workspace(&project, &BTreeSet::new(), &busy);
        assert_eq!(chosen.map(|w| w.name.as_str()), Some("alpha"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn plan_active_gate_workspace_skips_slots_busy_with_other_tasks() {
        // `alpha` is busy with a different task (an in-progress card or another
        // gate), so the picker walks to the next free dev slot (`beta`).
        let project = gate_project();
        let required = BTreeSet::new();
        let chosen = plan_active_gate_workspace(&project, &required, &busy_set(&["alpha"]));
        assert_eq!(chosen.map(|w| w.name.as_str()), Some("beta"));
    }

    #[test]
    fn plan_active_gate_workspace_is_none_when_every_dev_slot_is_busy() {
        // Every dev slot holds another active task; only review slots remain, and
        // those are never gate candidates — so there is nowhere to dispatch.
        let project = gate_project();
        let required = BTreeSet::new();
        let busy = busy_set(&["alpha", "beta", "gamma"]);
        assert!(plan_active_gate_workspace(&project, &required, &busy).is_none());
    }

    /// Write a `default` workflow (plus its `statuses.yaml` catalog) declaring
    /// an `adversarial-review` agent-owned active gate between `in-progress` and
    /// the human `review` handoff, so on-disk tasks resolve its category.
    fn write_gated_workflow() {
        let wf_dir = shelbi_state::workflows_dir("demo").unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(
            wf_dir.join("statuses.yaml"),
            r#"
statuses:
  - { id: backlog,            name: Backlog,           category: backlog }
  - { id: todo,               name: Todo,              category: ready }
  - { id: in-progress,        name: InProgress,        category: active }
  - { id: adversarial-review, name: AdversarialReview, category: active }
  - { id: review,             name: Review,            category: handoff }
  - { id: done,               name: Done,              category: done }
"#,
        )
        .unwrap();
        std::fs::write(
            wf_dir.join("default.yaml"),
            r#"
name: default
statuses:
  - { id: backlog,            owner: user }
  - { id: todo,               owner: agent, agent: orchestrator }
  - { id: in-progress,        owner: agent, agent: developer }
  - { id: adversarial-review, owner: agent, agent: adversarial-review }
  - { id: review,             owner: user }
  - { id: done,               owner: user }
"#,
        )
        .unwrap();
    }

    #[test]
    fn gate_picker_counts_active_gates_but_not_a_ready_preassignment() {
        // The double-booking guard: a workspace serving another agent-owned
        // active gate must count as busy (so two parked gates never land on one
        // slot), while a pre-assigned `ready` card — which has no live worker —
        // must NOT, and the dispatched task's own (stale) assignment is excluded.
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&tagged_project()).unwrap();
        write_gated_workflow();

        // Another gate card serving on `alpha`.
        shelbi_state::save_task("demo", &gate_task("t-busy-gate", Some("alpha")), "body").unwrap();
        // A ready card pre-assigned to `review-1` (no live worker yet).
        let mut preassigned = todo_task("t-ready", &[]);
        preassigned.assigned_to = Some("review-1".into());
        shelbi_state::save_task("demo", &preassigned, "body").unwrap();
        // The gate we're about to dispatch, still pinned to its released dev slot.
        shelbi_state::save_task("demo", &gate_task("t-self", Some("review-2")), "body").unwrap();

        let busy = shelbi_state::BoardOccupancy::read(&tagged_project())
            .unwrap()
            .busy_slots(Some("t-self"));
        assert!(busy.contains("alpha"), "an active gate must count as busy: {busy:?}");
        assert!(
            !busy.contains("review-1"),
            "a ready pre-assignment must not count as busy: {busy:?}",
        );
        assert!(
            !busy.contains("review-2"),
            "the dispatched task's own assignment must be excluded: {busy:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Save `tagged_project` as a github-backed project, with the gated
    /// workflow, served by a fake `gh` (authenticated as `octocat`) holding one
    /// issue `t-gate` parked in the `adversarial-review` gate and assigned to
    /// `assignees` on the tracker.
    fn github_gate_fixture(assignees: &[&str]) {
        let mut project = gate_project();
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();
        write_gated_workflow();
        let logins: Vec<String> =
            assignees.iter().map(|l| format!(r#"{{"login":"{l}"}}"#)).collect();
        let logins = logins.join(",");
        let rest = format!(
            r#"{{"number":9,"title":"G","body":"","state":"open","assignees":[{logins}],"labels":[{{"name":"shelbi:id/t-gate"}},{{"name":"shelbi:status/adversarial-review"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
        );
        let node = format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"issue":{{"number":9,"title":"G","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","assignees":{{"nodes":[{logins}]}},"labels":{{"nodes":[{{"name":"shelbi:id/t-gate"}},{{"name":"shelbi:status/adversarial-review"}}]}}}}}}}}}}"#
        );
        shelbi_state::set_test_gh_runner(move |args: &[&str]| {
            let joined = args.join(" ");
            if args.contains(&"user") && !joined.contains("repos/") {
                return Ok("octocat\n".to_string());
            }
            if args.contains(&"graphql") && joined.contains("IdSearch") {
                return Ok(
                    r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":9}]}}}"#
                        .to_string(),
                );
            }
            if args.contains(&"graphql") {
                return Ok(node.clone());
            }
            Ok(rest.clone())
        });
    }

    #[test]
    fn dispatch_active_gate_refuses_a_teammates_gate_card() {
        // Auto-dispatch: on a shared remote tracker a teammate's card can sit in
        // an agent-owned gate too. The daemon's gate dispatch runs the shared
        // ownership check and refuses it (it never takes on its own).
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        github_gate_fixture(&["alice"]);

        let err = dispatch_active_gate("demo", "t-gate").unwrap_err().to_string();
        assert!(err.contains("assigned to @alice"), "{err}");

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dispatch_active_gate_refuses_an_unassigned_gate_card() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        github_gate_fixture(&[]);

        let err = dispatch_active_gate("demo", "t-gate").unwrap_err().to_string();
        assert!(err.contains("not assigned to anyone"), "{err}");

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dispatch_active_gate_passes_the_ownership_check_for_the_users_card() {
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        github_gate_fixture(&["octocat"]);

        // The launch can't run in a unit test; the refusal just must not be
        // the ownership gate.
        if let Err(e) = dispatch_active_gate("demo", "t-gate") {
            let e = e.to_string();
            assert!(!e.contains("Shelbi only starts issues assigned to you"), "{e}");
            assert!(!e.contains("not assigned to anyone"), "{e}");
            assert!(!e.contains("not parked in an agent-owned active gate"), "{e}");
        }

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dispatch_active_gate_refuses_a_non_gate_status() {
        // A task that isn't parked in an agent-owned active gate (here a plain
        // `in-progress` card — the primary active status, owned by the
        // ready-dispatch / supervisor paths) is not dispatchable by this path.
        let _g = crate::test_lock::acquire();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let project = tagged_project();
        shelbi_state::save_project(&project).unwrap();
        let mut inprog = todo_task("t-dev", &[]);
        inprog.column = Column::in_progress();
        inprog.assigned_to = Some("alpha".into());
        shelbi_state::save_task("demo", &inprog, "body").unwrap();

        let err = dispatch_active_gate("demo", "t-dev").unwrap_err();
        assert!(
            err.to_string().contains("not parked in an agent-owned active gate"),
            "unexpected error: {err}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }
}
