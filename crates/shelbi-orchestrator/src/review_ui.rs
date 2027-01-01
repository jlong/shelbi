//! The review interface's orchestration layer: build the faithful
//! two-column layout (review panel | review agent/server) inside the **review
//! workspace's own window**, switch the right-hand content between the reviewer
//! chat and an editor, and run the Approve / Reject transitions.
//!
//! ## Layout mechanics
//!
//! Under the window-per-workspace model every review slot has its own window
//! (`shelbi-<proj>:<workspace>`) in the attached session, already holding the
//! review agent/server pane. Opening the review interface:
//!
//! 1. splits a pane onto the **left** of that agent pane running `shelbi
//!    review-panel` (the [`crate`]-external ratatui review panel — the review
//!    window's own left nav), and
//! 2. `select-window`s the review window, giving `panel | agent`.
//!
//! The dashboard sidebar lives permanently in the dashboard window and never
//! travels, so opening a review window never touches it: the review panel is
//! that window's own left nav and the dashboard keeps its sidebar. Each review
//! window carries its own panel (created here on open, torn down on close), so
//! loading or closing one review window leaves any other review window's panel
//! and the dashboard sidebar untouched. The panel's top **back button**
//! ([`focus_dashboard`]) switches focus back to the dashboard without tearing
//! the interface down.
//!
//! The dashboard window is never touched, so a review load adds no pane
//! there. Because `swap-pane` exchanges pane *positions* (pane ids travel
//! with their process), the middle column has no stable "position id" — we
//! track the pane id currently occupying the middle in the session env var
//! `SHELBI_REVIEW_MID`, updating it on every swap; [`show_review_view`] swaps
//! the requested pane (chat or editor) against whatever's there. Closing the
//! interface restores the chat pane to the middle, kills the panel/editor
//! panes, clears the env vars, and returns focus to the dashboard.
//!
//! Only **local** (hub) review workspaces can be embedded — `swap-pane`
//! can't reach a pane living in a remote workspace's own tmux server — so a
//! remote review slot degrades to focusing its window (the existing
//! `shelbi open` behavior) with a status note rather than a broken embed.
//!
//! All tmux calls here run on the hub (matching the `show_view` convention);
//! failures surface as `Err` for the caller to put on the status line, never
//! a panic. The pane-embedding is inherently integration-level and validated
//! by CI; the pure pieces (Approve/Reject transitions, session-env keys) are
//! unit-tested.

use chrono::Utc;
use shelbi_core::{Column, Error, Result};

/// Which view the middle content slot should show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMidView {
    /// The review workspace's chat pane (the review agent).
    Chat,
    /// An editor opened in the review worktree.
    Editor,
    /// The OS-configured diff tool (`git difftool`) run over the review
    /// branch's changes in the review worktree.
    Diff,
}

/// Outcome of [`open_review_interface`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOpenOutcome {
    /// The task wasn't loaded on a review slot yet; a background load was
    /// kicked off. The caller re-opens once the sidebar shows it Ready.
    Loading,
    /// The three-pane interface is up; the string is the tmux target to
    /// focus (`session:window`).
    Opened(String),
    /// A remote review slot can't be embedded — the caller focused the
    /// workspace window instead. Carries a human note for the status line.
    RemoteFallback(String),
    /// The task is assigned to a review slot, but that slot's window isn't
    /// live yet — first use, or a window reaped by a prior teardown. There's
    /// nothing to embed into, so the caller must launch the workspace (a
    /// background load onto this slot, which checks out the branch and boots
    /// the review agent/server) and re-open once it's up. Carries the review
    /// workspace name to load onto. Without this the embed would target a
    /// nonexistent window and silently no-op (the first-run regression from
    /// window-per-workspace).
    NeedsLaunch { workspace: String },
}

// ---------------------------------------------------------------------------
// tmux helpers





















// ---------------------------------------------------------------------------
// Open / switch / close




















/// Decide how to invoke `git difftool` for `worktree`, returning `true` when a
/// GUI tool (`-g`) should be used and `false` for the terminal tool. Errors
/// with a clear, actionable message when no diff tool is configured at all —
/// exactly the state `git difftool` itself would reject — so the caller can put
/// it on the status line instead of spawning a pane that immediately dies.
///
/// Precedence mirrors what `git difftool` consults: a `diff.guitool` /
/// `merge.guitool` (preferred for a desktop review) selects the GUI path; a
/// `diff.tool` / `merge.tool` selects the terminal path; nothing configured is
/// the error.
fn resolve_difftool_gui(worktree: &std::path::Path) -> Result<bool> {
    if git_config_value(worktree, "diff.guitool")
        .or_else(|| git_config_value(worktree, "merge.guitool"))
        .is_some()
    {
        return Ok(true);
    }
    if git_config_value(worktree, "diff.tool")
        .or_else(|| git_config_value(worktree, "merge.tool"))
        .is_some()
    {
        return Ok(false);
    }
    Err(Error::Other(
        "no diff tool configured: pick one in Settings ▸ General (`diff_tool:` in ~/.shelbi/config.yaml), \
or set git `diff.tool` (or `diff.guitool`)"
            .into(),
    ))
}

