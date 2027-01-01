//! Transition executor — fire the action primitives a workflow's
//! `from -> to` transition declares.
//!
//! The workflow schema lets an author attach an ordered `actions:` list
//! (and an optional `target:` branch override) to each transition edge —
//! see [`shelbi_core::Transition`] and `Plans/workflows.md` §12. Every
//! [`TransitionAction`] maps 1:1 onto a function in [`crate::actions`].
//! This module is the glue that, given a concrete task and a `from -> to`
//! move, resolves the target's `{{var}}` placeholders and runs the
//! declared actions in order — the automatic counterpart to invoking the
//! `shelbi action <verb>` primitives by hand.
//!
//! Before this module existed, `Transition.actions` / `Transition.target`
//! were parsed, validated, and round-tripped but never executed (the
//! dead-code half of core-model finding F5). The primitives themselves
//! already took a `target_override`; all that was missing was the walker
//! that turns a declared edge into the ordered primitive calls.
//!
//! **Short-circuit semantics.** The first action that errors stops the
//! run; the remaining actions do not fire. This matches the ordering
//! contract documented on [`shelbi_core::Transition::actions`] ("failures
//! short-circuit the rest") — a `[merge, delete_branch]` edge must never
//! delete the branch when the merge itself failed.
//!
//! **Skipped actions.** An action the project can't run is skipped rather
//! than run or failed: everything in a No Git project, `push_branch` with no
//! remote, `open_pr` / `close_pr` off GitHub
//! ([`Capabilities::skips`](shelbi_state::git_host::Capabilities::skips)). Its
//! line reads `skipped:<reason>`. The skips are recorded once per edge, as one
//! `actions-skipped` line on `events.log` that the activity feed shows as
//! `Skipped: open pull request (this project isn't on GitHub)`. An edge that
//! runs in two parts (a gated merge, then its cleanup after the move) records
//! them in its first part, for the whole edge: what's skipped depends only on
//! what the project has. A failed edge records nothing, so a retry doesn't
//! record twice. An integration that is configured and fails (a signed-out
//! `gh`, an unreachable remote) is never a skip.

use std::time::{Duration, Instant};

use shelbi_core::{Error, Host, Project, Result, Issue, TransitionAction, Workflow};
use shelbi_state::git_host::{Capabilities, SkipReason};

use crate::actions;

#[path = "transition_move.rs"]
mod issue_move;
pub use issue_move::{
    move_issue, move_issue_with, GitTransitionRunner, MoveError, MoveOutcome, MoveRequest,
    MoveWarning, TransitionEdge, TransitionRunner,
};

/// How long to sleep between [`Transition::ready`] poll attempts.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// One executed action plus the one-line result it produced — the same
/// wire line the matching `shelbi action` subcommand prints, so a caller
/// can log or grep the outcome without re-deriving it. [`merge`] can
/// contribute multiple lines (the merge line plus one per restacked
/// child); they are joined with `\n` into a single `line`.
///
/// [`merge`]: crate::actions::merge
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    pub action: TransitionAction,
    pub line: String,
}

impl ActionOutcome {
    /// Why the project couldn't run the action, when it was skipped
    /// ([`Capabilities::skips`]) and so did nothing.
    pub fn skipped(&self) -> Option<SkipReason> {
        skip_reason(&self.line)
    }
}

/// The reason in an action's `skipped:<reason>` line, `None` for one that ran.
/// (`delete_branch` has reasons of its own for leaving a branch alone, which
/// aren't [`SkipReason`]s.)
fn skip_reason(line: &str) -> Option<SkipReason> {
    line.strip_prefix("skipped:").and_then(SkipReason::parse)
}

/// The result of a successful [`run_gated_merge`]: the merged detail line
/// (the same text the `merge … status=ok` event carries) plus the list of
/// actions the gate already ran — the edge's pre-merge prefix (e.g.
/// `push_branch`) followed by `Merge`.
///
/// The caller must pass [`GatedMerge::ran`] as the `skip` set to
/// [`execute_transition_except`] when it fires the edge's remaining actions
/// after the move, so neither the prefix nor the merge is run twice (a second
/// `push_branch` is a no-op, but a second `merge` fails "no commits beyond
/// target" and short-circuits the rest of the cleanup).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatedMerge {
    pub detail: String,
    pub ran: Vec<TransitionAction>,
}

impl GatedMerge {
    /// Whether anything merged. False when the project can't merge (No Git):
    /// the gate passed, and there was nothing to land.
    pub fn merged(&self) -> bool {
        skip_reason(&self.detail).is_none()
    }
}

/// Walk the `from -> to` transition's declared actions and fire each one
/// in declaration order, returning one [`ActionOutcome`] per action.
///
/// An undeclared edge — or one whose `actions:` list is empty — is a
/// clean no-op: an empty `Vec`, not an error, matching the "no
/// side-effects" semantics of [`Workflow::actions_for_transition`].
///
/// The transition's `target:` override (if any) is resolved once up front
/// via [`Workflow::resolve_transition_target`] — substituting `{{var}}`
/// placeholders from the task's frontmatter params — and threaded into
/// the `merge` / `open_pr` primitives; every other primitive ignores it.
/// With no `target:` on the edge, a `merge` / `open_pr` edge falls back
/// to the workflow's resolved `git.base_branch` (the documented default
/// in [`Workflow::resolve_transition_target`]), and only then to the
/// project base inside the primitive itself. The fallback is resolved
/// lazily — an edge whose actions never consume a target skips it, so a
/// `git.base_branch` placeholder the task can't satisfy doesn't fail a
/// pure bounce edge. A `target:` (or consulted `git.base_branch`) naming
/// a param the task doesn't provide fails the whole transition before
/// any action runs (`Error::MissingTaskParams`).
pub fn execute_transition(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
) -> Result<Vec<ActionOutcome>> {
    let caps = shelbi_state::git_host::for_project(project);
    let outcomes =
        run_transition_actions(project, project_name, task, task_body, workflow, from, to, &[], &caps)
            .map_err(|(_, e)| e)?;
    record_skips(project_name, task, workflow, from, to, &caps);
    Ok(outcomes)
}

/// Fire ONLY the `merge` action of the `from -> to` edge — with the same
/// target resolution [`execute_transition`] uses (edge `target:` override,
/// else the workflow's resolved `git.base_branch`) — and return its outcome.
/// `Ok(None)` when the edge declares no `merge`.
///
/// The poller's handoff-less auto-advance uses this to land, and gate the
/// task's done-move on, the merge *before* marking the task done — so a failed
/// or no-op merge leaves the task un-done rather than showing done with nothing
/// integrated. The edge's remaining cleanup (`delete_branch`, `run:`/`ready:`)
/// runs afterward via [`execute_transition_except`] with `merge` skipped, so
/// the now-no-op merge (which would fail with "no commits beyond target")
/// doesn't wedge the cleanup.
pub fn execute_merge_action(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
) -> Result<Option<ActionOutcome>> {
    let caps = shelbi_state::git_host::for_project(project);
    let outcome = merge_action(project, project_name, task, task_body, workflow, from, to, &caps, None)?;
    if outcome.is_some() {
        // The first part of the edge: its cleanup runs after the move.
        record_skips(project_name, task, workflow, from, to, &caps);
    }
    Ok(outcome)
}

/// [`execute_merge_action`] without recording the edge's skips, for a caller
/// that records them itself.
#[allow(clippy::too_many_arguments)]
fn merge_action(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
    caps: &Capabilities,
    reviewed: Option<&str>,
) -> Result<Option<ActionOutcome>> {
    if !workflow
        .actions_for_transition(from, to)
        .contains(&TransitionAction::Merge)
    {
        return Ok(None);
    }
    let target = resolve_effective_target(workflow, task, from, to)?;
    let line = match reviewed {
        // Held to the reviewed commit: the same merge (skipped where the
        // project can't run it), told which commit it lands.
        Some(_) => match caps.skips(TransitionAction::Merge) {
            Some(reason) => format!("skipped:{}", reason.token()),
            None => merge_line(&actions::merge_reviewed(
                project,
                project_name,
                task,
                target.as_deref(),
                reviewed,
            )?),
        },
        None => run_action(
            project,
            project_name,
            task,
            task_body,
            TransitionAction::Merge,
            target.as_deref(),
            caps,
        )?,
    };
    Ok(Some(ActionOutcome {
        action: TransitionAction::Merge,
        line,
    }))
}

/// Run — and GATE an "accept" move on — the `merge` action of the
/// `from -> to` edge, emitting a `merge` event on the wire either way.
///
/// This is the shared entry point for every human/agent accept path that
/// advances a task by *moving its card* rather than by writing a ready
/// marker: the CLI `shelbi task move --to <done>` and the board Approve
/// button. Those paths used to move the card and emit only a
/// `task_transition`, never firing the edge's `merge` — so a `review -> done`
/// edge on a repo with a PR-only ruleset showed the board `done` while the
/// PR stayed open and `main` never advanced (the silent-no-op incident this
/// guards against). Gating the move on the merge here is the fix.
///
/// The edge's actions that precede `merge` — its **pre-merge prefix** — run
/// inside the gate, in declared order, immediately before the merge. So a
/// `[push_branch, merge]` edge publishes the branch's current tip to origin
/// *before* the PR is squash-merged, guaranteeing the merge integrates every
/// commit on the branch at the moment of approval. Without this the merge ran
/// on origin's stale head and the `push_branch` only fired *after* the card
/// moved, pushing the newer commit onto an already-merged branch where nothing
/// picks it up — a green merge with a change silently missing from `main`.
///
/// A prefix action that fails aborts the gate exactly as a failed merge does:
/// a `merge … status=failed` event is emitted (its detail naming the failed
/// action) and the caller MUST leave the card in review.
///
/// Returns:
/// - `Ok(Some(gm))` — the edge declared `merge` and the prefix + merge all
///   succeeded; a `merge … status=ok` event carrying the integration SHA was
///   emitted, unless the merge was skipped ([`GatedMerge::merged`]). The
///   caller should proceed with the column move, then fire the edge's
///   remaining actions with [`execute_transition_except`] skipping
///   [`gm.ran`](GatedMerge::ran) (the prefix plus `merge`, so neither is
///   re-run).
/// - `Ok(None)` — the edge declares no `merge`; nothing ran and no event was
///   emitted. The caller proceeds with a plain move (unchanged behavior).
/// - `Err(_)` — a prefix action or the merge failed; a `merge … status=failed`
///   event was emitted and the caller MUST NOT advance the task to `done`
///   (leaving a stranded PR reading as done, or a lost commit, is the exact
///   failure we refuse).
///
/// `workspace_label` is the `workspace=` field on the emitted merge event —
/// the task's assigned slot when it has one, else a caller-supplied fallback
/// (`cli`, `board`). The event `base=` is the edge's effective merge target.
#[allow(clippy::too_many_arguments)]
pub fn run_gated_merge(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
    workspace_label: &str,
) -> Result<Option<GatedMerge>> {
    run_gated_merge_reviewed(project, project_name, task, task_body, workflow, from, to, workspace_label, None)
}

/// [`run_gated_merge`], its merge held to `reviewed`, the commit the person
/// accepting reviewed ([`actions::merge_reviewed`]). `None`: as
/// [`run_gated_merge`]. The pre-merge prefix runs as ever: a `push_branch`
/// that publishes a commit nobody reviewed leaves the merge refused.
#[allow(clippy::too_many_arguments)]
pub fn run_gated_merge_reviewed(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
    workspace_label: &str,
    reviewed: Option<&str>,
) -> Result<Option<GatedMerge>> {
    let edge_actions = workflow.actions_for_transition(from, to);
    let merge_pos = match edge_actions
        .iter()
        .position(|a| *a == TransitionAction::Merge)
    {
        Some(pos) => pos,
        None => return Ok(None),
    };
    // The actions declared before `merge`, run in order inside the gate.
    let prefix: Vec<TransitionAction> = edge_actions[..merge_pos].to_vec();

    // `base=` for the event: the edge's effective target, falling back to the
    // project base when the edge names none. Resolved here (not inside the
    // primitive) so both the ok and failed events carry a meaningful base;
    // `target` (the same value pre-`unwrap_or`) is threaded into every action
    // the same way [`execute_transition`] does.
    let target = resolve_effective_target(workflow, task, from, to)?;
    let base = target
        .clone()
        .unwrap_or_else(|| project.base_branch().to_string());
    let caps = shelbi_state::git_host::for_project(project);

    // Fire the pre-merge prefix (e.g. `push_branch`) before the merge. A
    // failure here aborts the gate — the branch's newer commit stays local and
    // the card must stay in review — surfaced through the same failed merge
    // event so the reason is visible.
    for &action in &prefix {
        match run_action(project, project_name, task, task_body, action, target.as_deref(), &caps) {
            Ok(line) => {
                tracing::info!(task = %task.id, action = %action, line = %line, "gated pre-merge action fired");
            }
            Err(e) => {
                let detail = format!("pre-merge {action} failed: {e}");
                if let Err(ev) = shelbi_state::append_merge_event(
                    &task.id,
                    workspace_label,
                    &base,
                    "failed",
                    &detail,
                ) {
                    tracing::warn!(task = %task.id, error = %ev, "append_merge_event (failed) failed");
                }
                return Err(e);
            }
        }
    }

    match merge_action(project, project_name, task, task_body, workflow, from, to, &caps, reviewed) {
        Ok(Some(outcome)) => {
            let detail = outcome.line.replace('\n', "; ");
            // A skipped merge merged nothing, so nothing says it did.
            if outcome.skipped().is_none() {
                if let Err(e) =
                    shelbi_state::append_merge_event(&task.id, workspace_label, &base, "ok", &detail)
                {
                    tracing::warn!(task = %task.id, error = %e, "append_merge_event (ok) failed");
                }
            }
            // The first part of the edge: its cleanup runs after the move.
            record_skips(project_name, task, workflow, from, to, &caps);
            let mut ran = prefix;
            ran.push(TransitionAction::Merge);
            Ok(Some(GatedMerge { detail, ran }))
        }
        // The `merge_pos` guard above already returned for the no-merge edge,
        // so `execute_merge_action` returning `None` here would be a logic
        // error; treat it as "nothing merged" rather than panicking.
        Ok(None) => Ok(None),
        Err(e) => {
            let detail = e.to_string();
            // A rebase conflict gets its own matchable `reason=` here too, so
            // the line reads the same whichever path hit it.
            let logged = match crate::merge_conflict::RebaseConflict::from_error(&e) {
                Some(c) => shelbi_state::append_merge_conflict_event(
                    &task.id,
                    workspace_label,
                    &c.parent,
                    c.parent_tip.as_deref(),
                    &detail,
                ),
                None => shelbi_state::append_merge_event(
                    &task.id,
                    workspace_label,
                    &base,
                    "failed",
                    &detail,
                ),
            };
            if let Err(ev) = logged {
                tracing::warn!(task = %task.id, error = %ev, "append_merge_event (failed) failed");
            }
            Err(e)
        }
    }
}