/// Build the `sh -c` command string the diff window runs, for either the
/// default `git difftool` path or a `review.diff_command` override.
///
/// * **Override** (`override_cmd = Some`): the template's `{worktree}` /
///   `{base}` / `{head}` placeholders are substituted (shell-escaped) and the
///   result is run as-is — the escape hatch for a diff tool that reviews a
///   **revision range** (`skim {base} {head}`) instead of git's `--dir-diff`
///   directory pair, which such a tool cannot interpret.
/// * **Default** (`override_cmd = None`): `git difftool -d -y [-g] <base> HEAD`
///   — `-d` opens the whole changeset, `-y` skips the per-file prompt, `-g`
///   selects the GUI tool when [`resolve_difftool_gui`] chose it.
///
/// [`diff_pane_command_for`] wraps any other invocation (a `diff_tool:`
/// command's) the same way.
#[cfg(test)]
fn diff_pane_command(
    worktree: &std::path::Path,
    base: &str,
    override_cmd: Option<&str>,
    use_gui: bool,
) -> String {
    let invocation = match override_cmd {
        Some(template) => render_diff_command(template, worktree, base),
        None => crate::tools::diff_invocation(&shelbi_state::tools::DiffLaunch::GitConfigured, worktree, base, use_gui),
    };
    diff_pane_command_for(worktree, &invocation)
}

/// Wrap a diff `invocation` for the diff pane: run in `worktree`, and on a
/// **non-zero exit** leave a readable message in the pane and hold it (a
/// `read`) instead of leaving only git's warnings behind — the "tool exited
/// without rendering" case an incompatible tool produces. A clean exit (the
/// reviewer quit the tool) returns 0, the shell falls through, and the pane
/// dies as before, so the panel's [`mid_content_pane_dead`] recovery swaps
/// chat back in.
fn diff_pane_command_for(worktree: &std::path::Path, invocation: &str) -> String {
    let wt = shelbi_core::shell_escape(&worktree.to_string_lossy());
    // `{ …; }` groups the invocation so `$?` is the tool's own exit status; on
    // a non-zero exit we print a plain-language explanation and `read` to keep
    // the pane up so the message is legible (rather than the pane collapsing
    // straight back to chat with only git warnings scrolled past).
    format!(
        "cd {wt} && {{ {invocation}; }}; __st=$?; \
if [ \"$__st\" -ne 0 ]; then \
printf '\\n[shelbi] diff tool exited without rendering a diff (status %s).\\n' \"$__st\"; \
printf 'The configured diff tool may not accept this diff mode; pick another in Settings (diff_tool: in ~/.shelbi/config.yaml), or set review.diff_command in project.yaml to a revision-range command (e.g. skim {{base}} {{head}}).\\n'; \
printf 'Press Enter to return to chat.'; read -r __; fi"
    )
}

/// Substitute the `{worktree}` / `{base}` / `{head}` placeholders in a
/// `review.diff_command` template with shell-escaped values. The template is
/// otherwise a literal shell command line (the tool name plus its own args),
/// run as-is. `{head}` is always the literal `HEAD` ref — the same head the
/// default `git difftool` path diffs against — and `{base}` is
/// `merge-base(base_branch, HEAD)`, so `skim {base} {head}` reviews exactly the
/// range `shelbi diff` reports.
fn render_diff_command(template: &str, worktree: &std::path::Path, base: &str) -> String {
    template
        .replace(
            "{worktree}",
            &shelbi_core::shell_escape(&worktree.to_string_lossy()),
        )
        .replace("{base}", &shelbi_core::shell_escape(base))
        .replace("{head}", "HEAD")
}