/// Like [`execute_transition`] but skips any [`TransitionAction`] listed in
/// `skip`: the rest of an edge whose first part already ran (and recorded the
/// whole edge's skipped actions), so it records none. The poller's
/// handoff-less auto-advance passes
/// `&[TransitionAction::Merge]` here after it has already run (and gated on)
/// the merge via [`execute_merge_action`]: skipping the merge avoids
/// re-running it (a second merge would fail "no commits beyond target" and
/// short-circuit the edge's cleanup before `delete_branch` fires). The `run:`
/// / `ready:` commands always run — they never re-run the merge.
#[allow(clippy::too_many_arguments)]
pub fn execute_transition_except(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
    skip: &[TransitionAction],
) -> Result<Vec<ActionOutcome>> {
    let caps = shelbi_state::git_host::for_project(project);
    run_transition_actions(project, project_name, task, task_body, workflow, from, to, skip, &caps)
        .map_err(|(_, e)| e)
}

/// Run the `from -> to` edge's `run:` commands and `ready:` probe, and nothing
/// else: the half of a non-merge terminal edge that gates a hand move (see
/// [`Workflow::non_merge_terminal_edge`]). A failure means the card must stay
/// where it is. A no-op for an edge with no commands.
pub fn run_edge_commands(
    project: &Project,
    task: &Issue,
    workflow: &Workflow,
    from: &str,
    to: &str,
) -> Result<()> {
    match workflow.transition(from, to) {
        Some(edge) if !edge.run.is_empty() || edge.ready.is_some() => {
            run_shell_commands(project, task, workflow, edge)
        }
        _ => Ok(()),
    }
}

/// Fire the `from -> to` edge's git actions, in order, after a hand move has
/// landed the card in a done or archived status along an edge that doesn't
/// merge ([`Workflow::non_merge_terminal_edge`]). Its `run:` commands already
/// ran before the move ([`run_edge_commands`]), so they don't run here.
///
/// `delete_branch` keeps a branch that holds the only copy of some commits
/// ([`actions::delete_branch_keeping_only_copy`]), and says so on the issue: a
/// comment, plus a `branch-kept` line on `events.log`. An action the project
/// can't run is skipped first, as on every edge: in a No Git project nothing
/// runs `git`. Short-circuits on the first failing action, like every edge.
#[allow(clippy::too_many_arguments)]
pub fn execute_terminal_edge_actions(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
) -> Result<Vec<ActionOutcome>> {
    let target = resolve_effective_target(workflow, task, from, to)?;
    let caps = shelbi_state::git_host::for_project(project);
    let mut outcomes = Vec::new();
    for &action in workflow.actions_for_transition(from, to) {
        let line = match action {
            _ if caps.skips(action).is_some() => {
                run_action(project, project_name, task, task_body, action, target.as_deref(), &caps)?
            }
            TransitionAction::DeleteBranch => {
                let outcome = actions::delete_branch_keeping_only_copy(project, task)?;
                if let actions::DeleteOutcome::KeptOnlyCopy { commits } = outcome {
                    note_kept_branch(project_name, task, commits);
                }
                outcome.as_line()
            }
            // `non_merge_terminal_edge` never hands over a merge edge; the
            // gated merge runs those.
            TransitionAction::Merge => continue,
            _ => run_action(project, project_name, task, task_body, action, target.as_deref(), &caps)?,
        };
        tracing::info!(task = %task.id, action = %action, line = %line, "terminal edge action fired");
        outcomes.push(ActionOutcome { action, line });
    }
    record_skips(project_name, task, workflow, from, to, &caps);
    Ok(outcomes)
}

/// The edge's built-in actions the project can't run, with why, in the
/// edge's order. A `merge` on a terminal edge that doesn't merge isn't run,
/// but it is skipped all the same where it would be.
fn edge_skips(
    workflow: &Workflow,
    from: &str,
    to: &str,
    caps: &Capabilities,
) -> Vec<(TransitionAction, SkipReason)> {
    workflow
        .actions_for_transition(from, to)
        .iter()
        .filter_map(|&action| caps.skips(action).map(|reason| (action, reason)))
        .collect()
}

/// Record the edge's skipped actions once, on `events.log`, for the issue's
/// activity. Best effort: the edge has run either way.
fn record_skips(
    project_name: &str,
    task: &Issue,
    workflow: &Workflow,
    from: &str,
    to: &str,
    caps: &Capabilities,
) {
    let skips = edge_skips(workflow, from, to, caps);
    if skips.is_empty() {
        return;
    }
    tracing::info!(
        task = %task.id,
        skipped = %shelbi_state::git_host::skipped_sentence(&skips),
        "transition actions skipped"
    );
    if let Err(e) = shelbi_state::append_actions_skipped_event(project_name, &task.id, from, to, &skips) {
        tracing::warn!(task = %task.id, error = %e, "append_actions_skipped_event failed");
    }
}

/// Tell the issue's readers that its branch was kept, and why. Best effort:
/// the branch is safe either way.
fn note_kept_branch(project_name: &str, task: &Issue, commits: usize) {
    let branch = task.branch.as_deref().unwrap_or_default();
    if let Err(e) = shelbi_state::append_branch_kept_event(project_name, &task.id, branch, commits)
    {
        tracing::warn!(task = %task.id, error = %e, "append_branch_kept_event failed");
    }
    let body = kept_branch_comment(branch, commits);
    match shelbi_state::issue_store_for(project_name).and_then(|s| s.add_comment(&task.id, &body)) {
        Ok(_) => {}
        Err(e) => tracing::warn!(task = %task.id, error = %e, "couldn't comment that the branch was kept"),
    }
}

/// The comment left on an issue whose branch was kept.
fn kept_branch_comment(branch: &str, commits: usize) -> String {
    let what = if commits == 1 {
        "1 commit that exists".to_string()
    } else {
        format!("{commits} commits that exist")
    };
    format!(
        "Shelbi kept the branch `{branch}`: it has {what} nowhere else, so deleting it \
         would lose them. Delete it yourself once you no longer need them \
         (`git branch -D {branch}`, and `git push origin --delete {branch}` if it's on origin)."
    )
}

/// Which transition action failed, paired with the error it raised — the
/// error half of [`execute_transition_reporting`]. `action` is `None` when the
/// failure came from target resolution or a `run:`/`ready:` shell command
/// rather than a named git action.
#[derive(Debug)]
pub struct FailedAction {
    pub action: Option<TransitionAction>,
    pub error: Error,
}

/// Like [`execute_transition`] but, on failure, reports *which* action failed
/// alongside the error. The poller's ready-handoff review path uses this so a
/// failed `push_branch` / `open_pr` produces a `handoff action-failed
/// action=<name>` events.log line (and leaves the card un-advanced) instead of
/// a swallowed warn that strands a review card with no PR.
#[allow(clippy::too_many_arguments)]
pub fn execute_transition_reporting(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
) -> std::result::Result<Vec<ActionOutcome>, FailedAction> {
    let caps = shelbi_state::git_host::for_project(project);
    let outcomes =
        run_transition_actions(project, project_name, task, task_body, workflow, from, to, &[], &caps)
            .map_err(|(action, error)| FailedAction { action, error })?;
    record_skips(project_name, task, workflow, from, to, &caps);
    Ok(outcomes)
}

/// Shared engine for [`execute_transition_except`] and
/// [`execute_transition_reporting`]: fire the edge's git actions (skipping any
/// in `skip`) then its `run:`/`ready:` shell commands, short-circuiting on the
/// first failure. On error returns the offending action (`None` for target
/// resolution or a `run:` command) so a caller can name it.
#[allow(clippy::too_many_arguments)]
fn run_transition_actions(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    workflow: &Workflow,
    from: &str,
    to: &str,
    skip: &[TransitionAction],
    caps: &Capabilities,
) -> std::result::Result<Vec<ActionOutcome>, (Option<TransitionAction>, Error)> {
    let target = resolve_effective_target(workflow, task, from, to).map_err(|e| (None, e))?;
    let mut outcomes = Vec::new();
    for &action in workflow.actions_for_transition(from, to) {
        if skip.contains(&action) {
            continue;
        }
        let line = run_action(
            project,
            project_name,
            task,
            task_body,
            action,
            target.as_deref(),
            caps,
        )
        .map_err(|e| (Some(action), e))?;
        outcomes.push(ActionOutcome { action, line });
    }

    // Shell `run:` commands compose with — and run *after* — the git
    // actions on the same edge, sharing its short-circuit contract: the
    // git actions have all succeeded by the time we get here, and the
    // first failing `run:` command aborts the edge (leaving the earlier
    // git side-effects done, exactly as a mid-list action failure would).
    if let Some(transition) = workflow.transition(from, to) {
        if !transition.run.is_empty() || transition.ready.is_some() {
            run_shell_commands(project, task, workflow, transition).map_err(|e| (None, e))?;
        }
    }

    Ok(outcomes)
}

/// The branch a `merge` / `open_pr` on the `from -> to` edge should land
/// on ([`Workflow::effective_target`], which the diff view's default base
/// shares through [`Workflow::merge_target`]).
fn resolve_effective_target(
    workflow: &Workflow,
    task: &Issue,
    from: &str,
    to: &str,
) -> Result<Option<String>> {
    workflow.effective_target(from, to, &task.string_params())
}

/// Execute a transition's `run:` commands (in order) and then poll its
/// optional `ready` probe, all in the task's worktree on its assigned
/// workspace's machine. An issue that changes files in a project with No Git
/// has no worktree: its commands run in the project's folder.
///
/// Host-routed via [`shelbi_ssh::run`] so it works on remote machines: each
/// command is a `sh -c` script prefixed with `cd <worktree>` and the
/// exported `$SLOT` / `$SHELBI_*` env. A non-zero exit short-circuits the
/// remaining commands (and the rest of the edge).
///
/// **Blocking mechanic (documented on [`shelbi_core::Transition::run`]):**
/// `shelbi_ssh::run` waits for each command to exit, so a long-running
/// server must background itself; the `ready` probe is what confirms it is
/// actually serving.
///
/// A workflow that says `produces: result` runs them on the hub instead, in
/// the project's folder, with the issue's saved result in `$SHELBI_RESULT`
/// (see [`result_env`]): its workspace may have moved on to another issue by
/// the time the card is accepted, and the result is what the commands act on.
fn run_shell_commands(
    project: &Project,
    task: &Issue,
    workflow: &Workflow,
    transition: &shelbi_core::Transition,
) -> Result<()> {
    if workflow.produces == Some(shelbi_core::Produces::Result) {
        let (host, folder, result, machine) = result_env(project, task)?;
        let folder = folder.to_string_lossy().into_owned();
        let env = TransitionEnv {
            project: &project.name,
            slot: None,
            task: &task.id,
            branch: None,
            worktree: &folder,
            machine: &machine,
            result: result.as_deref(),
        };
        return run_commands_in(&host, &env, task, transition);
    }
    // Resolve the worktree/host/slot from the task's assigned workspace.
    // A transition with commands but no assignment can't know *where* to
    // run — surface that rather than silently running on the hub.
    let workspace_name = task.assigned_to.as_deref().ok_or_else(|| {
        Error::Other(format!(
            "transition {} -> {} declares `run:`/`ready:` commands but task `{}` \
             has no assigned workspace to run them in",
            transition.from, transition.to, task.id
        ))
    })?;
    let workspace = project.workspace(workspace_name).ok_or_else(|| {
        Error::Other(format!(
            "task `{}` is assigned to workspace `{workspace_name}`, which is not \
             declared in project `{}`",
            task.id, project.name
        ))
    })?;
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
    let host = machine.host();
    // Where its agent worked: the worktree, or with No Git the project's own
    // folder, which is where the changes are.
    let dir = shelbi_core::pool::workspace_dir(project, machine, workspace);
    let worktree = dir.cwd().to_string_lossy().into_owned();
    let slot = project.workspace_slot(workspace);
    let branch = (!project.no_git())
        .then(|| task.branch.clone().unwrap_or_else(|| format!("shelbi/{}", task.id)));

    let env = TransitionEnv {
        project: &project.name,
        slot: Some(slot),
        task: &task.id,
        branch: branch.as_deref(),
        worktree: &worktree,
        machine: &workspace.machine,
        result: None,
    };
    run_commands_in(&host, &env, task, transition)
}

/// Where a `produces: result` workflow's `run:` commands run, and with what:
/// the hub's host, the project's folder on it, the saved result's path (none
/// before the first round is saved) and the hub machine's name.
fn result_env(project: &Project, task: &Issue) -> Result<(Host, std::path::PathBuf, Option<String>, String)> {
    let machine = project
        .machines
        .iter()
        .find(|m| matches!(m.kind, shelbi_core::MachineKind::Local))
        .ok_or_else(|| {
            Error::Other(format!(
                "task `{}`'s workflow runs its `run:` commands in the project's folder on the hub, \
                 and project `{}` has no local machine",
                task.id, project.name
            ))
        })?;
    let result = shelbi_state::latest_result(&project.name, &task.id)?
        .map(|saved| saved.path.to_string_lossy().into_owned());
    Ok((machine.host(), machine.work_dir.clone(), result, machine.name.clone()))
}