/// Run `git -C <worktree> <args>` and return trimmed stdout, mapping a non-zero
/// exit to an `Err` carrying git's stderr. Used for the merge-base lookup where
/// a failure should surface, not be swallowed.
fn git_capture(worktree: &std::path::Path, args: &[&str]) -> Result<String> {
    let out = shelbi_core::platform::command("git")
        .arg("-C")
        .arg(worktree)
        .args(args)
        .output()
        .map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Read a single git config value from `worktree`, returning `None` when the
/// key is unset (a non-zero `git config --get` exit) or blank. Used to probe
/// for a configured diff tool without treating "unset" as a hard error.
fn git_config_value(worktree: &std::path::Path, key: &str) -> Option<String> {
    let out = shelbi_core::platform::command("git")
        .arg("-C")
        .arg(worktree)
        .args(["config", "--get", key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// Build the `sh -c` command for a review **editor** content session: the
/// editor command ([`shelbi_state::resolve_editor`]: a command `editor:`,
/// else `$EDITOR`, else vim; an app `editor:` opens in the app, never here)
/// opened on the review worktree. Shared with the single-process TUI
/// (`rt-tui-review`), which spawns this as a `<project>/review/<slot>/editor`
/// session process. `exec` so the session ends when the editor quits; the
/// worktree is shell-escaped, the editor command is not (it may carry flags,
/// e.g. `code --wait`).
pub(crate) fn editor_session_command(worktree: &std::path::Path) -> String {
    format!(
        "cd {} && exec {}",
        shelbi_core::shell_escape(&worktree.to_string_lossy()),
        shelbi_state::resolve_editor(),
    )
}

/// `merge-base(base_branch, HEAD)` in `worktree`: the base every diff of a
/// branch's changes compares against, the range `shelbi diff` reports.
pub(crate) fn merge_base(worktree: &std::path::Path, base_branch: &str) -> Result<String> {
    git_capture(worktree, &["merge-base", base_branch, "HEAD"])
}

/// Build the `sh -c` command for a review **diff** content session over
/// `merge-base(base, HEAD)..HEAD`, by precedence: the project's
/// `review.diff_command`, then a command `diff_tool:` (`difft`, `nvim -d`),
/// then git's configured difftool (also what an app `diff_tool:` gets here: a
/// pane can't show an app, which opens through
/// [`crate::tools::open_in_app`] instead). Shared with the single-process
/// TUI, which spawns it as a `<project>/review/<slot>/diff` session. On git's
/// path the tool is resolved first so an unconfigured `diff.tool` surfaces
/// as an `Err` (a status-line warning) rather than a session that dies on
/// launch.
pub(crate) fn diff_session_command(
    project: &shelbi_core::Project,
    worktree: &std::path::Path,
) -> Result<String> {
    let invocation: Box<dyn FnOnce(&str) -> String> = match project.review_diff_command() {
        Some(template) => Box::new(move |base| render_diff_command(template, worktree, base)),
        None => {
            let diff_tool = shelbi_state::resolve_diff_tool();
            let path_dirs = match &diff_tool {
                Some(c) if !c.is_app() => shelbi_state::tools::login_path_dirs(),
                _ => Vec::new(),
            };
            let launch = crate::tools::pane_diff_launch(diff_tool.as_ref(), &path_dirs)?;
            let use_gui = match launch {
                shelbi_state::tools::DiffLaunch::GitConfigured => resolve_difftool_gui(worktree)?,
                _ => false,
            };
            Box::new(move |base| crate::tools::diff_invocation(&launch, worktree, base, use_gui))
        }
    };
    let base = merge_base(worktree, project.base_branch())?;
    Ok(diff_pane_command_for(worktree, &invocation(&base)))
}

/// The shell variable a remote diff session's merge-base lands in.
const REMOTE_BASE_VAR: &str = "__shelbi_base";

/// A placeholder [`shelbi_core::shell_escape`] leaves bare, swapped for the
/// `"$__shelbi_base"` reference once the invocation is built.
const REMOTE_BASE_TOKEN: &str = "__SHELBI_REMOTE_BASE__";

/// [`diff_session_command`] for a worktree on **another machine**: the same
/// precedence (`review.diff_command`, then a command `diff_tool:`, then git's
/// configured difftool), but everything that inspects the worktree runs
/// there, in the session's own shell, not here: the merge-base is computed
/// by the command itself, and git's difftool is always the terminal one (a
/// GUI tool has no display over SSH). An app `diff_tool:` takes git's path,
/// as it does in a local pane. Pure, so it's tested without a remote.
pub(crate) fn remote_diff_session_command(
    project: &shelbi_core::Project,
    worktree: &std::path::Path,
    diff_tool: Option<&shelbi_state::ToolChoice>,
) -> Result<String> {
    let invocation = match project.review_diff_command() {
        Some(template) => render_diff_command(template, worktree, REMOTE_BASE_TOKEN),
        None => {
            // A command `diff_tool:` needs no PATH lookup (only an app's
            // helper does, and an app takes git's path here).
            let launch = crate::tools::pane_diff_launch(diff_tool, &[])?;
            crate::tools::diff_invocation(&launch, worktree, REMOTE_BASE_TOKEN, false)
        }
    };
    let invocation = invocation.replace(REMOTE_BASE_TOKEN, &format!("\"${REMOTE_BASE_VAR}\""));
    let base_branch = shelbi_core::shell_escape(project.base_branch());
    let with_base = format!(
        "{REMOTE_BASE_VAR}=$(git merge-base {base_branch} HEAD) && {invocation}"
    );
    Ok(diff_pane_command_for(worktree, &with_base))
}

// ---------------------------------------------------------------------------
// Approve / Reject transitions

/// **Approve**: move the task out of its review status via the normal
/// forward (accept) transition — the same move the Kanban board makes on a
/// card sent one column right.
///
/// The accept edge's `merge` action is GATED before the column move: the
/// branch is integrated (via its open PR — the path a protected `main`
/// accepts) and a `merge` event emitted BEFORE the card leaves `review`, so
/// a failed or absent merge never leaves the board reading `done` with an
/// open PR / unmerged branch. On merge failure the move is abandoned and the
/// error propagated so the reviewer sees it. The edge's remaining cleanup
/// (`delete_branch`, its `run:` commands, …) is returned for the caller to run:
/// the decision has landed by then, so a reviewer needn't wait on it. The
/// teardown half is [`close_review_window`], also the caller's.
///
/// An accept edge into a done or archived status that doesn't merge
/// ([`shelbi_core::Workflow::non_merge_terminal_edge`]) runs too, the way a
/// hand move runs it: its `run:` commands (a deploy) gate the move, and its git
/// actions are the returned cleanup.
pub fn approve_review_task(project_name: &str, task_id: &str) -> Result<AcceptCleanup> {
    approve_reviewed_task(project_name, task_id, None)
}

/// [`approve_review_task`], the merge held to `reviewed`, the commit the person
/// accepting reviewed ([`crate::actions::merge_reviewed`]): a PR merges only at
/// that head, a branch merged with git only when it is at that commit. `None`:
/// as [`approve_review_task`]. An accept edge that doesn't merge (an issue that
/// hands off a result, with no branch) has nothing to hold, and runs as ever.
pub fn approve_reviewed_task(
    project_name: &str,
    task_id: &str,
    reviewed: Option<&str>,
) -> Result<AcceptCleanup> {
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::resolve_issue_store(project_name, &project.issue_tracker)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;
    let workflow = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .unwrap_or_else(|_| shelbi_core::default_workflow());
    let from_status = tf.task.column.as_str().to_string();
    let target = workflow
        .forward_status(&from_status)
        .map(|s| Column::from_status_id(&s.id))
        .ok_or_else(|| {
            Error::Other(format!(
                "no accept transition out of status `{from_status}` in this workflow"
            ))
        })?;
    let to_status = target.as_str().to_string();

    // Gate the move on the accept edge's `merge` (a no-op for an edge that
    // declares none). A failed merge aborts the accept — the task stays in
    // review with the error surfaced — rather than advancing to done with an
    // open PR.
    let ws_label = tf
        .task
        .assigned_to
        .clone()
        .unwrap_or_else(|| "board".to_string());
    let merged = crate::transition::run_gated_merge_reviewed(
        &project,
        project_name,
        &tf.task,
        &tf.body,
        &workflow,
        &from_status,
        &to_status,
        &ws_label,
        reviewed,
    )?;

    // A non-merge terminal edge's `run:` commands gate the move like a merge:
    // a failed deploy leaves the task in review with the error.
    let terminal = merged.is_none()
        && workflow
            .non_merge_terminal_edge(&from_status, &to_status)
            .is_some();
    if terminal {
        crate::transition::run_edge_commands(
            &project,
            &tf.task,
            &workflow,
            &from_status,
            &to_status,
        )?;
    }

    if let Some(mv) = store.move_status(task_id, &target, "user:review")? {
        let _ = shelbi_state::append_task_event(
            project_name,
            task_id,
            &mv.workflow,
            mv.from,
            mv.to,
            "user:review",
        );
    }

    // The edge's remaining actions (delete_branch, …) fire after the move,
    // skipping the actions the gate already ran (the pre-merge prefix plus
    // `merge`) so none is re-run. A non-merge terminal edge's are its git
    // actions; its commands ran above.
    let after = match merged {
        Some(gm) => AfterMove::Merged { ran: gm.ran },
        None if terminal => AfterMove::TerminalEdge,
        None => return Ok(AcceptCleanup(None)),
    };
    Ok(AcceptCleanup(Some(PostMove {
        project,
        project_name: project_name.to_string(),
        task: tf.task,
        body: tf.body,
        workflow,
        from: from_status,
        to: to_status,
        after,
    })))
}

/// What an accept still has to do once its task has moved: the rest of the
/// edge's actions, when it merged or landed in a terminal status. See
/// [`approve_review_task`].
#[must_use = "the accept's branch cleanup hasn't run yet"]
pub struct AcceptCleanup(Option<PostMove>);

struct PostMove {
    project: shelbi_core::Project,
    project_name: String,
    task: shelbi_core::Issue,
    body: String,
    workflow: shelbi_core::Workflow,
    from: String,
    to: String,
    after: AfterMove,
}

/// Which of the edge's actions are left once the accept has moved the task.
enum AfterMove {
    /// Everything but `ran`: the pre-merge prefix and the merge.
    Merged { ran: Vec<shelbi_core::TransitionAction> },
    /// A non-merge terminal edge's git actions.
    TerminalEdge,
}

impl AcceptCleanup {
    /// Fire the edge's remaining actions. Best-effort: the move landed.
    pub fn run(self) {
        let Some(m) = self.0 else {
            return;
        };
        let result = match &m.after {
            AfterMove::Merged { ran } => crate::transition::execute_transition_except(
                &m.project,
                &m.project_name,
                &m.task,
                &m.body,
                &m.workflow,
                &m.from,
                &m.to,
                ran,
            ),
            AfterMove::TerminalEdge => crate::transition::execute_terminal_edge_actions(
                &m.project,
                &m.project_name,
                &m.task,
                &m.body,
                &m.workflow,
                &m.from,
                &m.to,
            ),
        };
        if let Err(e) = result {
            tracing::warn!(task = %m.task.id, error = %e, "accept cleanup failed (the task already moved)");
        }
    }
}

/// Close the review slot's tmux window after acceptance so the slot returns to
/// idle instead of lingering with just its agent pane.
///
/// The accept signal ([`approve_review_task`]) must have fired **first** — this
/// is the teardown half, mirroring the dev-workspace ordering (branch promoted
/// before the pane closes) so nothing is stranded by the close. Scoped to the
/// **review-tagged** slot the accepted task is assigned to (`move_task` leaves
/// `assigned_to` intact, so it still resolves here); a task on a non-review slot
/// or with no assignment is a no-op, leaving dev-workspace teardown and the
/// Reject flow untouched.
///
/// Routes through [`crate::workspace::kill_workspace_pane`] rather than a bare
/// `kill-window` so the kill records why the slot went down and every window
/// bound to the slot is reaped — the invariant that keeps a half-torn-down review
/// window from resurfacing as an `orphaned session`.
/// Best-effort: closing one review slot's window touches only that slot, so
/// other review windows and the dashboard sidebar are left alone.
pub fn close_review_window(project_name: &str, task_id: &str) -> Result<()> {
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::resolve_issue_store(project_name, &project.issue_tracker)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;
    let Some(ws) = tf
        .task
        .assigned_to
        .as_deref()
        .and_then(|name| project.workspace(name))
        .filter(|w| project.effective_tags(w).contains("review"))
        .cloned()
    else {
        // Not a review slot (or no assignment): nothing of ours to close.
        return Ok(());
    };
    let machine = project
        .machine(&ws.machine)
        .ok_or_else(|| Error::UnknownMachine(ws.machine.clone()))?;
    let addr = crate::workspace::workspace_target(&project, &ws)?;
    let host = machine.host();
    // The slot's next task must find nothing of this one: no editor or diff
    // session to reuse, and no marker to read as already serving. Before the
    // pane kill, which can fail.
    crate::review_session::kill_content_sessions(project_name, &ws.name);
    let marker = crate::workspace::workspace_review_loaded_marker(machine, &ws);
    if let Err(e) = crate::workspace::clear_review_loaded_marker(&host, &marker) {
        tracing::warn!(workspace = %ws.name, error = %e, "clear_review_loaded_marker failed");
    }
    crate::workspace::kill_workspace_pane(
        &project.name,
        &host,
        &addr,
        &ws.name,
        crate::session_backend::KillReason::Handoff,
    )?;
    // Drop the freed slot's stale status.yaml so it returns to a clean idle. A
    // killed pane emits no further markers, so the poller can't refresh the file
    // — left in place it would report the review agent's last observed state
    // (frozen) rather than the empty slot it now is.
    shelbi_state::clear_workspace_status(&project.name, &ws.name)
}

/// **Reject**: append the reviewer's `reason` to the task body as a marked
/// fix section and bounce the task back to the workflow's ready status so
/// normal auto-dispatch picks it back up with the feedback baked into the
/// task description. Emits the move event on the existing channel — the
/// structured signal the orchestrator reacts to — with the reason durably in
/// the task body rather than a transient message.
pub fn reject_review(project_name: &str, task_id: &str, reason: &str) -> Result<()> {
    let date = Utc::now().format("%Y-%m-%d").to_string();
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::resolve_issue_store(project_name, &project.issue_tracker)?;
    let tf = store
        .get(task_id)?
        .ok_or_else(|| Error::Other(format!("issue `{task_id}` not found")))?;

    // Resolve the ready status the card bounces back to from its workflow — the
    // reject mirror of the accept path's `forward_status`. Fall back to the
    // stock `todo` column when the workflow can't be loaded or declares no ready
    // status, so a config hiccup still frees the review slot. Resolving `ready`
    // here (not in the store) keeps the workflow layer out of the backend.
    let ready = shelbi_state::load_task_workflow(project_name, &project, &tf.task)
        .ok()
        .and_then(|wf| wf.ready_status().map(|s| Column::from_status_id(&s.id)))
        .unwrap_or_else(Column::todo);

    if let Some(mv) = store.reject_review(task_id, &ready, reason, &date)? {
        let _ = shelbi_state::append_task_event(
            project_name,
            task_id,
            &mv.workflow,
            mv.from,
            mv.to,
            "user:review-reject",
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Layout state query (for a late-connecting client)

/// One review slot a client should lay out: a review-column task pinned to a
/// review-tagged workspace, with its panel/agent interface expected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSlotLayout {
    /// The review slot's workspace name.
    pub workspace: String,
    /// The task loaded on that slot.
    pub task: String,
}

/// The review slots a client should show the interface for, derived purely from
/// durable state (the board + the project's workspace tags) — **no tmux**.
///
/// The layout events ([`shelbi_state::LayoutEvent`]) are deltas the daemon
/// pushes and does not queue, so a client that was not connected when one fired
/// reads this on connect and lays itself out from current state
/// (`rt-daemon-layout-split`; `docs/removing-tmux/phase3-daemon.md`, "No client
/// attached"). It returns every review-column task assigned to a review-tagged
/// slot — the set whose windows should carry the `panel | agent` interface — so
/// a freshly started sidebar builds exactly the panels an already-running one
/// would have, and closes any review window whose slot is absent here.
///
/// Ownership resolves the same way the dispatch/reap passes do, by the issue's
/// home: through the local assignment overlay for a tracker issue (assignment
/// lives in the hub's overlay, never on the remote), and the card's
/// `assigned_to` for a local one (a `file_system` board, or an issue kept off
/// the tracker).
///
/// The board comes from the daemon-published board index
/// ([`shelbi_state::read_board_with_cfg`]), never a backend sweep: the TUI runs
/// this about once a second while a review is open (the close-reconcile), and it
/// used to call `list()`, a live `state=all --paginate` read of the whole issue
/// history that burned the GitHub REST quota in under an hour on an idle board.
/// The review column is never terminal, so the open board is all it needs. Only
/// a [`shelbi_state::BoardState::Warm`] board answers: a stale or cold index
/// can't prove a review has closed, so it reads as an error and the caller
/// keeps its current layout (the same rule the poller's destructive passes
/// follow).
pub fn review_layout_state(project_name: &str) -> Result<Vec<ReviewSlotLayout>> {
    let project = shelbi_state::load_project(project_name)?;
    let board = match shelbi_state::read_board_with_cfg(project_name, &project.issue_tracker)? {
        shelbi_state::BoardState::Warm(board) => board,
        shelbi_state::BoardState::Stale(_) | shelbi_state::BoardState::Cold => {
            return Err(Error::Other(format!(
                "board index for `{project_name}` is not fresh; review layout unknown"
            )));
        }
    };
    // A tracker issue's owner is the overlay's; a local issue's (a
    // `file_system` board, or one kept off the tracker) is its frontmatter.
    let mut board = board;
    shelbi_state::fold_assignment_overlay(project_name, &project.issue_tracker, &mut board);
    let mut out = Vec::new();
    for tf in board {
        if tf.task.column != Column::review() {
            continue;
        }
        let owner = tf.task.assigned_to.as_deref();
        let Some(ws_name) = owner else { continue };
        let Some(ws) = project.workspace(ws_name) else {
            continue;
        };
        if !project.effective_tags(ws).contains("review") {
            continue;
        }
        out.push(ReviewSlotLayout {
            workspace: ws_name.to_string(),
            task: tf.task.id.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- accept along an edge that doesn't merge -----------------------------

    /// An accept edge that deploys instead of merging: `review -> done` runs
    /// `command` in the assigned workspace's worktree.
    fn deploy_fixture(command: &str) -> (crate::test_lock::IsolatedHome, tempfile::TempDir) {
        let home = crate::test_lock::isolated_home();
        let work = tempfile::tempdir().unwrap();
        let mut project = crate::transition::fixture_project();
        project.machines[0].work_dir = work.path().to_path_buf();
        project.workspaces = vec![shelbi_core::WorkspaceSpec {
            name: "alpha".into(),
            machine: project.machines[0].name.clone(),
            tags: Vec::new(),
            slot: None,
        }];
        std::fs::create_dir_all(work.path().join(".shelbi/wt/alpha")).unwrap();
        shelbi_state::save_project(&project).unwrap();
        let wf_dir = shelbi_state::workflows_dir("fixture").unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(
            wf_dir.join("deploy.yaml"),
            format!(
                "name: deploy\n\
                 statuses:\n\
                 \x20 - {{ id: in-progress, owner: agent, agent: developer }}\n\
                 \x20 - {{ id: review, owner: user }}\n\
                 \x20 - {{ id: done, owner: user }}\n\
                 transitions:\n\
                 \x20 - {{ from: review, to: done, run: [{command:?}] }}\n"
            ),
        )
        .unwrap();
        let store = shelbi_state::issue_store_for("fixture").unwrap();
        let mut issue = shelbi_state::NewIssue::new("t", "t", Column::review(), "body");
        issue.workflow = Some("deploy".into());
        store.add(issue).unwrap();
        store
            .set_fields(
                "t",
                shelbi_state::IssueFields {
                    assigned_to: Some(Some("alpha".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        (home, work)
    }

    fn column_of(id: &str) -> Column {
        shelbi_state::issue_store_for("fixture")
            .unwrap()
            .get(id)
            .unwrap()
            .unwrap()
            .task
            .column
    }

    #[test]
    fn accept_runs_a_deploy_edge_before_moving_the_task() {
        let (_home, work) = deploy_fixture("echo \"$SHELBI_TASK\" > deployed");

        approve_review_task("fixture", "t").unwrap().run();

        assert_eq!(column_of("t"), Column::done());
        let deployed = std::fs::read_to_string(work.path().join(".shelbi/wt/alpha/deployed"));
        assert_eq!(deployed.unwrap().trim(), "t");
    }

    #[test]
    fn a_failed_deploy_leaves_the_accepted_task_in_review() {
        let (_home, _work) = deploy_fixture("echo nope >&2; exit 3");

        let err = approve_review_task("fixture", "t").err().expect("the deploy fails");

        assert!(err.to_string().contains("nope"), "{err}");
        assert_eq!(column_of("t"), Column::review());
    }

    // -- diff pane command construction -------------------------------------

    /// The default (no `review.diff_command`) path still opens the changeset via
    /// `git difftool -d -y <base> HEAD` — the historical behavior AC #2 pins —
    /// run in the worktree, with no `-g` when the terminal tool was chosen.
    #[test]
    fn diff_pane_command_default_uses_git_difftool_dir_diff() {
        let cmd = diff_pane_command(std::path::Path::new("/tmp/wt"), "abc123", None, false);
        assert!(
            cmd.contains("git difftool -d -y abc123 HEAD"),
            "default path is git difftool -d -y <base> HEAD: {cmd}"
        );
        assert!(!cmd.contains(" -g "), "terminal tool gets no -g: {cmd}");
        assert!(cmd.starts_with("cd /tmp/wt &&"), "runs in the worktree: {cmd}");
    }

    /// A configured `diff.guitool` selects the GUI variant (`-g`) on the default
    /// path.
    #[test]
    fn diff_pane_command_default_gui_passes_dash_g() {
        let cmd = diff_pane_command(std::path::Path::new("/tmp/wt"), "abc123", None, true);
        assert!(
            cmd.contains("git difftool -d -y -g abc123 HEAD"),
            "gui path passes -g: {cmd}"
        );
    }

    /// A `review.diff_command` override bypasses `git difftool -d` entirely
    /// (AC #1): the pane runs the substituted template instead, so a
    /// revision-range tool never sees the two directory paths dir-diff would
    /// hand it.
    #[test]
    fn diff_pane_command_override_bypasses_dir_diff() {
        let cmd = diff_pane_command(
            std::path::Path::new("/tmp/wt"),
            "abc123",
            Some("skim {base} {head}"),
            false,
        );
        assert!(cmd.contains("skim abc123 HEAD"), "runs the override tool: {cmd}");
        assert!(
            !cmd.contains("git difftool"),
            "override never falls back to git difftool -d: {cmd}"
        );
    }

    /// The override receives the same `{base}` = `merge-base(base, HEAD)` and
    /// `{head}` = `HEAD` range the pane computes today (AC #3), and `{worktree}`
    /// is the worktree path. Values are shell-escaped so a path/ref with spaces
    /// or metacharacters stays a single, safe argument.
    /// A remote worktree's diff resolves its merge-base in the session's own
    /// shell, on its machine, and diffs against that: git's terminal
    /// difftool by default (never `-g`: no display over SSH), a command
    /// `diff_tool:`, or the project's `review.diff_command`.
    #[test]
    fn a_remote_diff_resolves_its_merge_base_there() {
        let wt = std::path::Path::new("/srv/demo/.shelbi/wt/delta");
        let mut project = demo_project("demo");
        let base = "__shelbi_base=$(git merge-base main HEAD) && ";

        let cmd = remote_diff_session_command(&project, wt, None).unwrap();
        assert!(cmd.starts_with("cd /srv/demo/.shelbi/wt/delta && "), "{cmd}");
        assert!(
            cmd.contains(&format!("{base}git difftool -d -y \"$__shelbi_base\" HEAD")),
            "{cmd}"
        );
        assert!(!cmd.contains(" -g "), "{cmd}");

        let app = shelbi_state::ToolChoice::App {
            app: "/Applications/Kaleidoscope.app".into(),
        };
        let cmd = remote_diff_session_command(&project, wt, Some(&app)).unwrap();
        assert!(cmd.contains("git difftool -d -y \"$__shelbi_base\" HEAD"), "an app takes git's path: {cmd}");

        let difft = shelbi_state::ToolChoice::Command("difft".into());
        let cmd = remote_diff_session_command(&project, wt, Some(&difft)).unwrap();
        assert!(cmd.contains(base), "{cmd}");
        assert!(cmd.contains("diff --ext-diff \"$__shelbi_base\" HEAD"), "{cmd}");

        project.review.diff_command = Some("skim {base} {head}".into());
        let cmd = remote_diff_session_command(&project, wt, Some(&difft)).unwrap();
        assert!(cmd.contains(&format!("{base}skim \"$__shelbi_base\" HEAD")), "{cmd}");
        assert!(!cmd.contains("__SHELBI_REMOTE_BASE__"), "{cmd}");
    }

    #[test]
    fn render_diff_command_substitutes_and_shell_escapes_placeholders() {
        let out = render_diff_command(
            "mytool {worktree} {base} {head}",
            std::path::Path::new("/tmp/my wt"),
            "abc123",
        );
        assert_eq!(out, "mytool '/tmp/my wt' abc123 HEAD");
    }

    /// Either invocation is wrapped so a diff tool that exits without rendering
    /// leaves a readable message (and holds the pane) rather than only git
    /// warnings — AC #4.
    #[test]
    fn diff_pane_command_surfaces_a_message_on_nonzero_exit() {
        for override_cmd in [None, Some("skim {base} {head}")] {
            let cmd =
                diff_pane_command(std::path::Path::new("/tmp/wt"), "abc123", override_cmd, false);
            assert!(
                cmd.contains("exited without rendering"),
                "carries a readable failure message: {cmd}"
            );
            assert!(
                cmd.contains("review.diff_command"),
                "points at the escape hatch: {cmd}"
            );
            assert!(
                cmd.contains("read -r"),
                "holds the pane so the message is legible: {cmd}"
            );
        }
    }







    // -- review_layout_state (the late-connecting client's state query) -----

    /// A client that connects after the layout events have fired reads
    /// [`review_layout_state`] and lays itself out from current state — no tmux
    /// involved. It must return exactly the review-column tasks pinned to a
    /// review-tagged slot, and nothing else: not a dev-column task, not a done
    /// task, and not a review-column task parked on a non-review slot.
    #[test]
    fn review_layout_state_lists_only_review_column_tasks_on_review_slots() {
        let _lock = crate::test_lock::acquire();
        let proj = format!("review-layout-state-{}", std::process::id());
        let home = std::env::temp_dir().join(format!("shelbi-rls-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);

        shelbi_state::save_project(&demo_project(&proj)).unwrap();
        // The one slot a client should lay out: a review-column task on the
        // review-tagged slot.
        shelbi_state::save_task(&proj, &task_on("t-rev", "review-1", Column::review()), "b").unwrap();
        // Excluded: a dev-column task on the dev slot…
        shelbi_state::save_task(&proj, &task_on("t-dev", "alpha", Column::in_progress()), "b").unwrap();
        // …a finished task still pinned to the review slot (it left review)…
        shelbi_state::save_task(&proj, &task_on("t-done", "review-1", Column::done()), "b").unwrap();
        // …and a review-column task parked on a NON-review slot (its window is a
        // plain dev pane, never the embedded interface).
        shelbi_state::save_task(&proj, &task_on("t-misowned", "alpha", Column::review()), "b").unwrap();

        let state = review_layout_state(&proj).unwrap();
        assert_eq!(
            state,
            vec![ReviewSlotLayout {
                workspace: "review-1".into(),
                task: "t-rev".into(),
            }],
            "only the review-column task on the review-tagged slot is laid out"
        );

        match prev_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The TUI runs [`review_layout_state`] about once a second while a review
    /// is open (the close-reconcile). On a GitHub board it used to call
    /// `list()`, a live `issues?state=all --paginate` sweep of the whole issue
    /// history (~17 REST calls per pass on a 1,700-issue repo), which drained
    /// the 5,000/hour core quota in under an hour on an idle board. It must read
    /// the daemon-published board index instead and spawn **no** `gh` at all,
    /// and a stale index must read as "unknown" (an error), never as "closed".
    #[test]
    fn review_layout_state_reads_the_board_index_and_spawns_no_gh() {
        let _lock = crate::test_lock::acquire();
        let proj = format!("review-layout-gh-{}", std::process::id());
        let home = std::env::temp_dir().join(format!("shelbi-rls-gh-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);

        let mut project = demo_project(&proj);
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();
        // Assignment on a remote board lives in the local overlay.
        shelbi_state::set_task_assignment(&proj, "t-rev", Some("review-1")).unwrap();

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rec = std::sync::Arc::clone(&calls);
        shelbi_state::set_test_gh_runner(move |_args: &[&str]| {
            rec.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(String::new())
        });

        let issue = |id: &str, column: Column| shelbi_state::IssueFile {
            task: task_on(id, "review-1", column),
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        };
        let mut idx = shelbi_state::BoardIndex::fresh(vec![
            issue("t-rev", Column::review()),
            issue("t-dev", Column::in_progress()),
        ]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index(&proj, &idx).unwrap();

        // An hour of idle reconcile passes, compressed: every one is answered
        // from the index.
        for _ in 0..60 {
            assert_eq!(
                review_layout_state(&proj).unwrap(),
                vec![ReviewSlotLayout {
                    workspace: "review-1".into(),
                    task: "t-rev".into(),
                }],
            );
        }

        // A stale index can't prove the review closed: unknown, not empty.
        idx.stale = true;
        shelbi_state::write_board_index(&proj, &idx).unwrap();
        assert!(review_layout_state(&proj).is_err(), "a stale index is not a definitive read");

        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the review close-reconcile must never call gh"
        );

        shelbi_state::clear_test_gh_runner();
        match prev_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- review_session::close_review (the native TUI teardown, AC #6) ------

    /// Closing a review (the single-process TUI's teardown, `rt-tui-review`)
    /// reaps the review slot's dev-server process group — freeing the port it
    /// held — and clears the pgid record. The editor/diff session kills are
    /// best-effort over sessions that aren't up in this unit test (a no-op), so
    /// this focuses on the server+port half, which is the part with a durable
    /// side effect to assert. (The process-group reap mechanics themselves are
    /// also covered by `workspace::stop_review_server`'s test.)
    #[test]
    fn close_review_reaps_the_dev_server_and_frees_the_port() {
        let _lock = crate::test_lock::acquire();
        let proj = format!("close-review-{}", std::process::id());
        let home = std::env::temp_dir().join(format!("shelbi-closerev-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);

        shelbi_state::save_project(&demo_project(&proj)).unwrap();
        // A review-column task loaded on the review-tagged slot `review-1`.
        shelbi_state::save_task(&proj, &task_on("t-rev", "review-1", Column::review()), "b")
            .unwrap();

        // Stand in for the `shelbi __review-serve` launch: a setsid session
        // leader (its own process group) that outlives the call until reaped.
        let mut cmd = shelbi_core::platform::sh_command("sleep 300");
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        shelbi_core::platform::detach_command(&mut cmd);
        let mut child = cmd.spawn().expect("spawn stub server");
        let pgid = child.id() as i32;
        // Windows has no group probe; the leader stands for its tree.
        #[cfg(unix)]
        let pgroup_alive = |pgid: i32| unsafe { libc::kill(-pgid, 0) == 0 };
        #[cfg(windows)]
        let pgroup_alive = |pgid: i32| shelbi_core::platform::pid_alive(pgid as u32);

        let path = shelbi_state::review_serve_pgid_path(&proj, "review-1").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Write the record the way the `__review-serve` wrapper does, start
        // time included where the platform has one (Windows). Teardown leaves
        // an unverified Windows pid alone, so a pgid-only record there meant
        // nothing was reaped: `child.wait()` below then sat out the whole
        // `sleep 300`, holding the test lock and stalling every test behind it.
        let body = match shelbi_core::platform::process_start_time(child.id()) {
            Some(started) => format!("{pgid}\n{started}\n"),
            None => format!("{pgid}\n"),
        };
        std::fs::write(&path, body).unwrap();
        assert!(pgroup_alive(pgid), "server group alive before close");

        // Close the review: the daemon's half ends the sessions and frees the
        // port (reaps the server's process group).
        crate::review_session::close_review(&proj, "t-rev").unwrap();

        let _ = child.wait();
        let mut gone = false;
        let deadline = std::time::Instant::now() + crate::TEST_WAIT;
        while std::time::Instant::now() < deadline {
            if !pgroup_alive(pgid) {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(gone, "the dev-server process group must be gone (port freed)");
        assert!(
            shelbi_state::read_review_serve_pgid(&proj, "review-1")
                .unwrap()
                .is_none(),
            "the pgid record must be cleared after close"
        );

        match prev_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A project whose review slot's worktree lives under a scratch `home`, so a
    /// test can plant the review-loaded marker there. Returns the marker's path.
    fn project_with_marker(proj: &str, home: &std::path::Path) -> std::path::PathBuf {
        let mut project = demo_project(proj);
        project.machines[0].work_dir = home.join("repo");
        shelbi_state::save_project(&project).unwrap();
        let marker = crate::workspace::workspace_review_loaded_marker(
            &project.machines[0],
            project.workspace("review-1").unwrap(),
        );
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        marker
    }

    /// The client's Close arrives after the decision, with the card already out
    /// of review. It still clears the marker naming the task, since the next task
    /// loaded on the slot must not find it, but one naming the next task stays.
    #[test]
    fn close_review_after_the_decision_clears_only_the_tasks_own_marker() {
        let _lock = crate::test_lock::acquire();
        let proj = format!("close-decided-{}", std::process::id());
        let home = std::env::temp_dir().join(format!("shelbi-closedec-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);

        let marker = project_with_marker(&proj, &home);
        shelbi_state::save_task(&proj, &task_on("t-done", "review-1", Column::done()), "b")
            .unwrap();

        std::fs::write(&marker, "t-done http://localhost:4310\n").unwrap();
        crate::review_session::close_review(&proj, "t-done").unwrap();
        assert!(!marker.exists(), "the decided task's marker goes with its close");

        std::fs::write(&marker, "t-next http://localhost:4310\n").unwrap();
        crate::review_session::close_review(&proj, "t-done").unwrap();
        assert!(marker.exists(), "a late close leaves the next task's marker alone");

        match prev_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn close_review_window_clears_the_slots_marker() {
        let _lock = crate::test_lock::acquire();
        let proj = format!("close-window-{}", std::process::id());
        let home = std::env::temp_dir().join(format!("shelbi-closewin-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);

        let marker = project_with_marker(&proj, &home);
        shelbi_state::save_task(&proj, &task_on("t-rev", "review-1", Column::review()), "b")
            .unwrap();
        std::fs::write(&marker, "t-rev\n").unwrap();

        close_review_window(&proj, "t-rev").unwrap();
        assert!(!marker.exists());

        match prev_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- close_review_window (accept teardown) ------------------------------



    /// A hub project named `name` with one dev slot (`alpha`, untagged) and one
    /// `review`-tagged slot (`review-1`), so the accept-teardown scoping can be
    /// exercised against both.
    fn demo_project(name: &str) -> shelbi_core::Project {
        use shelbi_core::*;
        let mut runners = std::collections::BTreeMap::new();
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
            name: name.into(),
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

    fn task_on(id: &str, slot: &str, column: Column) -> shelbi_core::Issue {
        let now = chrono::Utc::now();
        shelbi_core::Issue {
            id: id.into(),
            title: id.into(),
            column,
            priority: 0,
            assigned_to: Some(slot.into()),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }



























}