/// Run `transition`'s `run:` commands, then poll its `ready` probe, in `env`.
fn run_commands_in(
    host: &Host,
    env: &TransitionEnv<'_>,
    task: &Issue,
    transition: &shelbi_core::Transition,
) -> Result<()> {
    for cmd in &transition.run {
        tracing::info!(
            task = %task.id, from = %transition.from, to = %transition.to,
            command = %cmd, "transition run"
        );
        let out = shelbi_ssh::run(host, ["sh", "-c", &env.script(cmd)]).map_err(Error::Io)?;
        if !out.status.success() {
            // Short-circuit: mirror the git-action failure contract.
            return Err(Error::Command {
                cmd: cmd.clone(),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }

    if let Some(probe) = &transition.ready {
        wait_ready(host, env, probe, transition.ready_timeout_or_default())?;
    }

    Ok(())
}

/// The env exported into every `run:` / `ready` command, plus the helper
/// that wraps a user command into a `sh -c` script that `cd`s into the
/// worktree and exports the variables first.
struct TransitionEnv<'a> {
    /// The project the transition belongs to, exported as `SHELBI_PROJECT` so a
    /// `shelbi` command in `run:` acts on it, never on whatever project the
    /// daemon's own environment happened to name.
    project: &'a str,
    /// The workspace's slot (`SLOT`). `None` on the hub for a result workflow.
    slot: Option<u32>,
    task: &'a str,
    /// `None` for a result workflow, which hands off no branch, and in a
    /// project with No Git.
    branch: Option<&'a str>,
    /// The directory the commands run in: the worktree, or the project's
    /// folder for a result workflow and for a change made with No Git.
    worktree: &'a str,
    machine: &'a str,
    /// The saved result's path (`SHELBI_RESULT`), for a result workflow.
    result: Option<&'a str>,
}

impl TransitionEnv<'_> {
    /// Build the `sh -c` script body for `command`: export the transition
    /// env, `cd` into the worktree (failing the whole command if it's
    /// gone), then run the user's command. Every interpolated value is
    /// shell-escaped so a path with spaces or a branch with shell
    /// metacharacters can't break out of the assignment.
    fn script(&self, command: &str) -> String {
        let esc = shelbi_core::shell_escape;
        let mut exports = format!(
            "export SHELBI_PROJECT={project}\n\
             export SHELBI_SESSION={session}\n",
            project = esc(self.project),
            session = esc(&format!("shelbi-{}", self.project)),
        );
        if let Some(slot) = self.slot {
            exports.push_str(&format!("export SLOT={slot}\n"));
        }
        exports.push_str(&format!("export SHELBI_TASK={}\n", esc(self.task)));
        if let Some(branch) = self.branch {
            exports.push_str(&format!("export SHELBI_BRANCH={}\n", esc(branch)));
        }
        if let Some(result) = self.result {
            exports.push_str(&format!("export {}={}\n", shelbi_core::RESULT_ENV_VAR, esc(result)));
        }
        format!(
            "{exports}\
             export SHELBI_WORKTREE={worktree}\n\
             export SHELBI_MACHINE={machine}\n\
             cd {worktree} || exit 1\n\
             {command}",
            worktree = esc(self.worktree),
            machine = esc(self.machine),
            command = command,
        )
    }
}

/// Poll `probe` (in the transition env) until it exits 0 or `timeout`
/// elapses. A timeout is an edge failure, matching the short-circuit
/// contract — a serve edge whose server never came up must not be reported
/// as clean.
fn wait_ready(host: &Host, env: &TransitionEnv<'_>, probe: &str, timeout: Duration) -> Result<()> {
    let script = env.script(probe);
    let started = Instant::now();
    loop {
        match shelbi_ssh::run(host, ["sh", "-c", &script]) {
            Ok(out) if out.status.success() => {
                tracing::info!(command = %probe, "transition ready probe succeeded");
                return Ok(());
            }
            Ok(_) => {} // not ready yet
            Err(e) => {
                // Transport failure (unreachable host, etc.) is fatal — no
                // amount of polling fixes it.
                return Err(Error::Io(e));
            }
        }
        if started.elapsed() >= timeout {
            return Err(Error::Other(format!(
                "transition ready probe `{probe}` did not succeed within {}s",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(READY_POLL_INTERVAL);
    }
}

/// A merge's outcome as the action's line: the merge, then each restack.
fn merge_line(result: &actions::MergeResult) -> String {
    let mut lines = vec![result.merge.as_line()];
    lines.extend(result.restacks.iter().map(|r| r.as_line()));
    lines.join("\n")
}

/// Dispatch a single [`TransitionAction`] to its [`crate::actions`]
/// primitive, returning the primitive's one-line result: `skipped:<reason>`
/// for one the project can't run ([`Capabilities::skips`]), which never
/// reaches the primitive. In a project with no Git that is every action: they
/// work on the issue's branch, and its changes are already in the folder.
fn run_action(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    action: TransitionAction,
    target: Option<&str>,
    caps: &Capabilities,
) -> Result<String> {
    if let Some(reason) = caps.skips(action) {
        return Ok(format!("skipped:{}", reason.token()));
    }
    match action {
        TransitionAction::PushBranch => {
            actions::push_branch(project, task)?;
            Ok("pushed".to_string())
        }
        TransitionAction::OpenPr => {
            match actions::open_pr(project, project_name, task, task_body, target)? {
                Some(pr) => Ok(pr.to_string()),
                // Not on GitHub: review and merge happen locally, without a PR.
                None => Ok("skipped:not-on-github".to_string()),
            }
        }
        TransitionAction::ClosePr => match actions::close_pr(project, task)? {
            Some(pr) => Ok(pr.to_string()),
            None => Ok("none".to_string()),
        },
        TransitionAction::Merge => Ok(merge_line(&actions::merge(project, project_name, task, target)?)),
        TransitionAction::DeleteBranch => Ok(actions::delete_branch(project, task)?.as_line()),
        // `restack` isn't a self-contained edge action: it needs the
        // parent branch it's rebasing *from*, which a `from -> to` status
        // move doesn't carry. It's fired automatically by `merge` on
        // every dependent task (see `actions::merge` → `restack_children`),
        // so a bare `restack` in a transition's `actions:` is always a
        // mistake — reject it with a message that points at the fix
        // rather than silently rebasing onto the wrong base.
        TransitionAction::Restack => Err(Error::Other(format!(
            "transition action `restack` is not a standalone edge action — it is \
             fired automatically by `merge` on every dependent task; drop it from \
             the transition's `actions:` (task `{}`)",
            task.id
        ))),
    }
}

/// The minimal project the transition tests use, for sibling modules' tests.
#[cfg(test)]
pub(crate) fn fixture_project() -> Project {
    tests::bare_project()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::{
        AgentRunnerSpec, HeartbeatConfig, Machine, MachineKind, OrchestratorSpec, ZenConfig,
    };
    use std::collections::BTreeMap;

    /// Minimal project — enough to satisfy the `execute_transition`
    /// signature. The tests here only exercise paths that return before
    /// any action touches git/gh, so the machine/workspace surface is
    /// deliberately empty.
    pub(super) fn bare_project() -> Project {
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
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: "/tmp/fixture".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/tmp/fixture".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    pub(super) fn bare_task(id: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: shelbi_core::Column::review(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: Some(format!("shelbi/{id}")),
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

    /// A workflow whose `review -> done` edge declares `actions`. Uses the
    /// explicit-transitions form so `actions_for_transition` has something
    /// to walk.
    fn workflow_with_edge(actions_yaml: &str, target: Option<&str>) -> Workflow {
        let target_line = target
            .map(|t| format!(", target: \"{t}\""))
            .unwrap_or_default();
        let yaml = format!(
            r#"
name: default
statuses:
  - {{ id: in-progress, name: In Progress, category: active,  owner: agent, agent: developer    }}
  - {{ id: review,      name: Review,      category: handoff, owner: user,  agent: orchestrator }}
  - {{ id: done,        name: Done,        category: done,    owner: user                       }}
transitions:
  - {{ from: review, to: done, actions: [{actions_yaml}]{target_line} }}
"#
        );
        Workflow::from_yaml_str(&yaml).expect("workflow parses")
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn a_cancel_keeps_a_branch_with_unique_commits_and_says_so_on_the_issue() {
        let _home = crate::test_lock::shared_home();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path();
        git(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.email", "test@example.com"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(repo, &["checkout", "-q", "-b", "shelbi/t"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
        git(repo, &["checkout", "-q", "main"]);

        let mut project = bare_project();
        project.repo = repo.to_string_lossy().into_owned();
        project.machines[0].work_dir = repo.to_path_buf();
        shelbi_state::save_project(&project).unwrap();
        let store = shelbi_state::issue_store_for("fixture").unwrap();
        store
            .add(shelbi_state::NewIssue::new("t", "t", shelbi_core::Column::review(), "body"))
            .unwrap();

        let wf = Workflow::from_yaml_str(
            r#"
name: task
statuses:
  - { id: review,   category: handoff,  owner: user }
  - { id: canceled, category: archived, owner: user }
transitions:
  - { from: review, to: canceled, actions: [delete_branch] }
"#,
        )
        .unwrap();
        let task = bare_task("t");
        let out =
            execute_terminal_edge_actions(&project, "fixture", &task, "body", &wf, "review", "canceled")
                .unwrap();

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].line, "kept:only-copy:commits=1");
        git(repo, &["rev-parse", "--verify", "--quiet", "refs/heads/shelbi/t"]);
        let comments = store.list_comments("t").unwrap();
        assert_eq!(comments.len(), 1, "{comments:?}");
        assert!(
            comments[0].body.starts_with("Shelbi kept the branch `shelbi/t`: it has 1 commit that exists nowhere else"),
            "{}",
            comments[0].body
        );
        let events = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            events.contains(
                " project=fixture branch-kept task=t branch=shelbi/t commits=1 reason=only-copy"
            ),
            "{events}"
        );
    }

    #[test]
    fn undeclared_edge_is_a_clean_noop() {
        // `in-progress -> review` has no transition declared, so nothing
        // fires and we get an empty outcome list — not an error, and no
        // git is touched (the empty project would blow up if it were).
        let wf = workflow_with_edge("merge", None);
        let task = bare_task("t-1");
        let out = execute_transition(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "review",
        )
        .expect("no-op transition");
        assert!(
            out.is_empty(),
            "undeclared edge should run nothing: {out:?}"
        );
    }

    #[test]
    fn run_gated_merge_is_a_clean_noop_for_a_non_merge_edge() {
        // An edge that declares actions but not `merge` must return Ok(None)
        // without touching git/gh — so an ordinary (non-accept) card move
        // stays a pure status change and no merge event is fabricated. The
        // empty-worktree project would blow up if any primitive ran.
        let wf = workflow_with_edge("close_pr", None);
        let task = bare_task("t-1");
        let out = run_gated_merge(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "review",
            "done",
            "cli",
        )
        .expect("non-merge edge is a clean no-op");
        assert!(out.is_none(), "no merge declared → Ok(None): {out:?}");
    }

    #[test]
    fn run_gated_merge_is_a_clean_noop_for_an_undeclared_edge() {
        // No transition at all for this edge → no merge, no event, no git.
        let wf = workflow_with_edge("merge", None);
        let task = bare_task("t-2");
        let out = run_gated_merge(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "review",
            "cli",
        )
        .expect("undeclared edge is a clean no-op");
        assert!(out.is_none(), "undeclared edge → Ok(None): {out:?}");
    }

    #[test]
    fn empty_action_list_is_a_clean_noop() {
        let wf = workflow_with_edge("", None);
        let task = bare_task("t-1");
        let out = execute_transition(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "review",
            "done",
        )
        .expect("empty-action transition");
        assert!(out.is_empty(), "empty actions should run nothing: {out:?}");
    }

    #[test]
    fn standalone_restack_action_is_rejected() {
        // `restack` needs a parent branch a status move doesn't carry, so
        // the executor rejects it with an actionable message instead of
        // guessing a base. The error must fire before any git call.
        let wf = workflow_with_edge("restack", None);
        let task = bare_task("t-1");
        let err = execute_transition(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "review",
            "done",
        )
        .expect_err("restack must be rejected");
        let msg = err.to_string();
        assert!(msg.contains("restack"), "{msg}");
        assert!(msg.contains("t-1"), "{msg}");
    }

    #[test]
    fn missing_target_param_fails_before_any_action() {
        // A `target: release/{{version}}` with no `version` param must
        // fail the whole transition up front (MissingTaskParams), never
        // reaching the merge primitive.
        let wf = workflow_with_edge("merge", Some("release/{{version}}"));
        let task = bare_task("t-1");
        let err = execute_transition(
            &bare_project(),
            "fixture",
            &task,
            "body",
            &wf,
            "review",
            "done",
        )
        .expect_err("missing target param must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("version"),
            "error should name the param: {msg}"
        );
    }

    // ---- effective merge/open_pr target resolution ------------------------

    /// A workflow with a parameterized `git.base_branch` and one
    /// `in-progress -> done` edge — the handoff-less subtask shape.
    fn workflow_with_git_base(actions_yaml: &str, target: Option<&str>) -> Workflow {
        let target_line = target
            .map(|t| format!(", target: \"{t}\""))
            .unwrap_or_default();
        let yaml = format!(
            r#"
name: subtask
required_params: [feature]
git:
  base_branch: feature/{{{{feature}}}}
statuses:
  - {{ id: in-progress, name: In Progress, category: active, owner: agent, agent: developer }}
  - {{ id: done,        name: Done,        category: done,   owner: user                    }}
transitions:
  - {{ from: in-progress, to: done, actions: [{actions_yaml}]{target_line} }}
"#
        );
        Workflow::from_yaml_str(&yaml).expect("workflow parses")
    }

    #[test]
    fn effective_target_prefers_edge_target_over_git_base() {
        let wf = workflow_with_git_base("merge", Some("develop"));
        let task = bare_task("t-1");
        let target = resolve_effective_target(&wf, &task, "in-progress", "done")
            .expect("target resolves");
        assert_eq!(target.as_deref(), Some("develop"));
    }

    #[test]
    fn effective_target_falls_back_to_resolved_git_base_branch() {
        // No `target:` on the merge edge → the workflow's `git.base_branch`
        // wins, with `{{feature}}` substituted from the task's params. This
        // is what lands a subtask merge on `feature/auth` instead of the
        // project base.
        let wf = workflow_with_git_base("merge, delete_branch", None);
        let mut task = bare_task("t-1");
        task.params.insert("feature".into(), "auth".into());
        let target = resolve_effective_target(&wf, &task, "in-progress", "done")
            .expect("target resolves");
        assert_eq!(target.as_deref(), Some("feature/auth"));
    }

    #[test]
    fn effective_target_missing_git_base_param_fails_merge_edge() {
        // The merge edge consumes the git base, so an unresolvable
        // `{{feature}}` must fail loudly (MissingTaskParams), not merge
        // into a half-substituted branch name.
        let wf = workflow_with_git_base("merge", None);
        let task = bare_task("t-1");
        let err = resolve_effective_target(&wf, &task, "in-progress", "done")
            .expect_err("missing param must fail");
        assert!(err.to_string().contains("feature"), "{err}");
    }

    #[test]
    fn effective_target_skips_git_base_on_edges_that_never_consume_it() {
        // An edge without merge/open_pr never reads the target, so the
        // unresolvable `{{feature}}` placeholder must not fail it.
        let wf = workflow_with_git_base("push_branch", None);
        let task = bare_task("t-1");
        let target = resolve_effective_target(&wf, &task, "in-progress", "done")
            .expect("targetless edge resolves");
        assert_eq!(target, None);
    }

    #[test]
    fn effective_target_none_without_git_block_or_target() {
        // No edge `target:`, no workflow `git:` block → None; the merge
        // primitive's own project-base default wins.
        let wf = workflow_with_edge("merge", None);
        let task = bare_task("t-1");
        let target = resolve_effective_target(&wf, &task, "review", "done")
            .expect("resolves to none");
        assert_eq!(target, None);
    }

    // ---- run: / ready: shell-command execution ---------------------------

    use shelbi_core::WorkspaceSpec;

    /// A local project whose single workspace `alpha` lives under a temp
    /// `work_dir`, with its worktree directory materialized so `run:`
    /// commands have somewhere to `cd`.
    fn local_project_with_worktree(work_dir: &std::path::Path) -> Project {
        let mut p = bare_project();
        p.machines[0].work_dir = work_dir.to_path_buf();
        p.workspaces = vec![WorkspaceSpec {
            name: "alpha".into(),
            machine: "hub".into(),
            tags: Vec::new(),
            slot: None,
        }];
        // Materialize <work_dir>/.shelbi/wt/alpha.
        let wt = work_dir.join(".shelbi").join("wt").join("alpha");
        std::fs::create_dir_all(&wt).unwrap();
        p
    }

    fn task_assigned(id: &str, workspace: &str) -> Issue {
        let mut t = bare_task(id);
        t.assigned_to = Some(workspace.into());
        t
    }

    fn workflow_with_run(
        run: &[&str],
        ready: Option<&str>,
        ready_timeout: Option<u64>,
    ) -> Workflow {
        let run_lines: String = run.iter().map(|c| format!("\n      - {c:?}")).collect();
        let ready_line = ready
            .map(|r| format!("\n    ready: {r:?}"))
            .unwrap_or_default();
        let timeout_line = ready_timeout
            .map(|s| format!("\n    ready_timeout: {s}"))
            .unwrap_or_default();
        let yaml = format!(
            r#"
name: default
statuses:
  - {{ id: in-progress, name: In Progress, category: active,  owner: agent, agent: developer    }}
  - {{ id: serve,       name: Serve,       category: handoff, owner: user,  agent: orchestrator }}
transitions:
  - from: in-progress
    to: serve
    run:{run_lines}{ready_line}{timeout_line}
"#
        );
        Workflow::from_yaml_str(&yaml).expect("workflow parses")
    }

    #[test]
    fn run_commands_execute_in_worktree_with_slot_env() {
        let dir = tempfile::tempdir().unwrap();
        let project = local_project_with_worktree(dir.path());
        let wt = dir.path().join(".shelbi").join("wt").join("alpha");

        // The command writes $SLOT and the worktree $PWD out to a file so
        // the test can assert both the env injection and the `cd`.
        let wf = workflow_with_run(
            &["printf '%s %s' \"$SLOT\" \"$PWD\" > env.out; printf '%s' \"$SHELBI_PROJECT\" > project.out"],
            None,
            None,
        );
        let task = task_assigned("t-1", "alpha");
        let out = execute_transition(
            &project,
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "serve",
        )
        .expect("run commands succeed");
        // No git actions declared, so the outcome list is empty.
        assert!(out.is_empty());

        let written = std::fs::read_to_string(wt.join("env.out")).expect("env.out written");
        // slot defaults to declaration index 0; PWD is the worktree. `cd`
        // keeps the logical path, so we assert the tail rather than a
        // canonicalized match (macOS temp dirs are /var → /private symlinks).
        assert!(
            written.starts_with("0 "),
            "SLOT should be 0, got: {written:?}"
        );
        assert!(
            written.trim_end().ends_with("/.shelbi/wt/alpha"),
            "command should run in the worktree, got: {written:?}"
        );
        // The command names the task's project, whatever the hub's env says.
        assert_eq!(std::fs::read_to_string(wt.join("project.out")).unwrap(), project.name);
    }

    #[test]
    fn failing_run_command_short_circuits() {
        let dir = tempfile::tempdir().unwrap();
        let project = local_project_with_worktree(dir.path());
        let wt = dir.path().join(".shelbi").join("wt").join("alpha");

        // First command fails; the second must never run.
        let wf = workflow_with_run(&["exit 3", "touch should_not_exist"], None, None);
        let task = task_assigned("t-1", "alpha");
        let err = execute_transition(
            &project,
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "serve",
        )
        .expect_err("failing command aborts the edge");
        assert!(err.to_string().contains("exit 3") || matches!(err, Error::Command { .. }));
        assert!(
            !wt.join("should_not_exist").exists(),
            "second command must not run after the first fails"
        );
    }

    #[test]
    fn ready_probe_polls_until_success() {
        let dir = tempfile::tempdir().unwrap();
        let project = local_project_with_worktree(dir.path());

        // The run command creates the readiness marker; the probe checks it.
        let wf = workflow_with_run(
            &["touch ready.marker"],
            Some("test -f ready.marker"),
            Some(5),
        );
        let task = task_assigned("t-1", "alpha");
        execute_transition(
            &project,
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "serve",
        )
        .expect("ready probe should pass once the marker exists");
    }

    #[test]
    fn ready_probe_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let project = local_project_with_worktree(dir.path());

        // No run command creates the marker, so the probe never succeeds;
        // a 1s timeout keeps the test fast.
        let wf = workflow_with_run(&[], Some("test -f never.marker"), Some(1));
        let task = task_assigned("t-1", "alpha");
        let err = execute_transition(
            &project,
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "serve",
        )
        .expect_err("probe that never passes must time out");
        assert!(err.to_string().contains("ready probe"), "got: {err}");
    }

    #[test]
    fn run_without_assignment_errors() {
        let dir = tempfile::tempdir().unwrap();
        let project = local_project_with_worktree(dir.path());
        let wf = workflow_with_run(&["true"], None, None);
        let task = bare_task("t-1"); // no assigned_to
        let err = execute_transition(
            &project,
            "fixture",
            &task,
            "body",
            &wf,
            "in-progress",
            "serve",
        )
        .expect_err("run without assignment can't resolve a worktree");
        assert!(
            err.to_string().contains("no assigned workspace"),
            "got: {err}"
        );
    }

    // ---- gated pre-merge prefix: push before merge ------------------------

    use std::process::Command;

    fn run_git(cwd: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed in {}", cwd.display());
    }

    /// A bare `origin.git` plus a working clone with `main` and `feature`
    /// both pushed, and a local workspace `alice` whose worktree
    /// (`<work_dir>/.shelbi/wt/alice`) holds `feature`. Returns the tempdir
    /// (kept alive for the test), the clone path, and a project pointed at it.
    fn origin_clone_with_workspace() -> (tempfile::TempDir, std::path::PathBuf, Project) {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("origin.git");
        let local = tmp.path().join("local");
        run_git(tmp.path(), &["init", "-q", "--bare", "origin.git"]);

        std::fs::create_dir_all(&local).unwrap();
        run_git(&local, &["init", "-q", "-b", "main", "."]);
        run_git(&local, &["config", "user.email", "test@example.com"]);
        run_git(&local, &["config", "user.name", "Test"]);
        run_git(&local, &["remote", "add", "origin", remote.to_str().unwrap()]);
        std::fs::write(local.join("README.md"), "hi\n").unwrap();
        run_git(&local, &["add", "README.md"]);
        run_git(&local, &["commit", "-q", "-m", "init"]);
        run_git(&local, &["push", "-u", "origin", "main"]);
        run_git(&local, &["branch", "feature"]);
        run_git(&local, &["push", "-u", "origin", "feature"]);

        // Materialize the review workspace worktree on `feature`.
        let wt = local.join(".shelbi").join("wt").join("alice");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        run_git(&local, &["worktree", "add", wt.to_str().unwrap(), "feature"]);

        let mut project = bare_project();
        project.repo = local.to_string_lossy().into();
        project.machines[0].work_dir = local.clone();
        project.workspaces = vec![WorkspaceSpec {
            name: "alice".into(),
            machine: "hub".into(),
            tags: Vec::new(),
            slot: None,
        }];
        (tmp, local, project)
    }

    /// The regression this task fixes: a `[push_branch, merge]` accept edge
    /// with a commit that the review agent made in the review worktree but
    /// never pushed (the moduloscreensaver `f0ad07c` shape). The gate must
    /// run `push_branch` — the edge's pre-merge prefix — *before* the merge,
    /// so the branch tip on origin (what the merge integrates) includes the
    /// review commit. Before the fix `push_branch` ran only after the card
    /// moved, so the merge landed origin's stale head and the commit was lost.
    ///
    /// The merge step itself reaches `gh pr list`, which errors against this
    /// plain (non-GitHub) bare origin — or is absent under CI — so the gate
    /// returns `Err`. That is fine and expected: what the bug got wrong, and
    /// what this asserts, is purely the *ordering* — that the review commit
    /// reaches `origin/feature` inside the gate, before the merge is even
    /// attempted. (The gh-backed merge itself is integration-tested against
    /// real GitHub, mirroring the hub-side merge tests in `actions`.)
    #[test]
    fn gated_merge_pushes_unpushed_review_commit_before_merging() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, local, project) = origin_clone_with_workspace();
        let wt = local.join(".shelbi").join("wt").join("alice");

        // The review agent commits in the review worktree WITHOUT pushing.
        std::fs::write(wt.join("notes.md"), "notary key route\n").unwrap();
        run_git(&wt, &["add", "notes.md"]);
        run_git(&wt, &["commit", "-q", "-m", "Document the notary credentials route"]);

        let rev = |refname: &str| -> String {
            let out = Command::new("git")
                .current_dir(&local)
                .args(["rev-parse", refname])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let feature_tip = rev("refs/heads/feature");
        // Precondition: the review commit is genuinely unpushed.
        assert_ne!(
            rev("refs/remotes/origin/feature"),
            feature_tip,
            "test precondition: the review commit must not yet be on origin"
        );

        // The moduloscreensaver edge shape: `[push_branch, merge]`, base `main`.
        let wf = workflow_with_edge("push_branch, merge", Some("main"));
        let mut task = bare_task("t-notary");
        task.branch = Some("feature".into());
        task.assigned_to = Some("alice".into());

        // Ignore the return: the merge sub-step errors (no GitHub / no gh),
        // but the pre-merge `push_branch` must already have run.
        let _ = run_gated_merge(
            &project, "fixture", &task, "body", &wf, "review", "done", "alice",
        );

        assert_eq!(
            rev("refs/remotes/origin/feature"),
            feature_tip,
            "the pre-merge prefix must push the review commit to origin before merging"
        );
    }

    /// The remote-window umbrella incident at the gate level: the task's
    /// branch exists only on origin (created there, advanced by subtask
    /// merges) and the assigned review worktree is detached with no local
    /// branch of that name. The `[push_branch, merge]` accept edge used to
    /// abort in its pre-merge prefix with `src refspec <branch> does not
    /// match any`; the prefix must now pass so the merge is attempted.
    ///
    /// As in the test above, the merge step itself reaches `gh`, which can't
    /// serve this plain bare origin, so the gate may still return `Err` — but
    /// never the pre-merge push failure. (`actions` covers the hub-side merge
    /// of an origin-only branch end to end.)
    #[test]
    fn gated_merge_prefix_passes_when_branch_exists_only_on_origin() {
        let _home = crate::test_lock::shared_home();
        let (tmp, local, mut project) = origin_clone_with_workspace();
        let remote = tmp.path().join("origin.git");

        // Create `umbrella` on origin from a separate clone; `local` never
        // sees it as a branch.
        let other = tmp.path().join("other");
        run_git(tmp.path(), &["clone", "-q", remote.to_str().unwrap(), other.to_str().unwrap()]);
        run_git(&other, &["config", "user.email", "test@example.com"]);
        run_git(&other, &["config", "user.name", "Test"]);
        run_git(&other, &["checkout", "-q", "--no-track", "-b", "umbrella", "origin/main"]);
        run_git(&other, &["commit", "-q", "--allow-empty", "-m", "feat: subtask"]);
        run_git(&other, &["push", "-q", "origin", "HEAD:refs/heads/umbrella"]);

        // A review slot detached at the initial commit.
        let review_wt = local.join(".shelbi").join("wt").join("review");
        run_git(&local, &["worktree", "add", "--detach", review_wt.to_str().unwrap(), "main"]);
        project.workspaces.push(WorkspaceSpec {
            name: "review".into(),
            machine: "hub".into(),
            tags: Vec::new(),
            slot: None,
        });

        let wf = workflow_with_edge("push_branch, merge", Some("main"));
        let mut task = bare_task("remote-window");
        task.branch = Some("umbrella".into());
        task.assigned_to = Some("review".into());

        if let Err(e) = run_gated_merge(
            &project, "fixture", &task, "body", &wf, "review", "done", "review",
        ) {
            let msg = e.to_string();
            assert!(
                !msg.contains("src refspec") && !msg.contains("nor on origin"),
                "the pre-merge push_branch must not fail on an origin-only branch: {msg}"
            );
        }
    }
}
