//! Workspace lifecycle: the pre-declared agent slots that pick up Kanban
//! tasks. See [`crate::ensure_dashboard`] for the project's overall tmux
//! layout; this module is concerned only with the per-workspace slot.
//!
//! Each workspace owns a stable worktree at
//! `<machine.work_dir>/.shelbi/wt/<workspace-name>`. The worktree persists
//! across tasks; the workspace switches branches between assignments. The
//! workspace's tmux pane (window for local hub workspaces, session for remote
//! workspaces) is killed and re-created on every assignment to clear the
//! agent's context — that's the user-specified semantics.
//!
//! Reviewer hint: this module does no state writes to task files; the
//! caller (CLI) is responsible for updating `assigned_to` / `branch` /
//! `column`. We just stand up the worktree + tmux pane + claude.

use std::path::{Path, PathBuf};

use shelbi_core::{
    validate_task_id, Error, Host, Issue, Machine, Project, PromptInjectionKind, Result,
    RunnerKind, WorkspaceSpec,
};

use shelbi_core::pool::WorkspaceDir;

use crate::folder::AgentDir;
use crate::offline::StartedBy;
use crate::session_backend::{backend, KillReason, Liveness, SessionBackend, SessionTarget};
use session_plan::Conversation;
use shelbi_state::{ResumeReason, SessionPlan};

pub(crate) mod opencode;
pub(crate) mod codex_session;
pub(crate) mod session_plan;
pub use codex_session::report_thread as report_codex_thread;
pub use session_plan::{read_board_with_sessions, working_sessions};
pub use opencode::{
    LEGACY_OPENCODE_PLUGIN_REL, OPENCODE_CONFIG_REL, OPENCODE_DIR_REL, OPENCODE_INSTRUCTIONS_REL,
    OPENCODE_PLUGIN_ALIVE_REL, OPENCODE_PLUGIN_BEACON_WAIT, OPENCODE_PLUGIN_DIR_REL,
    OPENCODE_PLUGIN_LOCK_REL, OPENCODE_PLUGIN_SILENT_REASON, OPENCODE_SKILLS_REL,
};
pub(crate) use opencode::{deploy_orchestrator_opencode_plugin, write_orchestrator_opencode_preamble};
#[cfg(test)]
pub(crate) use opencode::{deploy_opencode_plugin, opencode_plugin_js, render_opencode_instructions};


/// Filter `git status --porcelain` output down to the lines that represent
/// *user-authored* changes — i.e. drop shelbi's own footprint in the worktree.
///
/// Two families of paths are shelbi's, not the user's, and must never block a
/// dispatch or rebase:
///
/// - `.claude/` — shelbi's deploy footprint (`settings.json`,
///   `agent-instructions.md`, the system-plugin mount). Normally gitignored,
///   but a repo that hasn't ignored it yet still shouldn't wedge on it.
/// - `.shelbi/` — shelbi's own runtime scratch (`.shelbi/messages/` inter-agent
///   mail, the worker-authored `.shelbi/pr-body.md` PR description, the
///   per-worktree handoff markers — `shelbi-ready`, `shelbi-transition`, and
///   their sidecars — and other daemon state) written into the worktree root.
///   It is never user work, so an otherwise-idle worktree whose only untracked
///   entry is `.shelbi/` must read as clean and dispatchable.
///
/// Callers pass `git status --porcelain -z` (NUL-delimited) output. The `-z`
/// form is load-bearing: plain porcelain quotes paths with unusual bytes
/// (`"a\tb"`) and renders renames as `orig -> new`, both of which defeat a
/// naive `line.get(3..)` carve-out and can mis-classify one of shelbi's own
/// paths as user work (a spurious "uncommitted changes" block). Under `-z`
/// paths are emitted verbatim and each record is `XY <path>`; a rename/copy
/// (`R`/`C`) carries its origin path as the *next* NUL-separated field, which
/// we consume so it isn't re-parsed as a status record. The carve-out is
/// keyed on the destination path.
///
/// Returns the surviving records (each still `XY <path>`) so error messages
/// keep their familiar shape.
pub(crate) fn user_dirty_porcelain_lines(porcelain_z: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut records = porcelain_z.split('\0');
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        // Index or worktree status of R/C means an origin-path field trails
        // this record — pull it off the stream so the loop doesn't treat it
        // as its own entry.
        let bytes = record.as_bytes();
        let is_rename_or_copy =
            matches!(bytes.first(), Some(b'R' | b'C')) || matches!(bytes.get(1), Some(b'R' | b'C'));
        if is_rename_or_copy {
            let _ = records.next();
        }
        let path = record.get(3..).unwrap_or("");
        if !is_shelbi_scratch_path(path) {
            out.push(record);
        }
    }
    out
}

/// True when `path` (as it appears in porcelain output) is one of shelbi's
/// own worktree paths — `.claude/` deploy footprint or `.shelbi/` runtime
/// scratch — rather than user work. See [`user_dirty_porcelain_lines`].
fn is_shelbi_scratch_path(path: &str) -> bool {
    path.starts_with(".claude/")
        || path == ".claude"
        || path.starts_with(".shelbi/")
        || path == ".shelbi"
}

/// The session target addressing a workspace's agent. Local workspaces get a
/// slot (`shelbi-<project>`, `<workspace>`) under the project session; remote
/// workspaces get their own `shelbi-w-<workspace>` session (so they survive SSH
/// drops).
pub fn workspace_target(project: &Project, workspace: &WorkspaceSpec) -> Result<SessionTarget> {
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
    Ok(match machine.host() {
        Host::Local => {
            SessionTarget::slot(format!("shelbi-{}", project.name), workspace.name.clone())
        }
        Host::Ssh { .. } => SessionTarget::slot(format!("shelbi-w-{}", workspace.name), "agent"),
    })
}

/// `<machine.work_dir>/.shelbi/wt/<workspace-name>` — the workspace's persistent
/// worktree path on its machine (`shelbi_core::pool::workspace_worktree`, which
/// the clients' toolkit-free settings state derives it with too).
pub fn workspace_worktree(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    shelbi_core::pool::workspace_worktree(machine, workspace)
}

/// Identity shown in the shell's idle-workspace placeholder (the main area a
/// client lands on when it opens a declared workspace that has no live
/// session). Assembled from the project config plus — for a local machine — a
/// quick read of the worktree's current branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleWorkspaceIdentity {
    /// The machine the workspace is declared on.
    pub machine: String,
    /// Whether that machine is a remote (SSH) host.
    pub is_remote: bool,
    /// The worktree's current git branch. Resolved only for a local machine —
    /// an instant `git` read — and left `None` for a remote workspace (whose
    /// branch would need an SSH round-trip we don't want an idle-open to block
    /// on) or when the worktree can't be read (missing, detached HEAD, not a
    /// repo yet).
    pub branch: Option<String>,
}

/// Resolve the [`IdleWorkspaceIdentity`] for `workspace` in `project`, or
/// `None` when the project config can't load or names no such workspace /
/// machine. Does blocking IO (config load + a local `git` read), so callers
/// run it off the UI thread.
pub fn resolve_idle_workspace(project: &str, workspace: &str) -> Option<IdleWorkspaceIdentity> {
    let p = shelbi_state::load_project(project).ok()?;
    let spec = p.workspace(workspace)?;
    let machine = p.machine(&spec.machine)?;
    let host = machine.host();
    let is_remote = !host.is_local();
    let branch = if is_remote || p.no_git() {
        None
    } else {
        worktree_current_branch(&host, &workspace_worktree(machine, spec))
    };
    Some(IdleWorkspaceIdentity {
        machine: spec.machine.clone(),
        is_remote,
        branch,
    })
}

/// How long [`worktree_current_branch`] waits on its `git rev-parse`.
const BRANCH_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The worktree's current branch via `git rev-parse --abbrev-ref HEAD`, or
/// `None` when the worktree is missing, isn't a git repo, or is on a detached
/// HEAD (no branch to name). Best-effort: any failure reads as "unknown".
pub(crate) fn worktree_current_branch(host: &Host, worktree: &Path) -> Option<String> {
    let dir = worktree.to_string_lossy();
    // A display read: a remote machine that doesn't answer promptly leaves
    // the branch unknown rather than holding the caller for the git default.
    let out = crate::git::run_in_dir_with_deadline(
        host,
        &dir,
        &["git", "rev-parse", "--abbrev-ref", "HEAD"],
        BRANCH_READ_DEADLINE,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() || s == "HEAD" {
        None
    } else {
        Some(s)
    }
}

/// The ready-handoff file marker for a workspace:
/// `<worktree>/.shelbi/shelbi-ready`.
///
/// The workspace writes its current task id here to signal "I'm done, advance
/// me"; the hub poller reads it (`stat`/`cat`, local or over SSH), moves the
/// task forward to its workflow's handoff status, and clears the file. This
/// replaces the old pane-title / `shelbi task move` handoff, both of which
/// raced Claude's own OSC title writes and the Stop hook. A file survives
/// both: nothing the agent's UI does can clobber it.
///
/// It lives under `.shelbi/` (not the worktree root) on purpose — `.shelbi/`
/// is shelbi's own per-worktree runtime scratch (inter-agent `messages/`, the
/// worker-authored `pr-body.md`, and these markers), already treated as
/// shelbi's by [`is_shelbi_scratch_path`] and ignored wholesale by the
/// worktree's `.gitignore`. Keeping the marker there means it never shows up
/// as user work in `git status --porcelain` and so never trips
/// [`sync_worktree`]'s clean-worktree check. (Markers used to live under
/// `.claude/`, shelbi's deploy footprint; they moved out because `.claude/` is
/// runner-specific agent config, not shelbi state — see
/// [`legacy_workspace_ready_marker`] for the transition fallback.)
pub fn workspace_ready_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-ready")
}

/// The pre-move location of the ready marker,
/// `<worktree>/.shelbi/shelbi-ready`.
///
/// Before the per-worktree markers moved from `.claude/` to `.shelbi/`, the
/// dispatch prompt told workers to write the ready signal here. A worker
/// dispatched *before* the move is still running against a prompt that names
/// this path, so during the transition the poller reads it as a fallback when
/// the new [`workspace_ready_marker`] is absent, and dispatch clears it
/// alongside the new one. Remove in a later release once no pre-move worker can
/// still be in flight.
pub fn legacy_workspace_ready_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".claude")
        .join("shelbi-ready")
}

thread_local! {
    /// What this thread's [`look_for_markers`] found, while its guard lives.
    static MARKER_LOOK: std::cell::RefCell<Option<MarkerLook>> = const { std::cell::RefCell::new(None) };
}

/// Which of a remote workspace's markers exist, from one `ssh`.
struct MarkerLook {
    host: Host,
    looked: Vec<PathBuf>,
    present: std::collections::HashSet<PathBuf>,
}

impl MarkerLook {
    /// `marker` was looked for on `host` and isn't there, so reading it
    /// would only fail.
    fn says_absent(&self, host: &Host, marker: &Path) -> bool {
        self.host == *host && self.looked.iter().any(|m| m == marker) && !self.present.contains(marker)
    }
}

/// While it lives, the markers its [`look_for_markers`] found missing read as
/// missing on this thread without an `ssh` each.
pub(crate) struct MarkerLookGuard(());

impl Drop for MarkerLookGuard {
    fn drop(&mut self) {
        MARKER_LOOK.with(|look| look.borrow_mut().take());
    }
}

/// Look for all of a remote workspace's `markers` with one `ssh`, so the
/// reads that follow on this thread (while the guard lives) start a `cat` only
/// for those that exist. The poller reads four on every tick (the ready and
/// transition markers, each at its current and legacy path), and most ticks
/// find none. A machine SSH can't reach has none to give this tick. `None`
/// (and every read goes over `ssh` as before) for a local host, which reads
/// them off disk, and when the look fails some other way.
pub(crate) fn look_for_markers(host: &Host, markers: &[PathBuf]) -> Option<MarkerLookGuard> {
    const LOOK: &str = r#"for f in "$@"; do if [ -e "$f" ]; then printf '%s\n' "$f"; fi; done"#;
    if host.is_local() || markers.is_empty() {
        return None;
    }
    let texts: Vec<String> = markers.iter().map(|m| m.to_string_lossy().into_owned()).collect();
    // A name the answer's lines can't carry, or one that isn't a name, is
    // read as before.
    if texts.iter().zip(markers).any(|(t, m)| t.contains('\n') || Path::new(t) != m.as_path()) {
        return None;
    }
    let present = if crate::remote_session::ssh_reaches(host) {
        let mut argv = vec!["sh", "-c", LOOK, "sh"];
        argv.extend(texts.iter().map(String::as_str));
        let out = shelbi_ssh::run(host, argv).ok()?;
        match out.status.code() {
            Some(0) => String::from_utf8_lossy(&out.stdout).lines().map(PathBuf::from).collect(),
            // ssh's own failure: the reads would each fail the same way.
            Some(255) => std::collections::HashSet::new(),
            _ => return None,
        }
    } else {
        // Asked of its relay, which every workspace on the machine shares:
        // one `ssh` (and its timeout) for all of them, not one each. The
        // markers wait for a tick it answers.
        std::collections::HashSet::new()
    };
    MARKER_LOOK.with(|look| {
        *look.borrow_mut() = Some(MarkerLook {
            host: host.clone(),
            looked: markers.to_vec(),
            present,
        })
    });
    Some(MarkerLookGuard(()))
}

/// A marker's bytes, `Ok(None)` when it has none to give (`cat` failed: a
/// missing file above all). A local one is read off disk, as `cat` would have
/// read it; a remote one with `cat` over `shelbi-ssh`, which fails only when
/// ssh itself does.
///
/// The poller reads every workspace's ready and transition markers, at both
/// their paths, on every tick: as a local `cat` that was four processes per
/// idle workspace every five seconds.
fn read_marker_bytes(host: &Host, marker: &Path) -> Result<Option<Vec<u8>>> {
    if host.is_local() {
        return Ok(std::fs::read(marker).ok());
    }
    if MARKER_LOOK.with(|look| look.borrow().as_ref().is_some_and(|look| look.says_absent(host, marker))) {
        return Ok(None);
    }
    let path = marker.to_string_lossy();
    let out = shelbi_ssh::run(host, ["cat", path.as_ref()]).map_err(Error::Io)?;
    if out.status.code() == Some(255) {
        // ssh's own failure: nobody looked.
        let stderr = String::from_utf8_lossy(&out.stderr);
        let why = shelbi_ssh::failure::last_line(&stderr).unwrap_or_else(|| "ssh failed".into());
        return Err(Error::Io(std::io::Error::other(why)));
    }
    Ok(out.status.success().then_some(out.stdout))
}

/// Read the ready-handoff marker, returning the task id the workspace wrote
/// into it (trimmed) or `None` if the marker is absent or empty. Works for
/// both local and remote workspaces ([`read_marker_bytes`]).
///
/// The marker body is a plain task id, so we validate it against
/// [`validate_task_id`] — the same allowlist task ids pass everywhere else —
/// before returning it. That rejects two failure modes as an `Err` (which the
/// poller logs and, crucially, does *not* clear the marker on, so the signal
/// survives to the next tick): a torn write (a half-flushed id from a
/// non-atomic writer, though workers now write atomically) and a hostile body
/// (e.g. anything but a bare id that a stray program dropped into the file).
/// An invalid body never drives a board move.
pub fn read_ready_marker(host: &Host, marker: &Path) -> Result<Option<String>> {
    let path = marker.to_string_lossy().into_owned();
    let Some(bytes) = read_marker_bytes(host, marker)? else {
        // Missing file: the workspace simply hasn't signalled it's done yet.
        return Ok(None);
    };
    let content = String::from_utf8_lossy(&bytes).trim().to_string();
    if content.is_empty() {
        return Ok(None);
    }
    validate_task_id(&content).map_err(|_| {
        Error::Other(format!(
            "ready marker at {path} holds an invalid task id ({content:?}); leaving it in place"
        ))
    })?;
    Ok(Some(content))
}

/// The review-serving file marker for a review workspace:
/// `<worktree>/.shelbi/shelbi-review-loaded`.
///
/// The hub poller writes this once the serve recipe's `ready:` probe passes
/// (the deterministic path — see [`probe_review_slot_serving`] /
/// [`write_review_loaded_marker`]); a Review agent may also write it itself
/// (e.g. a diff-only review, or a recipe with no probe). Where
/// [`workspace_ready_marker`] is the dev worker's
/// "I'm done, hand me off" signal, this is the review slot's "the branch is
/// actually serving now" signal: the durable, UI-proof handoff the sidebar
/// gates **Ready for Review** on, so a task claims "ready" only once a human
/// can really open it (see [`read_review_loaded_marker`]).
///
/// Body is the task id, optionally followed by the serving URL
/// (`<task-id> http://host:port`); a diff-only review writes the id alone.
/// It lives under `.shelbi/` for the same reason as the other markers: that
/// directory is shelbi's gitignored per-worktree runtime scratch, so the
/// marker never dirties the worktree between tasks.
pub fn workspace_review_loaded_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-review-loaded")
}

/// Read the review-loaded marker, returning the task id the review workspace
/// wrote (the first whitespace-delimited token — the trailing URL, if any, is
/// not needed here) or `None` when the marker is absent or empty.
///
/// Like [`read_ready_marker`], a **local** review slot (the common case —
/// hub-hosted review workspaces) is read straight off the filesystem so the
/// sidebar's refresh loop never forks a `cat` per review task; a **remote**
/// slot routes `cat` through `shelbi-ssh`. A body
/// whose leading token isn't a valid task id surfaces as an `Err` (the caller
/// treats that as "not serving" and leaves the marker untouched) rather than
/// driving a UI state off a torn or hostile write.
pub fn read_review_loaded_marker(host: &Host, marker: &Path) -> Result<Option<String>> {
    let content = if host.is_local() {
        match std::fs::read_to_string(marker) {
            Ok(s) => s,
            // Missing marker → the review slot simply hasn't confirmed serving
            // yet. Not an error for us.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::Io(e)),
        }
    } else {
        let path = marker.to_string_lossy().into_owned();
        let out = shelbi_ssh::run(host, ["cat", path.as_str()]).map_err(Error::Io)?;
        if !out.status.success() {
            // Missing file → cat exits non-zero. Not an error: the review slot
            // hasn't signalled it's serving yet.
            return Ok(None);
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let Some(task_id) = content.split_whitespace().next() else {
        return Ok(None);
    };
    validate_task_id(task_id).map_err(|_| {
        Error::Other(format!(
            "review-loaded marker at {} holds an invalid task id ({task_id:?}); ignoring it",
            marker.display()
        ))
    })?;
    Ok(Some(task_id.to_string()))
}

/// Remove the ready-handoff marker (idempotent — `rm -f` succeeds if absent).
/// Called once the poller has consumed the signal, and again at task start to
/// clear any stale marker before the worktree is reused.
pub fn clear_ready_marker(host: &Host, marker: &Path) -> Result<()> {
    let path = marker.to_string_lossy().into_owned();
    shelbi_ssh::run(host, ["rm", "-f", path.as_str()]).map_err(Error::Io)?;
    Ok(())
}

/// The ready-handoff **deferral** sidecar for a workspace:
/// `<worktree>/.shelbi/shelbi-ready-deferred`.
///
/// When the poller reads a [`workspace_ready_marker`] but the task load fails
/// with a *transient* backend error (network blip, GitHub 403/rate-limit,
/// timeout, malformed response) it must NOT clear the ready marker — the worker
/// wrote it exactly once, so clearing on a load error strands a finished task
/// in-progress forever. Instead it leaves the ready marker in place and retries
/// next tick. This sidecar records the error class of the current outage so the
/// deferral is logged (and recorded on `events.log`) once per outage rather than
/// every tick; a later *successful* read clears it, arming the next outage to
/// log afresh. Lives under `.shelbi/` for the same gitignore reason as the
/// ready marker itself.
pub fn workspace_ready_deferred_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-ready-deferred")
}

/// The transition-marker **deferral** sidecar for a workspace:
/// `<worktree>/.shelbi/shelbi-transition-deferred`.
///
/// The [`workspace_transition_marker`] counterpart of
/// [`workspace_ready_deferred_marker`]: a gate's verdict is written exactly once,
/// so a failed read of the task (or a failed move) leaves the marker in place to
/// retry next tick. This sidecar records the current `<stage>:<class>` token so
/// the deferral reaches `events.log` once rather than every tick. Consuming the
/// marker clears it, as does dispatch, which also clears the marker itself.
pub fn workspace_transition_deferred_marker(
    machine: &Machine,
    workspace: &WorkspaceSpec,
) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-transition-deferred")
}

/// The ready-handoff **refusal** sidecar for a workspace:
/// `<worktree>/.shelbi/shelbi-ready-refused`.
///
/// When the poller's pre-push worktree check (see
/// [`verify_worktree_ready_for_handoff`]) refuses a ready marker — the worker
/// left uncommitted work, or the branch has no commits ahead of base — the card
/// stays in its active status with the ready marker *in place* so the handoff
/// auto-proceeds the moment the worker commits. Left unguarded, that would re-log
/// the refusal and re-nudge the worker on every tick. This sidecar records the
/// current refusal token (e.g. `uncommitted-changes` / `no-commits-ahead`) so the
/// refusal is logged and the worker messaged **once per distinct reason** rather
/// than every poll; the handoff proceeding (a passing check) clears it, arming the
/// next refusal to surface afresh. Lives under `.shelbi/` for the same gitignore
/// reason as the ready marker itself, and reuses the [`read_deferred_marker`] /
/// [`write_deferred_marker`] / [`clear_deferred_marker`] trio (all path-generic).
pub fn workspace_ready_refused_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-ready-refused")
}

/// The handoff-**push** retry ledger for a workspace:
/// `<worktree>/.shelbi/shelbi-push-blocked`.
///
/// The ready handoff pushes the workspace branch to origin before advancing the
/// card (see `poller::push_workspace_branch_before_handoff`). When that push is
/// rejected it leaves the ready marker in place and retries next tick — which,
/// unbounded, looped for over an hour in the incident this fixes. This sidecar
/// bounds that: it records the current local tip, the transient-failure attempt
/// count, and whether the push is terminally blocked (a [`PushOutcome::Blocked`]
/// foreign-commit refusal, or the retry cap exceeded). While a tip stays blocked
/// the poller still re-attempts the push each tick (cheaply, so an out-of-band
/// origin reconcile completes the handoff) but stays quiet — it re-emits nothing
/// and does not re-nudge (no tight loop); a *new* local tip (the worker
/// committed a fix) resets the ledger so the next tip gets a fresh budget. A
/// successful push clears it. Lives under
/// `.shelbi/` for the same gitignore reason as the ready marker itself, and uses
/// the [`read_deferred_marker`] / [`write_deferred_marker`] / [`clear_deferred_marker`]
/// trio.
pub fn workspace_push_blocked_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-push-blocked")
}

/// The handoff-push **provenance** marker for a workspace:
/// `<worktree>/.shelbi/shelbi-pushed-tip`, one `<branch> <sha>` line per branch.
///
/// It records the last commit *Shelbi itself pushed* to `origin/<branch>` for
/// this workspace. [`push_workspace_branch_to_origin`] uses it to decide whether
/// a non-fast-forward force is safe: the only remote tip we may overwrite is one
/// Shelbi put there and the worker has since rewritten (rebase / amend / squash)
/// — then nothing foreign can be lost. A live remote tip that is *not* the
/// recorded one is foreign work from another clone, and the push blocks.
///
/// Why provenance and not a content/tree comparison: a re-dispatched worker that
/// folds a review fix into its existing commit commonly *edits* an existing line
/// (not only adds), and often rebases onto a moved base too. Neither is
/// distinguishable from a foreign push by tree content alone (an edited line and
/// a base move both make the remote side carry lines the local tip lacks), so a
/// content check would wrongly block the exact rework this must allow. Recording
/// what Shelbi pushed sidesteps that entirely.
///
/// The body is branch-qualified so a workspace reused for a later task on a
/// different branch does not inherit a stale branch's pushed tip (the recorded
/// branch must match before the sha is trusted). It keeps a line *per branch*
/// rather than only the latest push: a workspace commonly hands off task A,
/// runs task B, and then gets A bounced back to it for a rebase. A single slot
/// held only B's push by then, so A's rebased push found no provenance and
/// blocked forever (the `dt-figma-qa-activity` incident). Lives under `.shelbi/` for the
/// same gitignore reason as the ready marker, and uses the
/// [`read_deferred_marker`] / [`write_deferred_marker`] / [`clear_deferred_marker`]
/// trio.
pub fn workspace_pushed_tip_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    pushed_tip_marker_in(&workspace_worktree(machine, workspace))
}

/// [`workspace_pushed_tip_marker`] for a caller that holds the worktree path
/// rather than its machine and workspace (`zen pr-create`, which publishes from
/// the task's worktree).
pub fn pushed_tip_marker_in(worktree: &Path) -> PathBuf {
    worktree.join(".shelbi").join("shelbi-pushed-tip")
}

/// Most branches a [`workspace_pushed_tip_marker`] remembers. A workspace works
/// one task at a time, so this only bounds the file; dropping the oldest branch
/// leaves its provenance to the `events.log` fallback.
pub(crate) const MAX_PUSHED_TIP_BRANCHES: usize = 32;

/// The [`workspace_pushed_tip_marker`] body after recording `sha` as Shelbi's
/// push for `branch`: `branch`'s line is replaced (moved last), every other
/// branch's line is kept, so a task bounced back to this workspace after it ran
/// another one still finds its own earlier push.
pub fn upsert_pushed_tip(prev: Option<&str>, branch: &str, sha: &str) -> String {
    let mut lines: Vec<&str> = prev
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            let mut it = l.split_whitespace();
            matches!((it.next(), it.next()), (Some(b), Some(_)) if b != branch)
        })
        .collect();
    let keep_from = lines.len().saturating_sub(MAX_PUSHED_TIP_BRANCHES - 1);
    lines.drain(..keep_from);
    let mut body = lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    body.push_str(&format!("{branch} {sha}"));
    body
}

/// Record `sha` as the tip Shelbi just put on `origin/<branch>` in the
/// worktree's pushed-tip sidecar, keeping every other branch's line. For a push
/// made outside the handoff (`zen pr-create` publishing the integration
/// commit): without it, a bounce's re-handoff finds origin on a commit no record
/// vouches for and blocks as `not_pushed_by_shelbi`.
pub fn record_pushed_tip(host: &Host, worktree: &Path, branch: &str, sha: &str) -> Result<()> {
    let marker = pushed_tip_marker_in(worktree);
    let prev = read_deferred_marker(host, &marker)?;
    write_deferred_marker(host, &marker, &upsert_pushed_tip(prev.as_deref(), branch, sha))
}

/// Read the deferral sidecar, returning the recorded error-class token (trimmed)
/// or `None` when it's absent or empty. Host-aware, matching the ready marker: a
/// local workspace reads straight off disk; a remote one routes `cat` through
/// `shelbi-ssh`.
pub fn read_deferred_marker(host: &Host, marker: &Path) -> Result<Option<String>> {
    let content = if host.is_local() {
        match std::fs::read_to_string(marker) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::Io(e)),
        }
    } else {
        let path = marker.to_string_lossy().into_owned();
        let out = shelbi_ssh::run(host, ["cat", path.as_str()]).map_err(Error::Io)?;
        if !out.status.success() {
            return Ok(None);
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

/// Write the deferral sidecar with the current outage's error `class`. The
/// class is a short internal token (see `poller::classify_store_error`), so no
/// escaping beyond the shell quoting the remote path needs. Best-effort by
/// contract: a failed write only risks re-logging the deferral next tick.
pub fn write_deferred_marker(host: &Host, marker: &Path, class: &str) -> Result<()> {
    let body = format!("{class}\n");
    if host.is_local() {
        if let Some(dir) = marker.parent() {
            std::fs::create_dir_all(dir).map_err(Error::Io)?;
        }
        std::fs::write(marker, body.as_bytes()).map_err(Error::Io)?;
        return Ok(());
    }
    let esc = shelbi_core::shell_escape;
    let marker_path = marker.to_string_lossy().into_owned();
    let dir_esc = marker
        .parent()
        .map(|d| esc(&d.to_string_lossy()))
        .unwrap_or_else(|| esc("."));
    let script = format!(
        "mkdir -p {dir} && printf %s {body} > {marker}",
        dir = dir_esc,
        body = esc(&body),
        marker = esc(&marker_path),
    );
    let out = shelbi_ssh::run(host, ["sh", "-c", &script]).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "writing ready-deferred marker at {marker_path} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Remove the deferral sidecar (idempotent — `rm -f` succeeds if absent).
/// Called on any *successful* task read so the next outage logs afresh.
pub fn clear_deferred_marker(host: &Host, marker: &Path) -> Result<()> {
    let path = marker.to_string_lossy().into_owned();
    shelbi_ssh::run(host, ["rm", "-f", path.as_str()]).map_err(Error::Io)?;
    Ok(())
}

/// A review slot confirmed serving by the poller's own `ready:` probe.
/// Carries the reviewable URL (if the recipe declared one) so the poller can
/// write it into the `.shelbi/shelbi-review-loaded` marker body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewServing {
    /// The resolved reviewable URL, or `None` when the recipe declared none.
    pub url: Option<String>,
}

/// Run the `review:` recipe's `ready:` probe once for the task currently loaded
/// on a review slot, returning `Some(ReviewServing)` when it exits 0 (the
/// branch is actually serving) and `None` otherwise.
///
/// `None` covers every "can't confirm serving this way" case — the server
/// isn't up yet, the recipe declares no `ready:` probe, the review slot has no
/// assigned port (so `$SLOT`/`$PORT` are unresolved), the task/workflow can't
/// be loaded, or the probe transport failed. In all of those the poller leaves
/// the marker alone (a diff-only review, or one without a probe, is still the
/// Review agent's to signal). This is called on the poll tick and must never be
/// fatal, so every failure degrades to `None` rather than propagating.
///
/// The probe runs in the review worktree (and the recipe's `workdir`, if any)
/// with the same `SLOT`/`PORT` env the Review agent's serve recipe was rendered
/// against, so a probe that references them behaves identically to the agent's.
pub fn probe_review_slot_serving(
    project: &Project,
    workspace: &WorkspaceSpec,
    task_id: &str,
) -> Option<ReviewServing> {
    let machine = project.machine(&workspace.machine)?;
    let host = machine.host();
    let tf = load_task_for_probe(project, task_id)?;
    let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task).ok()?;
    let port = workspace.slot.and_then(|s| u16::try_from(s).ok());
    let recipe = workflow.resolved_review_recipe(port)?;
    // Unresolved port → the probe still carries `$SLOT`/`$PORT`; we must not
    // guess a port, so we can't confirm serving here. Leave it to the agent
    // (which the recipe tells to stop and report the misconfiguration).
    recipe.port?;
    let probe = recipe.ready.as_deref()?;
    let worktree = workspace_worktree(machine, workspace);
    if review_ready_probe_passes(
        &host,
        &worktree,
        recipe.workdir.as_deref(),
        recipe.port.unwrap_or(0),
        task_id,
        probe,
    ) {
        Some(ReviewServing { url: recipe.url })
    } else {
        None
    }
}

/// Read `task_id` for a per-tick review probe, which only needs the card's
/// workflow. A remote board serves it from the daemon-published board index
/// ([`shelbi_state::indexed_issue`], no API call); only an id the open index
/// doesn't carry falls back to a live `get`. The poller probes every review slot
/// each tick, twice when the probe can't confirm serving, and the sidebar probes
/// on every refresh, so a live `get` here meant a steady stream of conditional
/// GETs for an issue that hadn't changed. `None` on any read failure.
fn load_task_for_probe(project: &Project, task_id: &str) -> Option<shelbi_state::IssueFile> {
    if let Some(tf) = shelbi_state::indexed_issue(&project.name, &project.issue_tracker, task_id)
    {
        return Some(tf);
    }
    shelbi_state::issue_store_for_project(project)
        .ok()?
        .get(task_id)
        .ok()
        .flatten()
}

/// Whether the task's resolved workflow declares a review server with a
/// `ready:` health check — the signal the poller probes (see
/// [`probe_review_slot_serving`]) to confirm the branch is actually serving.
///
/// `true` only when a `review:` block declares a `ready:` probe. `false` for a
/// diff-only review (no `review:` block at all) **or** a `review:` block with no
/// `ready:` probe: in either case there is no server health check to wait on, so
/// a live review-agent session is itself the "serving" signal rather than a
/// precondition the slot sits in **Loading** forever waiting for. A failure to
/// load the task or its workflow degrades to `false` (no health check to wait
/// on) rather than propagating.
pub fn review_workflow_has_health_check(project: &Project, task_id: &str) -> bool {
    let Some(tf) = load_task_for_probe(project, task_id) else {
        return false;
    };
    let Ok(workflow) = shelbi_state::load_task_workflow(&project.name, project, &tf.task) else {
        return false;
    };
    workflow_declares_health_check(&workflow)
}

/// Pure half of [`review_workflow_has_health_check`]: a workflow declares a
/// health check exactly when its `review:` block carries a `ready:` probe. The
/// serve command alone is not a health check — there is nothing to poll — so a
/// `review:` block without `ready:` reads the same as no block at all.
pub fn workflow_declares_health_check(workflow: &shelbi_core::Workflow) -> bool {
    workflow
        .review
        .as_ref()
        .and_then(|r| r.ready.as_ref())
        .is_some()
}

/// Pure decision: does a review slot read as **serving** (Ready for Review, ✓)?
///
/// Two independent signals satisfy it, so this is an `||`:
///
/// - `marker_names_task` — the durable `.shelbi/shelbi-review-loaded` marker
///   names this task. The poller writes it once a declared server's `ready:`
///   probe passes (or the agent writes it itself), so this is the "server is
///   confirmed up" path.
/// - a **URL-less review** — the workflow declares no health-checkable server
///   (`!declares_health_check`) and the slot's review-agent session is live
///   (`session_alive`). A review with nothing to probe (a diff-only or
///   ContextStore-style review) has no server to wait on, so the live agent
///   *is* the serving signal.
///
/// A review that *does* declare a health check stays **Loading** (this returns
/// `false`) until its marker lands — i.e. it keeps waiting for the server's
/// health check, never promoting on liveness alone.
pub fn review_slot_serving(
    marker_names_task: bool,
    declares_health_check: bool,
    session_alive: bool,
) -> bool {
    marker_names_task || (!declares_health_check && session_alive)
}

/// Whether `task_id`'s review slot reads as serving, wiring the two signals
/// [`review_slot_serving`] combines: the `.shelbi/shelbi-review-loaded` marker
/// (read off the slot's worktree) and — for a URL-less review — a live
/// review-agent session. A mis-configured machine reads as "not serving".
///
/// Used by the sidebar so a live, URL-less review promotes to **Ready for
/// Review** immediately, without waiting for the poll tick that writes its
/// marker. Under-claiming ready (the task shows Loading a beat longer) is the
/// conservative failure, so any probe error degrades to "not serving".
pub fn review_slot_is_serving(
    project: &Project,
    workspace: &WorkspaceSpec,
    task_id: &str,
) -> bool {
    let Some(machine) = project.machine(&workspace.machine) else {
        return false;
    };
    let host = machine.host();
    let marker = workspace_review_loaded_marker(machine, workspace);
    let marker_names_task = matches!(
        read_review_loaded_marker(&host, &marker),
        Ok(Some(marked)) if marked == task_id
    );
    // Short-circuit before the (more expensive) liveness probe: a marker hit is
    // authoritative on its own, and a review that declares a health check never
    // promotes on liveness, so neither needs the session probe.
    if marker_names_task {
        return true;
    }
    if review_workflow_has_health_check(project, task_id) {
        return false;
    }
    let session_alive = workspace_target(project, workspace)
        .ok()
        .map(|target| workspace_pane_alive(&host, &target).unwrap_or(false))
        .unwrap_or(false);
    review_slot_serving(false, false, session_alive)
}

/// Run a single review `ready:` probe on `host`, `cd`-ing into the review
/// worktree (then the recipe `workdir`, if any) and exporting the same
/// `SLOT`/`PORT`/`SHELBI_*` env the serve recipe was rendered against. Returns
/// whether it exited 0. A transport error reads as "not serving" — the poll
/// tick retries next cycle rather than treating a hiccup as fatal.
fn review_ready_probe_passes(
    host: &Host,
    worktree: &Path,
    workdir: Option<&str>,
    port: u16,
    task_id: &str,
    probe: &str,
) -> bool {
    let esc = shelbi_core::shell_escape;
    let mut cd = format!("cd {} || exit 1\n", esc(&worktree.to_string_lossy()));
    if let Some(wd) = workdir {
        cd.push_str(&format!("cd {} || exit 1\n", esc(wd)));
    }
    let script = format!(
        "export SLOT={port}\n\
         export PORT={port}\n\
         export SHELBI_TASK={task}\n\
         {cd}{probe}",
        task = esc(task_id),
    );
    matches!(
        shelbi_ssh::run(host, ["sh", "-c", &script]),
        Ok(out) if out.status.success()
    )
}

/// Distill the review notes an orchestrator/reviewer should check from a task's
/// markdown `body` — the payload of the `review-ready` signal's `notes=` field.
///
/// Preference order, so the notes point at *what to verify* rather than restate
/// the whole task:
///
/// 1. The **Acceptance Criteria** section, if present — its bullets flattened
///    into `"a; b; c"`, with list markers (`-`, `*`, `1.`) and GitHub task
///    checkboxes (`[ ]` / `[x]`) stripped. This is the section reviewers grade
///    against.
/// 2. Otherwise the **first prose paragraph** (skipping headings, horizontal
///    rules, and blank lines) as a one-line summary.
/// 3. An empty string when the body carries neither — the emitter still fires
///    (location alone is useful); it just carries no notes.
///
/// The result is a single line (inner whitespace collapsed); the emitter bounds
/// its length. Matching is case-insensitive and tolerant of `##`-level headings
/// so it works across the task templates in the repo.
pub fn review_ready_notes(body: &str) -> String {
    if let Some(criteria) = acceptance_criteria_summary(body) {
        return criteria;
    }
    first_prose_paragraph(body)
}

/// True for a markdown heading line (`#`, `##`, …). Leading whitespace is
/// tolerated so an indented heading inside a list still reads as a section break.
fn is_heading(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// The text of a heading line with its `#` markers stripped and lowercased,
/// for case-insensitive section matching.
fn heading_text_lower(line: &str) -> String {
    line.trim_start()
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
}

/// Strip a leading markdown list marker (`-`, `*`, `+`, or `1.` / `2)`) and any
/// GitHub task checkbox (`[ ]` / `[x]`) from a bullet line, returning the inner
/// text. A non-bullet line is returned trimmed and unchanged.
fn strip_list_marker(line: &str) -> String {
    let t = line.trim();
    let rest = if let Some(r) = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
    {
        r
    } else if let Some((num, r)) = t.split_once(['.', ')']) {
        // Ordered marker like `1.` / `2)` — only when the head is all digits.
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            r.trim_start()
        } else {
            t
        }
    } else {
        t
    };
    // Drop a task checkbox if one leads the bullet text.
    let rest = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
        .or_else(|| rest.strip_prefix("[X] "))
        .unwrap_or(rest);
    rest.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collect the Acceptance-Criteria section's items into `"a; b; c"`, or `None`
/// when the body has no such heading (or it's empty). Stops at the next heading
/// of any level so a trailing section doesn't bleed in.
fn acceptance_criteria_summary(body: &str) -> Option<String> {
    let mut lines = body.lines();
    // Advance to the acceptance-criteria heading.
    for line in lines.by_ref() {
        if is_heading(line) && heading_text_lower(line).contains("acceptance criteria") {
            break;
        }
    }
    let mut items: Vec<String> = Vec::new();
    for line in lines {
        if is_heading(line) {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item = strip_list_marker(trimmed);
        if !item.is_empty() {
            items.push(item);
        }
    }
    if items.is_empty() {
        None
    } else {
        Some(items.join("; "))
    }
}

/// The first prose paragraph of a body as a one-line summary: skips headings,
/// horizontal rules (`---`), and blank lines, then joins the contiguous run of
/// text lines that follows. Empty when the body is all structure.
fn first_prose_paragraph(body: &str) -> String {
    let mut para: Vec<String> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" || is_heading(line) {
            if para.is_empty() {
                continue;
            }
            break;
        }
        para.push(trimmed.to_string());
    }
    para.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Write the review-serving marker (`<worktree>/.shelbi/shelbi-review-loaded`)
/// naming `task_id`, optionally followed by the reviewable `url`. Atomic — a
/// sibling `.tmp` is written and renamed into place so the sidebar never reads
/// a half-written body (which would fail [`read_review_loaded_marker`]'s task-id
/// validation). Mirrors the Review agent's own write so the poller-written and
/// agent-written markers are byte-compatible.
///
/// The poller writes this when its own `ready:` probe confirms the slot is
/// serving — making **Ready for Review** promotion deterministic instead of
/// dependent on the agent remembering to write it.
pub fn write_review_loaded_marker(
    host: &Host,
    marker: &Path,
    task_id: &str,
    url: Option<&str>,
) -> Result<()> {
    let body = match url {
        Some(u) => format!("{task_id} {u}\n"),
        None => format!("{task_id}\n"),
    };
    let dir = marker.parent();
    let marker_path = marker.to_string_lossy().into_owned();
    let tmp_path = {
        let mut s = marker.as_os_str().to_owned();
        s.push(".tmp");
        PathBuf::from(s)
    };
    if host.is_local() {
        if let Some(dir) = dir {
            std::fs::create_dir_all(dir).map_err(Error::Io)?;
        }
        std::fs::write(&tmp_path, body.as_bytes()).map_err(Error::Io)?;
        std::fs::rename(&tmp_path, marker).map_err(Error::Io)?;
        return Ok(());
    }
    // Remote slot: mkdir -p the marker's `.shelbi/` dir, then atomically write
    // via a temp file + mv, all through one `sh -c` so it's a single round-trip.
    let esc = shelbi_core::shell_escape;
    let dir_esc = dir
        .map(|d| esc(&d.to_string_lossy()))
        .unwrap_or_else(|| esc("."));
    let script = format!(
        "mkdir -p {dir} && printf %s {body} > {tmp} && mv {tmp} {marker}",
        dir = dir_esc,
        body = esc(&body),
        tmp = esc(&tmp_path.to_string_lossy()),
        marker = esc(&marker_path),
    );
    let out = shelbi_ssh::run(host, ["sh", "-c", &script]).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "writing review-loaded marker at {marker_path} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Remove the review-serving marker (idempotent — `rm -f` succeeds if absent).
/// Called when a task is dispatched onto the slot, when its review is closed, and
/// when the poller reaps an orphaned review slot, so a stale marker naming a
/// resolved task can't keep the sidebar showing **Ready for Review**.
pub fn clear_review_loaded_marker(host: &Host, marker: &Path) -> Result<()> {
    let path = marker.to_string_lossy().into_owned();
    shelbi_ssh::run(host, ["rm", "-f", path.as_str()]).map_err(Error::Io)?;
    Ok(())
}

/// The agent-written **transition** marker for a workspace:
/// `<worktree>/.shelbi/shelbi-transition`.
///
/// Where [`workspace_ready_marker`] is the forward-only "I'm done, move me to
/// review" handoff, this marker lets an agent request an *arbitrary* status
/// transition for its own task — including a **backward** bounce. A reviewer /
/// gate agent (e.g. an Adversarial Review or Security Review agent) that finds
/// problems writes this marker to send the task back to an active status; the
/// hub poller validates the requested edge against the task's workflow
/// `transitions` and, if allowed, applies the move (see
/// `shelbi_tui::poller::maybe_apply_transition`).
///
/// ## Format
///
/// Two lines of plain UTF-8 text:
///
/// ```text
/// <task-id>
/// <target-status>
/// ```
///
/// - **Line 1** is the task id the agent is working — it must be the
///   workspace's own currently-assigned task or the poller treats the marker
///   as stale/foreign and clears it without moving anything.
/// - **Line 2** is either a **target status id** (one of the workflow's
///   declared `statuses[].id`, e.g. `in-progress`) — the primitive — or a
///   short **verb** as sugar: `reject` / `bounce`, which the poller resolves
///   to the workflow's designated active (`active`-category) status. Trailing
///   blank lines / surrounding whitespace are ignored.
///
/// Any agent can write this file directly — workspaces have no `shelbi` binary,
/// so like the ready marker it is a plain file an agent's
/// `instructions.md` can teach it to write. To be torn-write safe, write to a
/// sibling temp path and atomically `mv` it into place, exactly as the
/// ready marker prompt does:
///
/// ```sh
/// printf '%s\n%s\n' <task-id> <target-status> \
///   > .shelbi/shelbi-transition.tmp && mv .shelbi/shelbi-transition.tmp .shelbi/shelbi-transition
/// ```
///
/// It lives under `.shelbi/` for the same reason as the other markers: that
/// directory is shelbi's gitignored per-worktree runtime scratch, so the marker
/// never dirties the worktree between tasks and never trips a clean-worktree
/// check.
pub fn workspace_transition_marker(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".shelbi")
        .join("shelbi-transition")
}

/// The pre-move location of the transition marker,
/// `<worktree>/.shelbi/shelbi-transition`. See [`legacy_workspace_ready_marker`]:
/// a gate worker dispatched before the markers moved to `.shelbi/` still writes
/// here, so the poller reads it as a fallback and dispatch clears it alongside
/// the new one during the transition. Remove in a later release.
pub fn legacy_workspace_transition_marker(
    machine: &Machine,
    workspace: &WorkspaceSpec,
) -> PathBuf {
    workspace_worktree(machine, workspace)
        .join(".claude")
        .join("shelbi-transition")
}

/// A parsed transition request from the [`workspace_transition_marker`]: the
/// task id the agent is acting on and the raw target it wrote (a status id or a
/// verb like `reject` — resolution against the workflow happens poll-side, in
/// `decide_transition`, since it needs the loaded workflow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionRequest {
    /// Issue id from line 1 — validated against [`validate_task_id`].
    pub task_id: String,
    /// Raw target token from line 2 — a status id or a verb (`reject`/`bounce`).
    /// Validated only for shape here (a conservative id charset); its meaning
    /// is resolved against the workflow by the poller.
    pub target: String,
}

/// Read the transition marker, returning the [`TransitionRequest`] the workspace
/// wrote or `None` if the marker is absent or empty. Mirrors
/// [`read_ready_marker`]: routes `cat` through `shelbi-ssh` (a no-op for
/// [`Host::Local`]) and validates the body before returning it.
///
/// Two validations gate the return, and either failing surfaces as an `Err`
/// (which the poller logs and does NOT clear on — the signal survives to the
/// next tick, matching the ready marker's torn-write handling) rather than
/// driving a board move off garbage:
///
/// - **Line 1** (task id) must pass [`validate_task_id`] — the same allowlist
///   every task id passes everywhere else. Rejects a torn write (a half-flushed
///   id) and a hostile body.
/// - **Line 2** (target) must be a non-empty conservative id token
///   (alphanumeric plus `-` / `_`). The target is only ever compared against
///   workflow status ids and used to look up a column — never shell-interpolated
///   — but validating its shape keeps a stray program's junk out of the log and
///   the decision path.
///
/// Only the first two non-empty lines are consulted, so a multi-line body can't
/// tear across downstream log records.
pub fn read_transition_marker(host: &Host, marker: &Path) -> Result<Option<TransitionRequest>> {
    let path = marker.to_string_lossy().into_owned();
    let bytes = match read_marker_bytes(host, marker) {
        Ok(Some(bytes)) => bytes,
        // Missing file (or, as ever, an ssh that failed): the workspace
        // simply hasn't requested a transition.
        Ok(None) | Err(_) => return Ok(None),
    };
    let content = String::from_utf8_lossy(&bytes);
    let mut lines = content.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(task_id) = lines.next() else {
        // Present but empty/whitespace — treat as no request (poller clears it).
        return Ok(None);
    };
    validate_task_id(task_id).map_err(|_| {
        Error::Other(format!(
            "transition marker at {path} holds an invalid task id ({task_id:?}); \
             leaving it in place"
        ))
    })?;
    let target = lines.next().unwrap_or("");
    if !is_valid_status_token(target) {
        return Err(Error::Other(format!(
            "transition marker at {path} holds an invalid target status ({target:?}); \
             leaving it in place"
        )));
    }
    Ok(Some(TransitionRequest {
        task_id: task_id.to_string(),
        target: target.to_string(),
    }))
}

/// Conservative shape check for a transition marker's target token: non-empty,
/// bounded, and limited to the characters status ids and the `reject`/`bounce`
/// verbs use (ASCII alphanumerics plus `-` and `_`). Defense-in-depth — the
/// token is never shell-interpolated — but it keeps a hostile or torn body from
/// reaching the decision path or the events log.
fn is_valid_status_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Remove the transition marker (idempotent — `rm -f` succeeds if absent). The
/// `rm -f` is identical to [`clear_ready_marker`]'s; kept as a distinct name so
/// call sites read as transition-vs-ready explicitly. Called once the poller
/// has consumed the request, and at task start to clear any stale marker before
/// the worktree is reused.
pub fn clear_transition_marker(host: &Host, marker: &Path) -> Result<()> {
    clear_ready_marker(host, marker)
}

/// Outcome of [`rebase_workspace_branch_onto_default`]. Pure data — the caller
/// decides what to log and whether to surface a warning to the user. We
/// distinguish "rebase wasn't needed" from "rebase succeeded" so the
/// events.log line can call out the actually-rebased commits when there
/// are any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseOutcome {
    /// Default branch is already an ancestor of the workspace's HEAD — the
    /// branch is up to date and no rewrite was needed.
    AlreadyUpToDate { default_sha: String },
    /// Rebase finished cleanly; the worktree's HEAD is now on top of
    /// `default_sha` (and its branch moved too when HEAD was attached).
    /// `before_sha`/`after_sha` are HEAD before/after the rewrite — equal
    /// when the rebase ran but produced an empty result (rare; harmless).
    Rebased {
        before_sha: String,
        after_sha: String,
        default_sha: String,
    },
    /// Rebase ran into conflicts. We aborted it so the worktree returned to
    /// a clean state at its exact original HEAD. A failed or inexact abort is
    /// reported as [`RebaseOutcome::Skipped`] instead.
    Conflict {
        default_sha: String,
        stderr_excerpt: String,
        /// Paths git left in a conflicted (unmerged) state, captured before
        /// the abort. Never empty: a failed rebase with no unmerged paths is
        /// not a conflict and comes back as [`RebaseOutcome::Skipped`].
        /// Callers that report conflicts machine-readably (e.g. `zen probe`'s
        /// `rebase_conflict`) surface this list.
        files: Vec<String>,
    },
    /// The rebase couldn't be attempted (default branch missing, uncommitted
    /// changes that aren't ours to absorb, git itself errored) or failed for
    /// a reason other than a content conflict (`rebase_failed:<git error>`,
    /// e.g. commit signing that can't reach its key). The reason field
    /// explains why so the events.log row is actionable.
    Skipped { reason: String },
}

impl RebaseOutcome {
    /// Short status token for the `events.log` `status=` field. Stable
    /// over time — UI consumers parse this.
    pub fn status_token(&self) -> &'static str {
        match self {
            RebaseOutcome::AlreadyUpToDate { .. } => "up-to-date",
            RebaseOutcome::Rebased { .. } => "ok",
            RebaseOutcome::Conflict { .. } => "conflict",
            RebaseOutcome::Skipped { .. } => "skipped",
        }
    }

    /// Compact one-line detail string for the `events.log` `detail=`
    /// field. Short SHAs on the happy paths, a snippet of git's stderr
    /// (or the reason) on the failure paths.
    pub fn detail(&self) -> String {
        fn short(sha: &str) -> &str {
            sha.get(..7).unwrap_or(sha)
        }
        match self {
            RebaseOutcome::AlreadyUpToDate { default_sha } => {
                format!("base_sha={}", short(default_sha))
            }
            RebaseOutcome::Rebased {
                before_sha,
                after_sha,
                default_sha,
            } => format!(
                "{}..{}_onto_{}",
                short(before_sha),
                short(after_sha),
                short(default_sha),
            ),
            RebaseOutcome::Conflict {
                default_sha,
                stderr_excerpt,
                ..
            } => {
                let excerpt = stderr_excerpt.trim();
                if excerpt.is_empty() {
                    format!("base_sha={}", short(default_sha))
                } else {
                    format!("base_sha={} {}", short(default_sha), excerpt)
                }
            }
            RebaseOutcome::Skipped { reason } => reason.clone(),
        }
    }
}

/// Fetch `base_branch` from origin into `worktree` and return the ref the
/// finish-flow rebase should compare/rebase against: `origin/<base_branch>`
/// when the fetch lands a remote-tracking tip, else the plain `base_branch`
/// name (a repo with no origin — a local-only project — has only the local
/// ref to offer).
///
/// Why fetch first: the hub's local base ref can lag origin — a sibling task
/// may have merged onto `origin/<base_branch>` after this workspace's worktree
/// was cut. Comparing or rebasing against the stale local ref would wrongly
/// report the branch already up-to-date (the incident's `06fe574` case) and
/// skip the rebase. Freshening `origin/<base_branch>` first makes the ancestry
/// check and the rebase reflect what the work will actually merge into.
///
/// Best-effort by design (the finish-flow rebase is advisory): a missing
/// origin, an offline host, or an unknown base all leave the remote-tracking
/// ref absent, and we fall back to the local `base_branch` — exactly the
/// pre-fetch behavior, so a local-only project is never made worse.
pub fn fetch_origin_base_ref(host: &Host, worktree: &Path, base_branch: &str) -> String {
    let wt = worktree.to_string_lossy().into_owned();
    // Best-effort: ignore the fetch's exit status; the rev-parse below is the
    // authority on whether a usable `origin/<base>` tip now exists. Bounded so a
    // wedged network fetch (dead SSH connection) can't freeze the poller thread
    // — a timeout falls through to the local `base_branch` name below.
    let _ = run_git_bounded(
        host,
        [
            "git", "-C", &wt, "fetch", "--quiet", "origin", "--", base_branch,
        ],
    );
    let origin_ref = format!("origin/{base_branch}");
    let resolved = shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt,
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{origin_ref}^{{commit}}"),
        ],
    );
    if matches!(resolved, Ok(ref o) if o.status.success()) {
        origin_ref
    } else {
        base_branch.to_string()
    }
}

/// Rebase `worktree`'s current HEAD onto `default_branch`. An attached HEAD
/// advances its branch; a detached HEAD remains detached at the rebased tip.
///
/// Why this exists: when a prereq task lands on `main` after a workspace has
/// already started its own task, the workspace's branch sits one or more
/// commits behind main by the time the review marker fires. Without this
/// hook the user had to drop into the workspace's worktree and run
/// `git rebase main` themselves before the review checkout would surface a
/// clean diff — exactly the manual rebase + force-push the task title
/// names. Running it here eliminates that step on the happy path, and
/// fails safely (worktree returned to its pre-rebase state) when a
/// conflict means a human has to step in anyway.
///
/// The worktree shares its `.git` with the project's main clone via
/// `git worktree add`, so `default_branch` already reflects whatever the
/// orchestrator merged onto it on the hub — no fetch is needed.
///
/// Contract:
///
/// - Worktree must be clean (anything outside `.claude/` would be lost
///   to a rebase conflict). The workspace is expected to have committed
///   before writing the review marker; a dirty worktree returns
///   [`RebaseOutcome::Skipped`].
/// - On conflict we require `git rebase --abort` to restore the exact original
///   HEAD before returning [`RebaseOutcome::Conflict`]. Otherwise the outcome
///   is `Skipped`, so no caller can consume a partial rebase as a valid tip.
/// - Never panics; every git failure surfaces as `Skipped` or `Conflict`
///   so the caller can log it and continue the review promotion.
pub fn rebase_workspace_branch_onto_default(
    host: &Host,
    worktree: &Path,
    default_branch: &str,
) -> RebaseOutcome {
    let wt_str = worktree.to_string_lossy().into_owned();

    // 1. Bail on a dirty worktree, but ignore shelbi's own footprint:
    //    `.claude/` (deploy: settings.json, the review marker) and `.shelbi/`
    //    (runtime scratch: `.shelbi/messages/` inter-agent mail). Both are
    //    normally gitignored, but a repo that hasn't ignored them yet still
    //    shouldn't have its post-task rebase skipped by our own files — the
    //    real bug this guards against was a rebase reporting
    //    `dirty_worktree(3_entries)` where all 3 were `.shelbi/messages/*`.
    let dirty = match shelbi_ssh::run_capture(
        host,
        ["git", "-C", &wt_str, "status", "--porcelain", "-z"],
    ) {
        Ok(s) => s,
        Err(e) => {
            return RebaseOutcome::Skipped {
                reason: format!("git_status_failed:{e}"),
            };
        }
    };
    let user_dirty = user_dirty_porcelain_lines(&dirty);
    if !user_dirty.is_empty() {
        return RebaseOutcome::Skipped {
            reason: format!("dirty_worktree({}_entries)", user_dirty.len()),
        };
    }

    // 2. Resolve the default branch ref. If the workspace's repo doesn't even
    //    know about `default_branch` (fresh clone never fetched, name
    //    typo'd in project YAML), there's nothing to rebase onto.
    let default_sha = match shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt_str,
            "rev-parse",
            "--verify",
            &format!("{default_branch}^{{commit}}"),
        ],
    ) {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Ok(_) | Err(_) => {
            return RebaseOutcome::Skipped {
                reason: format!("default_branch_{default_branch}_not_found"),
            };
        }
    };

    let before_sha =
        match shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "rev-parse", "HEAD"]) {
            Ok(s) => s.trim().to_string(),
            Err(e) => {
                return RebaseOutcome::Skipped {
                    reason: format!("rev_parse_HEAD_failed:{e}"),
                };
            }
        };

    // 3. Already a descendant? `merge-base --is-ancestor` exits 0 when
    //    `default_branch` is reachable from HEAD — i.e. the workspace's
    //    branch already contains every commit on main. No rewrite needed.
    let ancestor = shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt_str,
            "merge-base",
            "--is-ancestor",
            default_branch,
            "HEAD",
        ],
    );
    if matches!(ancestor, Ok(ref o) if o.status.success()) {
        return RebaseOutcome::AlreadyUpToDate { default_sha };
    }

    // 4. Run the rebase. No autostash (we already proved the worktree is
    //    clean), no `--rebase-merges` (workspaces produce linear branches),
    //    and explicitly no `--update-refs`. The latter prevents a user's
    //    `rebase.updateRefs=true` setting from rewriting sibling task refs;
    //    callers that intentionally advance another durable ref do so with
    //    their own compare-and-swap after the rebase succeeds.
    let out = match shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt_str,
            "rebase",
            "--no-update-refs",
            default_branch,
        ],
    ) {
        Ok(o) => o,
        Err(e) => {
            return RebaseOutcome::Skipped {
                reason: format!("rebase_spawn_failed:{e}"),
            };
        }
    };

    if !out.status.success() {
        // Conflict (or some other rebase-time error). Capture the unmerged
        // paths *before* aborting — `git rebase --abort` rolls the worktree
        // back and forgets them. `--diff-filter=U` lists exactly the files
        // left in a conflicted state.
        let files: Vec<String> = shelbi_ssh::run_capture(
            host,
            [
                "git",
                "-C",
                &wt_str,
                "diff",
                "--name-only",
                "--diff-filter=U",
            ],
        )
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();

        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let combined = format!("{stderr}{stdout}");
        // Split on `\r` too: git's `Rebasing (1/1)` progress shares a line
        // with the message that follows it.
        let lines = || combined.split(['\n', '\r']);
        let excerpt = lines()
            .find(|l| {
                let lc = l.to_ascii_lowercase();
                lc.contains("conflict") || lc.contains("error")
            })
            .map(|l| l.trim().to_string())
            .unwrap_or_else(|| {
                lines()
                    .map(|l| l.trim())
                    .find(|l| !l.is_empty())
                    .unwrap_or("rebase failed")
                    .to_string()
            });

        // Abort must restore the exact pre-rebase commit before we can call
        // this a safely-contained conflict. A detached rebase can leave HEAD
        // on the new base or a partially replayed commit while conflicted;
        // treating a failed abort as an ordinary conflict would let callers
        // mistake that partial result for a usable branch tip.
        let abort = match shelbi_ssh::run(host, ["git", "-C", &wt_str, "rebase", "--abort"]) {
            Ok(abort) => abort,
            Err(e) => {
                return RebaseOutcome::Skipped {
                    reason: format!("rebase_abort_spawn_failed:{e}"),
                }
            }
        };
        if !abort.status.success() {
            let abort_stderr = String::from_utf8_lossy(&abort.stderr);
            let detail = abort_stderr
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("git rebase --abort failed");
            return RebaseOutcome::Skipped {
                reason: format!("rebase_abort_failed:{detail}"),
            };
        }
        let restored_head = match shelbi_ssh::run_capture(
            host,
            ["git", "-C", &wt_str, "rev-parse", "HEAD"],
        ) {
            Ok(sha) => sha.trim().to_string(),
            Err(e) => {
                return RebaseOutcome::Skipped {
                    reason: format!("post_abort_rev_parse_HEAD_failed:{e}"),
                }
            }
        };
        if restored_head != before_sha {
            return RebaseOutcome::Skipped {
                reason: format!(
                    "rebase_abort_restored_wrong_HEAD(expected_{before_sha},found_{restored_head})"
                ),
            };
        }
        // A conflict stops the rebase with unmerged paths in the index. A
        // failure with none (commit signing that can't reach its key, a
        // hook, a missing identity) is not a conflict: calling it one tells
        // every caller the branch needs a human to resolve paths that don't
        // exist. Report git's own reason instead.
        if files.is_empty() {
            return RebaseOutcome::Skipped {
                reason: format!("rebase_failed:{excerpt}"),
            };
        }
        return RebaseOutcome::Conflict {
            default_sha,
            stderr_excerpt: excerpt,
            files,
        };
    }

    let after_sha = shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    RebaseOutcome::Rebased {
        before_sha,
        after_sha,
        default_sha,
    }
}

/// Outcome of [`push_workspace_branch_to_origin`]. Pure data — the caller logs
/// it and decides whether to block the handoff. Only [`PushOutcome::Failed`]
/// blocks; every other variant means `origin/<branch>` now carries the exact
/// local tip that will be handed off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    /// `origin/<branch>` already matched the local tip — nothing to push.
    UpToDate { local_sha: String },
    /// Pushed the local tip to `origin/<branch>`. `forced` is true when the
    /// branch had been rewritten (a rebase or `commit --amend`) so its old
    /// remote tip was not an ancestor of the new tip and the push had to
    /// overwrite it with `--force-with-lease`. `remote_before` is the tip the
    /// push replaced (`None` when the branch was brand new on origin).
    Pushed {
        local_sha: String,
        remote_before: Option<String>,
        forced: bool,
    },
    /// The worktree has no `origin` remote at all — a local-only repo that
    /// never had anything to push. Non-blocking: there is no remote tip to go
    /// stale, so the handoff proceeds (this preserves the pre-existing
    /// behavior for remoteless projects, where the handoff never depended on a
    /// push landing). Distinct from [`PushOutcome::Failed`], which is a
    /// configured origin that couldn't be reached or rejected the push.
    NoRemote,
    /// The push couldn't be performed or was rejected against a configured
    /// origin. `reason` explains why so the events.log row (and the blocked
    /// handoff) are actionable. A `Failed` is treated as *transient* by the
    /// caller — it retries (capped) next tick, because a rejected push is often
    /// a read→push race the next observation resolves.
    Failed { reason: String },
    /// The push would have to overwrite a remote tip that carries commits the
    /// local branch does not contain (not a rebase/amend of the remote work —
    /// foreign commits from another clone). Forcing would clobber them, so we
    /// refuse to force and hand this to a human. Unlike [`PushOutcome::Failed`],
    /// this is *terminal*: the caller must stop retrying (nothing the poller can
    /// do changes the verdict) and surface it, rather than looping. `reason`
    /// names the divergence.
    Blocked { reason: String },
}

impl PushOutcome {
    /// Short status token for the `events.log` `status=` field.
    pub fn status_token(&self) -> &'static str {
        match self {
            PushOutcome::UpToDate { .. } => "up-to-date",
            PushOutcome::Pushed { forced: false, .. } => "pushed",
            PushOutcome::Pushed { forced: true, .. } => "force-pushed",
            PushOutcome::NoRemote => "no-remote",
            PushOutcome::Failed { .. } => "failed",
            PushOutcome::Blocked { .. } => "blocked",
        }
    }

    /// Compact one-line detail for the `events.log` `detail=` field.
    pub fn detail(&self) -> String {
        fn short(sha: &str) -> &str {
            sha.get(..7).unwrap_or(sha)
        }
        match self {
            PushOutcome::UpToDate { local_sha } => format!("local={}", short(local_sha)),
            PushOutcome::Pushed {
                local_sha,
                remote_before,
                forced,
            } => {
                let from = remote_before.as_deref().map(short).unwrap_or("(new)");
                let verb = if *forced { "forced" } else { "ff" };
                format!("{verb}_{from}..{}", short(local_sha))
            }
            PushOutcome::NoRemote => "no_origin_remote".to_string(),
            PushOutcome::Failed { reason } => reason.clone(),
            PushOutcome::Blocked { reason } => reason.clone(),
        }
    }

    /// True when the handoff may proceed: either the remote now carries the
    /// local tip, or there is no remote to strand it on. Both
    /// [`PushOutcome::Failed`] and [`PushOutcome::Blocked`] return false.
    pub fn handed_off_local_tip(&self) -> bool {
        !matches!(self, PushOutcome::Failed { .. } | PushOutcome::Blocked { .. })
    }

    /// The commit `origin/<branch>` now carries as a result of this outcome, for
    /// the caller to record as Shelbi's pushed tip (see
    /// [`workspace_pushed_tip_marker`]). `Some` for [`PushOutcome::Pushed`] (we
    /// pushed it) and [`PushOutcome::UpToDate`] (origin already matched it);
    /// `None` for [`PushOutcome::NoRemote`] (no origin) and the non-handed-off
    /// [`PushOutcome::Failed`] / [`PushOutcome::Blocked`] (origin unchanged).
    pub fn handed_off_sha(&self) -> Option<&str> {
        match self {
            PushOutcome::UpToDate { local_sha } => Some(local_sha),
            PushOutcome::Pushed { local_sha, .. } => Some(local_sha),
            PushOutcome::NoRemote | PushOutcome::Failed { .. } | PushOutcome::Blocked { .. } => None,
        }
    }

    /// True for the *terminal* [`PushOutcome::Blocked`] — the push can never
    /// succeed by retrying (the remote carries foreign commits), so the caller
    /// must stop retrying and surface it for a human, rather than looping.
    pub fn is_blocked(&self) -> bool {
        matches!(self, PushOutcome::Blocked { .. })
    }
}

/// Wall-clock ceiling on a single git invocation the poller's ready-handoff
/// drives directly (the pre-handoff `push`, its `ls-remote` tip read, and the
/// rebase's `git fetch`). These reach the network — a `git push` spawns
/// `ssh git@github.com git-receive-pack` — and a dead SSH connection can leave
/// that child parked for many minutes with no output. The poller runs one
/// workspace per thread, so an unbounded hang freezes that workspace's whole
/// poll loop (the six-minute freeze this guards against). 120s is far above any
/// healthy push/fetch yet bounds the wedge; a timeout surfaces as a failed step
/// that leaves the ready marker in place to retry next tick.
const POLLER_GIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// Run a git command on `host` under the [`POLLER_GIT_DEADLINE`] wall-clock
/// bound. A timeout comes back as `ErrorKind::TimedOut`, which the ready-handoff
/// push/fetch callers already map to a failed step.
fn run_git_bounded<I, S>(host: &Host, argv: I) -> std::io::Result<std::process::Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    shelbi_ssh::run_with_deadline(host, argv, POLLER_GIT_DEADLINE)
}

/// Read the local tip of `refs/heads/<branch>` in `worktree`, or `None` when
/// the branch is missing or git can't be read. Used by the poller to key the
/// handoff-push retry ledger on the exact commit being pushed, so a new tip
/// (the worker committed a fix) resets the retry budget instead of staying
/// stuck on a prior tip's give-up verdict.
pub fn local_branch_tip(host: &Host, worktree: &Path, branch: &str) -> Option<String> {
    let wt = worktree.to_string_lossy().into_owned();
    let out = shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt,
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// Read the exact tip `origin/<branch>` currently points at, querying the
/// remote itself (`git ls-remote`) rather than the possibly-stale local
/// remote-tracking ref. `Ok(None)` when origin has no such branch yet (never
/// pushed, or a local-only repo). `Err(reason)` when the query itself failed.
fn origin_branch_tip(host: &Host, wt: &str, branch: &str) -> std::result::Result<Option<String>, String> {
    let out = run_git_bounded(
        host,
        ["git", "-C", wt, "ls-remote", "--heads", "origin", branch],
    )
    .map_err(|e| format!("ls_remote_spawn_failed:{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git ls-remote failed");
        return Err(format!("ls_remote_failed:{first}"));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Each row is `<sha>\trefs/heads/<branch>`. A branch name is a glob to
    // ls-remote, so filter to the exact ref before trusting the first row.
    for line in stdout.lines() {
        let mut cols = line.split_whitespace();
        let (Some(sha), Some(name)) = (cols.next(), cols.next()) else {
            continue;
        };
        if name == format!("refs/heads/{branch}") {
            return Ok(Some(sha.to_string()));
        }
    }
    Ok(None)
}

/// Push `worktree`'s local `branch` tip to `origin` so a handoff hands off the
/// reconciled commit — never the stale remote tip.
///
/// Why this exists: a developer re-dispatched to rework a task may rebase and
/// `commit --amend` in its worktree. That rewrites the branch so its local tip
/// is *not* a fast-forward of the pre-rework remote tip. A plain
/// `git push` (what the `push_branch` action does) is then rejected as a
/// non-fast-forward, and the branch is silently left on origin at the stale
/// pre-rework commit — the exact bug this guards against, where a review and PR
/// were opened against work that had already been reworked away locally.
///
/// Behaviour:
///
/// `pushed_by_shelbi` answers whether a remote tip is a commit Shelbi recorded
/// as its own last push for this branch (the caller checks the
/// [`workspace_pushed_tip_marker`] it rewrites on a successful push, then the
/// hub-wide push history in `events.log`). It is the **provenance** gate on a
/// force: the only remote tip Shelbi may overwrite is one it put there itself,
/// which the worker has since rewritten. It is only consulted when a force is
/// actually needed, so an expensive fallback lookup costs nothing on the
/// ordinary fast-forward path.
///
/// - Local tip already on origin → [`PushOutcome::UpToDate`], no push.
/// - Remote tip is an ancestor of the local tip (ordinary progress) or the
///   branch is new on origin → fast-forward `git push`.
/// - Remote tip is *not* an ancestor (rebase/amend/squash rewrote the branch),
///   **and** `pushed_by_shelbi` vouches for the live remote tip (it is Shelbi's own
///   earlier push, now reworked) →
///   `git push --force-with-lease=<branch>:<freshly-read-remote-tip>` on the
///   **first** attempt. This covers the common bounce-and-rework case where a
///   worker folds a review fix into its existing commit — even one that *edits*
///   an existing line, or that also rebased onto a moved base — and re-pushes:
///   the amended commit's patch and tree differ from the pushed one, but the
///   remote still carries only Shelbi's own commit, so forcing over it loses
///   nothing foreign. Leasing against the live tip just read means the lease
///   matches immediately on a quiescent remote, so the force lands at once
///   instead of looping. The provenance check — not the lease — is what makes
///   the force safe against a foreign push; the lease only guards the tiny
///   read→push window (if origin changes in it, the lease aborts → `Failed`,
///   retried next tick).
/// - Remote tip is *not* an ancestor and `pushed_by_shelbi` rejects it (foreign
///   work from another clone, or a tip Shelbi never recorded pushing) →
///   [`PushOutcome::Blocked`]; we refuse to force (forcing could clobber it) and
///   the caller surfaces it for a human once, then re-attempts quietly so an
///   out-of-band fix completes.
/// - Any transient failure (rejected push, lease race, git error) →
///   [`PushOutcome::Failed`]; the caller must NOT hand the task off on the
///   stale remote tip, and retries it (capped) next tick.
///
/// History: this used to lease against the stale local remote-tracking ref
/// (`refs/remotes/origin/<branch>`), which the handoff loop never refreshes for
/// the task branch (its rebase step fetches only the *base* branch). When that
/// ref didn't match the live remote tip, the force was rejected as `stale info`
/// every tick and the handoff looped for over an hour until some unrelated fetch
/// happened to refresh the ref. Leasing against the freshly-read live tip and
/// guarding safety with the explicit containment check above removes that loop.
///
/// Pushes the durable branch ref (`refs/heads/<branch>`), not `HEAD` — a prior
/// step may have detached the worktree's HEAD, but the branch ref is what the
/// review checkout and PR read.
pub fn push_workspace_branch_to_origin(
    host: &Host,
    worktree: &Path,
    branch: &str,
    pushed_by_shelbi: &dyn Fn(&str) -> bool,
) -> PushOutcome {
    let wt = worktree.to_string_lossy().into_owned();

    // A repo with no `origin` remote is local-only — there's no remote tip to
    // go stale, so nothing to push. Distinguish this from a reachable origin
    // that rejects the push (which must block the handoff).
    match shelbi_ssh::run(host, ["git", "-C", &wt, "remote", "get-url", "origin"]) {
        Ok(o) if o.status.success() => {}
        Ok(_) => return PushOutcome::NoRemote,
        Err(e) => {
            return PushOutcome::Failed {
                reason: format!("remote_get_url_failed:{e}"),
            };
        }
    }

    let local_sha = match shelbi_ssh::run(
        host,
        [
            "git",
            "-C",
            &wt,
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    ) {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Ok(_) => {
            return PushOutcome::Failed {
                reason: format!("local_branch_{branch}_not_found"),
            };
        }
        Err(e) => {
            return PushOutcome::Failed {
                reason: format!("rev_parse_local_failed:{e}"),
            };
        }
    };

    let remote_sha = match origin_branch_tip(host, &wt, branch) {
        Ok(v) => v,
        Err(reason) => return PushOutcome::Failed { reason },
    };

    if remote_sha.as_deref() == Some(local_sha.as_str()) {
        return PushOutcome::UpToDate { local_sha };
    }

    // Force only when the remote tip exists and is not an ancestor of the local
    // tip — i.e. the branch was rewritten. A new branch or an ordinary
    // fast-forward pushes without force.
    let forced = match &remote_sha {
        None => false,
        Some(remote) => {
            let is_ancestor = shelbi_ssh::run(
                host,
                [
                    "git",
                    "-C",
                    &wt,
                    "merge-base",
                    "--is-ancestor",
                    remote,
                    &local_sha,
                ],
            );
            !matches!(is_ancestor, Ok(ref o) if o.status.success())
        }
    };

    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let mut argv: Vec<String> = vec!["git".into(), "-C".into(), wt.clone(), "push".into()];
    if forced {
        // The remote tip was rewritten out from under us. Only overwrite it if
        // it is *Shelbi's own earlier push* for this branch (vouched for by
        // `pushed_by_shelbi`) that the worker has since reworked — then forcing
        // over it loses nothing foreign, because the only commit there is ours.
        // Any other remote tip is foreign work from another clone (or a tip we
        // never recorded pushing): refuse to force and let the caller surface it
        // to a human. This provenance check — not the lease — is the real safety
        // guard against clobbering a concurrent push.
        let remote = remote_sha.as_deref().unwrap_or_default();
        if !pushed_by_shelbi(remote) {
            return PushOutcome::Blocked {
                reason: format!(
                    "remote_has_unrebased_commits:origin_tip_{}_not_pushed_by_shelbi",
                    remote.get(..7).unwrap_or(remote),
                ),
            };
        }
        // Lease against the freshly-read live remote tip (`origin_branch_tip`
        // above). On a quiescent remote it matches on the first attempt, so the
        // force lands immediately rather than looping on `stale info` the way a
        // stale remote-tracking-ref lease did (see the function doc's History).
        // The lease still guards the tiny read→push window: if origin advances
        // between that read and this push, the live tip no longer equals the
        // lease and git aborts the force (→ `Failed`, retried next tick) instead
        // of clobbering the unseen commit.
        argv.push(format!("--force-with-lease={branch}:{remote}"));
    }
    argv.push("origin".into());
    argv.push(refspec);

    match run_git_bounded(host, &argv) {
        Ok(o) if o.status.success() => PushOutcome::Pushed {
            local_sha,
            remote_before: remote_sha,
            forced,
        },
        Ok(o) => {
            // Surface the informative line — the `! [rejected]` / `error:` /
            // `stale info` line git prints — not the `To <remote>` header that
            // leads its push output.
            let stderr = String::from_utf8_lossy(&o.stderr);
            let reason = stderr
                .lines()
                .map(str::trim)
                .find(|l| {
                    let lc = l.to_ascii_lowercase();
                    lc.contains("rejected")
                        || lc.contains("error")
                        || lc.contains("stale info")
                        || lc.starts_with('!')
                })
                .or_else(|| stderr.lines().map(str::trim).find(|l| !l.is_empty()))
                .unwrap_or("git push failed");
            PushOutcome::Failed {
                reason: format!("push_rejected:{reason}"),
            }
        }
        Err(e) => PushOutcome::Failed {
            reason: format!("push_spawn_failed:{e}"),
        },
    }
}

/// Verdict of the pre-handoff worktree verification (see
/// [`verify_worktree_ready_for_handoff`]). [`Ready`](Self::Ready) permits the
/// handoff; the other two block it with a reason the poller records on
/// `events.log` and relays into the worker's pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffReadiness {
    /// The worktree is clean (no user-authored changes) and the branch carries
    /// real commits to hand off — or the work already landed on base and there
    /// is legitimately nothing to push. The handoff may proceed.
    Ready,
    /// The worktree has `files` uncommitted *user-authored* changes (shelbi's
    /// own `.claude/` / `.shelbi/` footprint already excluded). Handing off now
    /// would push a tip that doesn't contain that work and then reset the
    /// worktree on the next dispatch — losing it. Block.
    UncommittedChanges { files: usize },
    /// The branch has zero commits ahead of its base and is *not* already merged
    /// (its tip equals base — an empty branch). Handing off would open a no-op
    /// PR / empty push; on a PR workflow it loops on the `open_pr` failure.
    /// Block.
    NoCommitsAhead,
}

impl HandoffReadiness {
    /// True only for [`Ready`](Self::Ready) — the handoff may proceed.
    pub fn is_ready(&self) -> bool {
        matches!(self, HandoffReadiness::Ready)
    }

    /// Short, stable `reason=` token for the refusal event / worker message,
    /// or `None` for [`Ready`](Self::Ready).
    pub fn refusal_reason(&self) -> Option<&'static str> {
        match self {
            HandoffReadiness::Ready => None,
            HandoffReadiness::UncommittedChanges { .. } => Some("uncommitted-changes"),
            HandoffReadiness::NoCommitsAhead => Some("no-commits-ahead"),
        }
    }
}

/// Count the commits in a `git rev-list --count <range>` on `host`, or `None`
/// when the range can't be resolved (a missing `base_ref`/branch, or a
/// transport failure) — callers treat an inconclusive count as "don't block".
fn rev_list_count(host: &Host, wt: &str, range: &str) -> Option<usize> {
    let out = run_git_bounded(host, ["git", "-C", wt, "rev-list", "--count", range]).ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// True only when `branch` is positively confirmed to carry no commits over
/// `base_ref`. An unresolvable range answers `false`, so a caller deciding to
/// skip the push never skips it on a transport hiccup.
pub fn branch_has_no_commits_ahead(
    host: &Host,
    worktree: &Path,
    branch: &str,
    base_ref: &str,
) -> bool {
    let wt = worktree.to_string_lossy();
    rev_list_count(host, &wt, &format!("{base_ref}..refs/heads/{branch}")) == Some(0)
}

/// What a worktree changed that a `produces: result` handoff must not carry:
/// user-authored uncommitted files (Shelbi's `.claude/` and `.shelbi/`
/// footprint excluded, so the result itself never counts) and commits on
/// `branch` over `base_ref`, or with no branch (a `produces: result` issue's
/// detached checkout) on `HEAD`. `None` when it changed neither, or when git
/// couldn't say (an inconclusive read never refuses a handoff).
pub fn result_handoff_changes(
    host: &Host,
    worktree: &Path,
    branch: Option<&str>,
    base_ref: &str,
) -> Option<ResultHandoffChanges> {
    let wt = worktree.to_string_lossy().into_owned();
    let files = run_git_bounded(host, ["git", "-C", &wt, "status", "--porcelain", "-z"])
        .ok()
        .filter(|out| out.status.success())
        .map(|out| user_dirty_porcelain_lines(&String::from_utf8_lossy(&out.stdout)).len())
        .unwrap_or(0);
    let tip = branch.map_or_else(|| "HEAD".to_string(), |b| format!("refs/heads/{b}"));
    let commits = rev_list_count(host, &wt, &format!("{base_ref}..{tip}")).unwrap_or(0);
    (files > 0 || commits > 0).then_some(ResultHandoffChanges { files, commits })
}

/// See [`result_handoff_changes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultHandoffChanges {
    /// Uncommitted user-authored files.
    pub files: usize,
    /// Commits on the branch over its base.
    pub commits: usize,
}

/// Verify a workspace's worktree is safe to hand off *before* the poller pushes
/// its branch and runs the handoff edge's `open_pr` / `merge` actions.
///
/// The ready marker is a one-way "I'm done" signal the poller never validates:
/// a worker that writes it with uncommitted work, or on a branch equal to its
/// base, used to get an empty push, a no-op PR, and a review card with an empty
/// diff — and its uncommitted work then stranded in a worktree the next
/// dispatch resets. (On a PR workflow the empty-branch case loops on the
/// `open_pr` failure every tick.) This gate catches both before any of that
/// runs:
///
/// 1. **Uncommitted user work** — `git status --porcelain -z` filtered through
///    [`user_dirty_porcelain_lines`], so shelbi's own `.claude/` deploy files
///    (the ready marker included) and `.shelbi/` runtime scratch never count.
///    Any surviving record → [`HandoffReadiness::UncommittedChanges`].
/// 2. **No commits ahead of base** — `git rev-list --count <base_ref>..<branch>`.
///    Zero means the branch has nothing unique over base. An empty branch (tip
///    *equal to* base — the no-op-PR bug) is refused
///    ([`HandoffReadiness::NoCommitsAhead`]); but work that already landed on
///    base (base has moved strictly *ahead* of the branch tip) legitimately has
///    nothing to push, so it is allowed through rather than wrongly blocked.
///
/// `base_ref` should be the ref the branch merges into, freshened from origin
/// first (see [`fetch_origin_base_ref`]), so the ancestry/count reflects what
/// the work will actually merge into rather than a stale local ref. An
/// inconclusive git read (status read failed, range unresolvable) degrades to
/// [`Ready`](HandoffReadiness::Ready): this gate only ever *adds* a refusal on a
/// condition it can positively confirm; it never wedges a handoff on a transport
/// hiccup (the downstream push gate still guards the remote tip).
pub fn verify_worktree_ready_for_handoff(
    host: &Host,
    worktree: &Path,
    branch: &str,
    base_ref: &str,
) -> HandoffReadiness {
    let wt = worktree.to_string_lossy().into_owned();

    // 1. Uncommitted user work. A failed/again-unreadable status read is NOT
    //    treated as dirty — we only refuse on a condition we can positively see.
    if let Ok(out) = run_git_bounded(host, ["git", "-C", &wt, "status", "--porcelain", "-z"]) {
        if out.status.success() {
            let dirty = String::from_utf8_lossy(&out.stdout);
            let files = user_dirty_porcelain_lines(&dirty).len();
            if files > 0 {
                return HandoffReadiness::UncommittedChanges { files };
            }
        }
    }

    // 2. Commits ahead of base. `<base_ref>..refs/heads/<branch>` counts commits
    //    reachable from the branch tip but not from base.
    let branch_ref = format!("refs/heads/{branch}");
    let ahead = match rev_list_count(host, &wt, &format!("{base_ref}..{branch_ref}")) {
        Some(n) => n,
        // Range unresolvable (base_ref or branch missing locally, transport
        // blip): inconclusive, so don't block — the push gate still runs.
        None => return HandoffReadiness::Ready,
    };
    if ahead > 0 {
        return HandoffReadiness::Ready;
    }

    // Zero ahead. Distinguish an empty branch (tip == base: refuse) from work
    // already integrated into base (base strictly ahead of the branch tip:
    // nothing to push, but a legitimate end state — allow). The latter shows
    // the branch *behind* base with no unique commits of its own.
    let behind = rev_list_count(host, &wt, &format!("{branch_ref}..{base_ref}")).unwrap_or(0);
    if behind > 0 {
        HandoffReadiness::Ready
    } else {
        HandoffReadiness::NoCommitsAhead
    }
}

/// Push a one-line `directive` message onto the assigned worker's durable
/// message log (`<worktree>/.shelbi/messages/<task-id>.log`) — the same
/// restart-safe, file-based channel `shelbi message` writes and the worker's
/// Stop hook injects into its context. Used by the poller to tell a
/// worker *why* its ready handoff was refused (uncommitted changes / empty
/// branch) so the fix is actionable in the pane, not only on `events.log`.
///
/// Mirrors `shelbi message`'s on-disk record exactly (single-line JSON:
/// `msg_id`, `ts`, `kind`, `body`) so the worker's existing drain parses it
/// identically, and audits the push on the shared events stream via
/// [`shelbi_state::append_message_event`]. It intentionally skips the daemon
/// ack-timer notify — this is a best-effort nudge, not a tracked request.
///
/// Best-effort and non-blocking by contract: the refusal is already on
/// `events.log`, so a failed append (missing worktree, SSH blip) only costs the
/// in-pane nudge. Returns the generated `msg_id` on success, `None` on failure.
pub fn push_worker_directive(
    host: &Host,
    worktree: &Path,
    task_id: &str,
    body: &str,
) -> Option<String> {
    let msg_id = format!(
        "m-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        std::process::id()
    );
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    // serde_json escapes any newline/quote in `body`, so the whole record is a
    // single line — the precondition for POSIX O_APPEND line atomicity.
    let mut line = serde_json::to_string(&serde_json::json!({
        "msg_id": msg_id,
        "ts": ts,
        "kind": "directive",
        "body": body,
    }))
    .ok()?;
    line.push('\n');

    let messages_dir = worktree.join(".shelbi").join("messages");
    let log_path = messages_dir.join(format!("{task_id}.log"));
    append_message_log_line(host, &messages_dir, &log_path, &line).ok()?;

    // Audit on the shared events stream (best-effort). Unlike `shelbi message`,
    // we don't arm the daemon ack timer — the orchestrator already sees the
    // `handoff ... status=refused` line; this is just an in-pane nudge.
    let _ = shelbi_state::append_message_event(&msg_id, task_id);
    Some(msg_id)
}

/// Append one already-newline-terminated message-log `line` to `log_path` on
/// `host`, creating `dir` first. Local: `O_APPEND` single write. Remote:
/// `mkdir -p && cat >>` over SSH with the body fed on stdin. Both rely on POSIX
/// `O_APPEND` atomicity for lines ≤ PIPE_BUF (mirrors `shelbi message`'s
/// appender). Kept private — the public entry point is [`push_worker_directive`].
fn append_message_log_line(
    host: &Host,
    dir: &Path,
    log_path: &Path,
    line: &str,
) -> std::io::Result<()> {
    if host.is_local() {
        use std::io::Write;
        std::fs::create_dir_all(dir)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;
        return f.write_all(line.as_bytes());
    }
    let esc = shelbi_core::shell_escape;
    let script = format!(
        "mkdir -p {} && cat >> {}",
        esc(&dir.to_string_lossy()),
        esc(&log_path.to_string_lossy()),
    );
    shelbi_ssh::run_with_stdin(host, ["sh", "-c", &script], line.as_bytes())
        .map(|_| ())
        .map_err(|e| std::io::Error::other(e.to_string()))
}

#[cfg(test)]
thread_local! {
    /// Stands in for the probe in a test, which has no relay to lose.
    static TEST_PANE_LIVENESS: std::cell::RefCell<Option<Liveness>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_pane_liveness(liveness: Option<Liveness>) {
    TEST_PANE_LIVENESS.with(|c| *c.borrow_mut() = liveness);
}

/// Classify an [`enumerate_slots`](SessionBackend::enumerate_slots) answer for
/// the slot named `want`. `Ok(None)` and `Err` both mean the machine could not
/// be asked, which is not the same as it having no such session.
fn slot_liveness(
    slots: std::io::Result<Option<Vec<crate::session_backend::SlotInfo>>>,
    want: &str,
) -> Liveness {
    match slots {
        Ok(Some(slots)) if slots.iter().any(|w| w.name == want) => Liveness::Alive,
        Ok(Some(_)) => Liveness::Dead,
        Ok(None) => Liveness::Unreachable {
            reason: format!("could not reach the machine to check session `{want}`"),
        },
        Err(e) => Liveness::Unreachable {
            reason: format!("checking session `{want}`: {e}"),
        },
    }
}

/// Probe the workspace's agent session: enumerate the live slots under its
/// session and match its role name.
pub fn workspace_pane_liveness(host: &Host, target: &SessionTarget) -> Liveness {
    #[cfg(test)]
    if let Some(liveness) = TEST_PANE_LIVENESS.with(|c| c.borrow().clone()) {
        return liveness;
    }
    slot_liveness(
        backend().enumerate_slots(host, &SessionTarget::session(target.session_name()), None),
        target.slot_role().unwrap_or(""),
    )
}

/// Does the workspace have a live agent session right now? `Err` when the
/// machine could not be asked, so a caller's own policy for uncertainty applies
/// rather than an unreachable machine reading as a dead session.
pub fn workspace_pane_alive(host: &Host, target: &SessionTarget) -> Result<bool> {
    workspace_pane_liveness(host, target).into_exists()
}

/// Does this workspace slot have a live allocation right now? Probes the
/// session the slot maps to.
pub fn workspace_slot_alive(host: &Host, target: &SessionTarget) -> Result<bool> {
    backend().probe(host, target, None).into_exists()
}

/// Open a plain interactive login shell "in" an idle workspace as its session,
/// marked as a user shell (see [`USER_SHELL_OPTION`]) so dispatch skips the slot
/// while the user is in it. A no-op when a session is already live. The session
/// starts in the worktree (falling back to the machine's `work_dir` when the
/// worktree is detached/pruned, as after handoff). Deliberately NOT a managed
/// agent session: exiting the shell closes the slot and supervision never
/// relaunches it (a task-less slot has nothing to resume).
pub fn open_user_shell(project: &Project, workspace: &WorkspaceSpec) -> Result<()> {
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
    let host = machine.host();
    let target = workspace_target(project, workspace)?;
    if backend().probe(&host, &target, None).is_alive() {
        // Already up (a managed agent or an earlier shell) — nothing to open.
        return Ok(());
    }
    let worktree = workspace_worktree(machine, workspace);
    if host.is_ssh() {
        // Remote: the shell *is* the workspace session; land it in the worktree,
        // falling back to the machine work_dir (evaluated on the remote host).
        let launch = crate::workspace_session::remote_user_shell_script(&worktree, &machine.work_dir);
        backend().spawn(&host, &target, Some(&launch))?;
    } else {
        let cwd = if worktree.is_dir() {
            worktree
        } else {
            machine.work_dir.clone()
        };
        let (cols, rows) = crate::session_process_backend::SessionProcessBackend::default_size();
        let spec = shelbi_session::SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: crate::session_process_backend::session_name(&target),
            cwd,
            cols,
            rows,
            task: None,
            raw_output_log: false,
            child_argv: crate::local_user_shell_argv(),
        };
        backend().spawn_detached(spec)?;
    }
    // Best-effort: mark the slot user-occupied so dispatch skips it while open.
    if let Err(e) = mark_user_shell(&host, &target) {
        tracing::warn!(workspace = %workspace.name, error = %e, "marking workspace as user shell");
    }
    Ok(())
}

/// Session metadata key marking a workspace slot as a plain user shell opened
/// from the sidebar (`shelbi open` on an idle workspace) rather than a
/// shelbi-managed agent. The mark is scoped to the slot's session, so it dies
/// with the slot and needs no cleanup path. Dispatch reads it to refuse
/// clobbering the user's shell; `shelbi workspace list` reads it to render the
/// slot as user-occupied instead of an orphaned session.
pub const USER_SHELL_OPTION: &str = "@shelbi-user-shell";

/// Stamp the workspace's live slot as a user shell (see [`USER_SHELL_OPTION`]).
/// Called right after the shell session is created by the open-idle-workspace
/// path.
pub fn mark_user_shell(host: &Host, target: &SessionTarget) -> Result<()> {
    backend().set_metadata(host, target, USER_SHELL_OPTION, "1")
}

/// Is this workspace slot occupied by a user shell — a live slot carrying
/// the [`USER_SHELL_OPTION`] mark? `false` for a dead slot, a live agent
/// session, or an orphaned session (only the sidebar's open-idle-shell path
/// sets the mark). Dispatch uses this to skip the workspace while the
/// user is in it; the shell exiting tears the slot (and the mark) down,
/// returning the workspace to dispatchable.
pub fn workspace_user_shell_open(host: &Host, target: &SessionTarget) -> Result<bool> {
    if !workspace_slot_alive(host, target)? {
        return Ok(false);
    }
    Ok(backend()
        .get_metadata(host, target, USER_SHELL_OPTION, None)?
        .as_deref()
        == Some("1"))
}

/// Session metadata key stamping when a workspace slot's current agent was
/// launched, as unix epoch seconds. Scoped to the slot's session like
/// [`USER_SHELL_OPTION`], so it dies with the slot and needs no cleanup path.
/// The poller's orphan reaper reads it to tell a freshly-launched slot — whose
/// dispatch may still be settling, or racing a stale board snapshot — from a
/// genuinely long-orphaned one, and holds a launch-age grace over the former.
pub const LAUNCH_EPOCH_OPTION: &str = "@shelbi-launch-epoch";

/// Stamp [`LAUNCH_EPOCH_OPTION`] with the current time onto a workspace's live
/// slot. Called right after the agent is (re)created on the dispatch path
/// ([`deploy_and_spawn`]). Best-effort at the call site: a stamp failure only
/// costs the reaper its launch-age grace for this slot, never the launch.
pub fn stamp_launch_epoch(host: &Host, target: &SessionTarget) -> Result<()> {
    let now = chrono::Utc::now().timestamp().to_string();
    backend().set_metadata(host, target, LAUNCH_EPOCH_OPTION, &now)
}

/// How long ago this workspace slot's current agent was launched, per its
/// [`LAUNCH_EPOCH_OPTION`] stamp, or `None` when the slot carries no readable
/// stamp — never dispatched through the stamping path, materialized by an older
/// shelbi, or the option couldn't be read. A clock that has since gone backwards
/// clamps to zero rather than underflowing.
pub fn workspace_launch_age(host: &Host, target: &SessionTarget) -> Option<std::time::Duration> {
    let value = backend()
        .get_metadata(host, target, LAUNCH_EPOCH_OPTION, None)
        .ok()
        .flatten()?;
    let epoch: i64 = value.trim().parse().ok()?;
    let now = chrono::Utc::now().timestamp();
    Some(std::time::Duration::from_secs((now - epoch).max(0) as u64))
}

/// Default wall-clock ceiling for the launch phase of a dispatch (`shelbi issue
/// start`: worktree sync, SSH probes, pane creation, and the readiness/submit
/// wait). Generous enough to cover a cold `git fetch` on a fresh cut plus the
/// internal readiness probes on a healthy-but-slow machine, while still bounding
/// the pathological "blocked forever" case that produced the phantom
/// in_progress. Shared by the CLI's launch wait and the poller's orphan-reaper
/// launch-age grace so the two agree on how long a launch is allowed to settle.
pub const DEFAULT_LAUNCH_TIMEOUT_MS: u64 = 180_000;

/// The launch-phase deadline, env-overridable via `SHELBI_LAUNCH_TIMEOUT_MS`
/// (milliseconds) and clamped to a sane range so a fat-fingered override can't
/// re-introduce an effectively-unbounded wait or starve a legitimately slow cold
/// start. Mirrors the `SHELBI_PROBE_TIMEOUT_MS` knob on the slot probe.
pub fn launch_timeout() -> std::time::Duration {
    let ms = std::env::var("SHELBI_LAUNCH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_LAUNCH_TIMEOUT_MS)
        .clamp(10_000, 1_800_000);
    std::time::Duration::from_millis(ms)
}

/// Result of a *bounded* workspace-slot probe — the variant of
/// [`workspace_slot_alive`] + [`workspace_user_shell_open`] used by
/// `shelbi workspace list` / `status --full`, where a machine that wedges
/// mid-handshake (e.g. Tailscale SSH parked on its web-auth prompt) must
/// degrade to an `unreachable` row instead of hanging the whole command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotProbe {
    /// The machine answered: no live tmux allocation for this slot.
    Dead,
    /// The machine answered: the slot has a live tmux allocation.
    Alive {
        /// The slot carries the [`USER_SHELL_OPTION`] mark.
        user_shell: bool,
    },
    /// The machine could not be asked — probe timed out or the transport
    /// failed. `reason` is a one-line human-readable cause for the row.
    Unreachable { reason: String },
}

/// Default wall-clock budget for one bounded slot probe. `ConnectTimeout=5`
/// already bounds a dead host, so this only has to catch the post-connect
/// wedges (interactive auth interception); 5s keeps `workspace list` well
/// under ~10s even with an extra machine, since unreachability is cached
/// per machine by the caller.
const DEFAULT_PROBE_TIMEOUT_MS: u64 = 5_000;

/// The probe deadline, env-overridable via `SHELBI_PROBE_TIMEOUT_MS`
/// (clamped 500..=60_000) so a chronically slow link can be given a longer
/// leash without a rebuild.
pub fn probe_deadline() -> std::time::Duration {
    let ms = std::env::var("SHELBI_PROBE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_PROBE_TIMEOUT_MS)
        .clamp(500, 60_000);
    std::time::Duration::from_millis(ms)
}

/// Probe the workspace slot with a wall-clock deadline on every remote
/// command, classifying failures instead of propagating them: the caller
/// renders a table row per outcome and must never wedge or abort the whole
/// listing because one machine is down.
pub fn probe_workspace_slot(
    host: &Host,
    target: &SessionTarget,
    deadline: std::time::Duration,
) -> SlotProbe {
    // The three-state slot probe lives on the backend (a transport failure
    // reads Unreachable, never Dead). Map its verdict to a table row.
    match backend().probe(host, target, Some(deadline)) {
        Liveness::Unreachable { reason } => SlotProbe::Unreachable { reason },
        Liveness::Dead => SlotProbe::Dead,
        Liveness::Alive => {
            // Best-effort mark probe, same degradation as the unbounded path:
            // an unreadable option reads as "not a user shell", never an error.
            // The machine just answered the liveness probe, so a timeout here is
            // a blip, not the auth wedge — degrading beats flapping to
            // unreachable.
            let user_shell = backend()
                .get_metadata(host, target, USER_SHELL_OPTION, Some(deadline))
                .map(|v| v.as_deref() == Some("1"))
                .unwrap_or(false);
            SlotProbe::Alive { user_shell }
        }
    }
}

/// How long [`stop_review_server`] waits after SIGTERM for the review server's
/// process group to exit on its own before escalating to SIGKILL. A dev server
/// (next / vite / contentlayer) shuts down well within this; the KILL is the
/// backstop for one that ignores TERM.
#[cfg(unix)]
const REVIEW_SERVER_TERM_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Stop the review dev server tracked for `workspace`, if the
/// `shelbi __review-serve` wrapper recorded one, and clear the record.
///
/// Reads the persisted process-group id (hub-side, so it survives a hub /
/// daemon restart between launch and teardown — satisfying the restart case),
/// SIGTERMs the whole group, waits briefly for a graceful exit, then SIGKILLs
/// any survivor. Because the server was `setsid`'d into its own session, the
/// one group signal reaps the server AND every grandchild in a single stroke
/// instead of leaving them orphaned to launchd.
///
/// It only ever signals a pgid our own wrapper wrote — never "whatever holds
/// the port" — so a server the user started by hand is never touched. A
/// `kill(-pgid, 0)` liveness probe guards against a recycled pid whose group is
/// already gone, the `> 1` floor in [`shelbi_state::read_review_serve_pgid`]
/// makes it impossible to target init / every process, and
/// [`terminate_process_group`] additionally refuses our *own* process group so a
/// pid-recycled record that collides with it (e.g. under `shelbi zen probe`,
/// where the whole `cargo test --workspace` suite shares one group) can never
/// turn teardown into a SIGTERM of the caller. A missing record is a no-op,
/// which is why this is safe on every `kill_workspace_pane` (dev slots and
/// remote review slots simply have no record). Best-effort throughout: a read
/// error degrades to the pre-fix behavior rather than blocking teardown.
pub(crate) fn stop_review_server(project: &str, workspace: &str) {
    let (pgid, start_time) = match shelbi_state::read_review_serve_record(project, workspace) {
        Ok(Some(rec)) => rec,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(workspace, error = %e, "reading review-serve pgid record");
            return;
        }
    };
    if terminate_process_group(pgid, start_time) {
        tracing::info!(workspace, pgid, "reaped review dev server process group");
    }
    let _ = shelbi_state::clear_review_serve_pgid(project, workspace);
}

/// May we `kill(-pgid, …)` `pgid` from a process whose own group is `own_pgid`?
///
/// Refuses two classes of target, both of which would signal far more than the
/// review server this is meant to reap:
///
/// * `pgid <= 1` — `kill(-0, …)` addresses the caller's own group and
///   `kill(-1, …)` every process the caller may signal.
/// * `pgid == own_pgid` — our own process group. This is the guard that keeps
///   `shelbi zen probe` safe: the probe runs `cargo test --workspace` through
///   [`shelbi_ssh::run_with_deadline`], which puts the whole suite in one
///   process group, so every test binary shares that group. A stale or
///   pid-recycled review-serve pgid record that happens to name it would
///   otherwise make `terminate_process_group` SIGTERM the entire test run
///   mid-flight (observed as the orchestrator lib binary dying with signal 15).
///   A real review server is always `setsid`'d into its *own* group, so it can
///   never equal ours — this never skips a legitimate teardown.
#[cfg(unix)]
fn pgid_is_safe_to_signal(pgid: i32, own_pgid: i32) -> bool {
    pgid > 1 && pgid != own_pgid
}

/// SIGTERM → brief wait → SIGKILL the process group `pgid`. Returns whether a
/// live group was found (and thus signaled).
///
/// Hard safety bound: anything [`pgid_is_safe_to_signal`] rejects (a `pgid <= 1`
/// or our own process group) and an already-dead group are no-ops, so this can
/// never signal the caller's own group — see that function for why the probe
/// depends on it.
///
/// `_start_time` is the Windows identity check; Unix records never carry one
/// and the group probe above does that job.
#[cfg(unix)]
fn terminate_process_group(pgid: i32, _start_time: Option<u64>) -> bool {
    // Safety: `getpgrp()` only reads the caller's process-group id.
    let own_pgid = unsafe { libc::getpgrp() } as i32;
    if !pgid_is_safe_to_signal(pgid, own_pgid) {
        return false;
    }
    // Safety: `kill(2)` touches no memory. A negative pid addresses the whole
    // process group; signal 0 only probes existence/permission.
    let group_alive = || unsafe { libc::kill(-pgid, 0) == 0 };
    if !group_alive() {
        return false;
    }
    unsafe {
        libc::kill(-pgid, shelbi_core::platform::signal::SIGTERM);
    }
    let deadline = std::time::Instant::now() + REVIEW_SERVER_TERM_GRACE;
    while std::time::Instant::now() < deadline {
        if !group_alive() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    unsafe {
        libc::kill(-pgid, shelbi_core::platform::signal::SIGKILL);
    }
    true
}

/// Windows: the recorded pgid is the server's leader pid, which stands for
/// its whole process tree. There is no graceful group signal (any signal
/// terminates the tree at once), so this is one `signal_group`. Our own pid
/// is refused, the analogue of the Unix own-group guard.
///
/// Unlike a Unix group, nothing here outlives the leader: once the server
/// exits, its pid can be handed to an unrelated process, and `taskkill /T`
/// would take that process's whole tree. So the live process must have the
/// start time the wrapper recorded. A record without one (an older wrapper,
/// or a server that exited before its start time was read) can't be verified
/// and is left alone; at worst that leaves an orphaned server running, which
/// beats killing a stranger.
#[cfg(not(unix))]
fn terminate_process_group(pgid: i32, start_time: Option<u64>) -> bool {
    use shelbi_core::platform::{self, signal};
    let Ok(pid) = u32::try_from(pgid) else { return false };
    if pid <= 1 || pid == std::process::id() || !platform::pid_alive(pid) {
        return false;
    }
    let Some(recorded) = start_time else {
        tracing::warn!(pid, "review-serve record has no start time; not killing an unverified pid");
        return false;
    };
    if platform::process_start_time(pid) != Some(recorded) {
        return false;
    }
    let _ = platform::signal_group(pid, signal::SIGTERM);
    true
}

/// Kill the workspace's agent session (idempotent — silently OK if already
/// gone).
///
/// Reaps the review dev server this slot's `shelbi __review-serve` wrapper
/// launched, if any, BEFORE taking the session down. The server was setsid'd
/// into its own session, so killing the agent alone leaves its whole process
/// tree (next-server / esbuild / contentlayer2 / …) orphaned, still holding the
/// review port, to pile up across loads. Every teardown path funnels through
/// here — the accept/bounce handlers (via `close_review_window`), the
/// stale-slot reaper and dev-orphan reconcile in the poller, project quit, and
/// the supervisor-restart reset in `deploy_and_spawn` step 3 — so this one call
/// covers them all. A no-op when nothing was tracked: dev slots and remote
/// review slots never record a pgid.
///
/// `reason` is recorded on the session before the kill, so the supervisor reads
/// this death as deliberate instead of restarting the slot as a crash. It is
/// recorded on a slot that is already dead too: stopping a pane that crashed a
/// moment ago, or handing off from one, must still stand the supervisor down.
pub fn kill_workspace_pane(
    project: &str,
    host: &Host,
    target: &SessionTarget,
    workspace_name: &str,
    reason: KillReason,
) -> Result<()> {
    stop_review_server(project, workspace_name);
    // Kill the slot itself on every host. A remote workspace's slot target
    // (`shelbi-w-<name>`, `agent`) maps to the remote session `w-<name>/ws/agent`;
    // re-addressing it as the bare *session* `shelbi-w-<name>` (the tmux-era
    // kill-session shape) maps to `w-<name>/orch`, a name no remote session
    // carries, so the relay answered "no live session", the kill read that as
    // "already gone", and the real agent kept running while the orphan reaper
    // logged a reap every pass. A transport-answered "already gone" still
    // short-circuits here.
    let alive = workspace_slot_alive(host, target)?;
    let session = crate::session_process_backend::session_name(target);
    backend().record_kill_reason(host, &session, reason);
    if !alive {
        end_hub_identity(project, workspace_name);
        return Ok(());
    }
    if let Err(e) = backend().kill(host, target) {
        backend().clear_kill_reason(host, &session);
        return Err(e);
    }
    if host.is_ssh() {
        // A remote kill rides the relay and tolerates "no live session" as
        // success, so a kill that reached nothing would look identical to one
        // that worked. Confirm the remote session actually went away before
        // reporting Ok: callers (the orphan reaper above all) log the slot's
        // death on Ok, and must not log one for a session that is still live.
        confirm_remote_slot_dead(host, target, REMOTE_KILL_CONFIRM_DEADLINE)?;
    }
    end_hub_identity(project, workspace_name);
    Ok(())
}

/// The workspace's session is over, so the identity it showed the hub is too.
/// Best-effort: the hub also checks that a session is up before it acts for it.
fn end_hub_identity(project: &str, workspace: &str) {
    if let Err(e) = shelbi_state::session_identity::end_session(project, workspace) {
        tracing::warn!(project, workspace, error = %e, "ending the session's hub identity failed");
    }
}

/// How long [`kill_workspace_pane`] waits for a killed remote session to exit.
/// The session tears down once its child's process group is gone, which a
/// SIGTERM'd agent does within a second or two; this bounds a child that
/// ignores SIGTERM (or a wedged relay) so teardown fails loudly instead of
/// blocking the poller.
const REMOTE_KILL_CONFIRM_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a launch waits for the local session it replaces to end, before and
/// again after ending its process outright (`Backend::wait_ended`).
const LOCAL_SESSION_END_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Poll the remote slot until it reads [`Liveness::Dead`] or `deadline`
/// passes. `Err` names what the last probe saw: still alive (the kill did not
/// take) or unreachable (the machine could not confirm either way).
fn confirm_remote_slot_dead(
    host: &Host,
    target: &SessionTarget,
    deadline: std::time::Duration,
) -> Result<()> {
    let until = std::time::Instant::now() + deadline;
    loop {
        let last = match backend().probe(host, target, Some(probe_deadline())) {
            Liveness::Dead => return Ok(()),
            Liveness::Alive => "still live".to_string(),
            Liveness::Unreachable { reason } => format!("unreachable: {reason}"),
        };
        if std::time::Instant::now() >= until {
            return Err(Error::Other(format!(
                "remote session `{}` survived kill ({last}) after {}s",
                target.label(),
                deadline.as_secs()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Spec for `start_workspace_on_task`. We don't take a `&Issue` because the
/// caller may have a fresh task id without a frontmatter file yet.
pub struct StartSpec<'a> {
    pub project: &'a Project,
    pub workspace: &'a WorkspaceSpec,
    pub task_id: &'a str,
    /// What the worktree checks out: the issue's branch, or for a `produces:
    /// result` issue the base detached ([`crate::branch::checkout_for_task`]).
    pub checkout: &'a crate::branch::Checkout,
    /// Body of the task markdown — appended to the prompt as context.
    pub task_body: &'a str,
    /// Name of the agent (under `agents/<name>/`) whose `instructions.md`
    /// is wired up as the runner's system prompt and whose `skills/` dir
    /// is mounted into the worktree's `.claude/skills/`. `None` skips
    /// the agent-context deploy entirely — kept optional so non-CLI
    /// callers that don't yet resolve through
    /// [`crate::dispatch::resolve_dispatch_agent`] (or tests that
    /// exercise the spawn path in isolation) can opt out without
    /// fabricating an agent name.
    pub agent: Option<&'a str>,
    /// Per-task launch override (the task frontmatter `launch:` block), sitting
    /// at the TOP of the agent-launch resolution chain — above the project
    /// config and the agent's `agent.yaml`. `None` when the task sets none, in
    /// which case resolution is byte-identical to the project/manifest chain.
    /// Threaded here rather than re-loaded from the task because the caller
    /// already holds the parsed task (a bare `task_id` without a frontmatter
    /// file yet carries no override).
    pub launch_override: Option<&'a shelbi_core::IssueLaunchConfig>,
    /// This launch starts a new session (`issue start`, a load, an active
    /// gate's dispatch, a bounced issue's re-dispatch), not the same session
    /// coming back (the supervisor's crash relaunch, a provider switch's
    /// relaunch, a stranded slot's resume). A fresh dispatch ends the
    /// workspace's "This session" runner override even when it was made for
    /// this same issue; a relaunch keeps it
    /// ([`shelbi_state::session_runner::end_stale_workspace_session_runner`]).
    pub fresh_dispatch: bool,
    /// Who asked. [`start_workspace_on_task`] refuses Shelbi's own starts on a
    /// machine that is offline; whoever starts for the user has already tried
    /// it ([`crate::offline::check_before_start`]).
    pub started_by: StartedBy,
}

/// The runner spec + permission mode a dispatch should launch with, after the
/// agent-manifest resolution chain. Returned by [`resolve_workspace_launch`].
pub struct ResolvedWorkspaceLaunch {
    /// The concrete runner spec — the launcher for the resolved runner kind,
    /// with the resolved `model` / `reasoning_effort` already injected as launch
    /// flags via the adapter.
    pub runner: shelbi_core::AgentRunnerSpec,
    /// The permission mode, clamped to the project ceiling (never escalated),
    /// or `None` when nothing is configured anywhere — in which case shelbi
    /// passes no `--permission-mode` and the agent runs under the user's own
    /// `permissions.defaultMode`.
    pub permission_mode: Option<String>,
}

/// Resolve which runner spec + permission mode a dispatch launches with, given
/// the agent (role) it's dispatching. This is the single seam both launch paths
/// go through — the remote/SSH [`deploy_and_spawn`] and the local
/// `shelbi open --as-pane` wrapper — so the two can't drift on which model /
/// effort / permission mode an agent runs with.
///
/// The chain (see [`shelbi_core::resolve_agent_launch`]): task/status
/// `launch_override` → project `agents.<name>.runner` → manifest
/// `preferred_runner` → built-in default for the kind; task/status
/// `launch_override` → project `runners.<kind>` → manifest `runners.<kind>` →
/// default for model/effort; and the project's `workspace_permissions_mode`
/// clamps the requested `permissions_mode` (task override winning over the
/// manifest's) down.
///
/// A workspace no longer carries a runner of its own. The concrete launcher for
/// the resolved kind comes from the project fleet
/// ([`shelbi_core::Project::runner_for_kind`], which bridges legacy
/// `agent_runners`); an agent-less launch (a bare sidebar-click pane) resolves
/// to the project's baseline runner
/// ([`shelbi_core::Project::default_runner_spec`]).
pub fn resolve_workspace_launch(
    project: &shelbi_core::Project,
    _workspace: &WorkspaceSpec,
    agent: Option<&str>,
    task_override: Option<&shelbi_core::IssueLaunchConfig>,
) -> Result<ResolvedWorkspaceLaunch> {
    // No agent (bare pane) → no role manifest to resolve, and a bare pane
    // carries no dispatched task, so `task_override` is always `None` here in
    // practice. Launch on the project's baseline runner under the project-wide
    // permission mode, byte-for-byte as before — the override tier applies only
    // on the agent path below.
    let Some(agent) = agent else {
        let runner = project
            .default_runner_spec()
            .cloned()
            .ok_or_else(|| Error::UnknownRunner(project.orchestrator.runner.clone()))?;
        return Ok(ResolvedWorkspaceLaunch {
            runner,
            permission_mode: project.workspace_permissions_mode.clone(),
        });
    };

    let manifest = shelbi_state::load_agent_manifest(&project.name, agent)
        .map_err(|e| Error::Other(format!("loading agent.yaml for agent `{agent}`: {e}")))?;

    let resolved =
        shelbi_core::resolve_agent_launch(project, agent, manifest.as_ref(), task_override);

    // Concrete launcher for the resolved kind, drawn from the project fleet
    // (top-level `runners:` → legacy `agent_runners` bridge). For a built-in
    // runner kind not yet listed in an older project YAML (e.g., an agent
    // switched to Grok, Antigravity, or Pi on a pre-existing project), synthesize
    // its default command spec so dispatch works without a manual YAML edit.
    // Only an undeclared `Generic` runner falls back to the project baseline.
    let (base, base_is_resolved_kind) = match project.runner_for_kind(resolved.kind) {
        Some(spec) => (spec.clone(), true),
        None => match resolved.kind.default_command() {
            Some(command) => (
                shelbi_core::AgentRunnerSpec {
                    command: command.to_string(),
                    flags: Vec::new(),
                    prompt_injection: None,
                    dialog_signatures: Vec::new(),
                    integration: None,
                },
                true,
            ),
            None => (
                project
                    .default_runner_spec()
                    .cloned()
                    .ok_or_else(|| Error::UnknownRunner(resolved.kind.as_str().to_string()))?,
                false,
            ),
        },
    };

    // Only inject the resolved model/effort when the concrete launcher actually
    // *is* the resolved kind. If we fell back to a different-kind baseline
    // runner (graceful degradation), cross-injecting one kind's model onto
    // another's launcher would be wrong.
    let runner = if base_is_resolved_kind {
        shelbi_agent::with_reasoning_effort(
            &shelbi_agent::with_model(&base, resolved.model.as_deref()),
            resolved.effort,
        )
    } else {
        base
    };

    Ok(ResolvedWorkspaceLaunch {
        runner,
        permission_mode: resolved.permission_mode,
    })
}

/// The launch override a running session's "This session" switch left for
/// `agent` working `task_id` on `workspace` (`agent-provider-switcher`),
/// folded over the task's own `launch:` block so it sits at the top of the
/// resolution chain: its runner wins, its model wins when it names one
/// (`None` falls through to the chain for its runner). The task's model and
/// effort carry over only when the task named the same runner. `None` when
/// no override speaks for this session, so the task's block (if any) applies
/// exactly as before.
pub fn session_launch_override(
    project: &shelbi_core::Project,
    workspace: &WorkspaceSpec,
    agent: Option<&str>,
    task_id: &str,
    task_override: Option<&shelbi_core::IssueLaunchConfig>,
) -> Option<shelbi_core::IssueLaunchConfig> {
    let over = shelbi_state::session_runner::workspace_session_runner_for(
        &project.name,
        &workspace.name,
        task_id,
        agent?,
    )?;
    let base = task_override.cloned().unwrap_or_default();
    let same_runner = base.runner == Some(over.runner);
    Some(shelbi_core::IssueLaunchConfig {
        runner: Some(over.runner),
        model: over.model.or(if same_runner { base.model } else { None }),
        effort: if same_runner { base.effort } else { None },
        permission_mode: base.permission_mode,
    })
}

/// [`resolve_workspace_launch`] for `agent`'s session on `task_id`, with the
/// session's own override ([`session_launch_override`]) on top: what both
/// dispatch paths launch, and what a view's provider chip names.
pub fn resolve_session_launch(
    project: &shelbi_core::Project,
    workspace: &WorkspaceSpec,
    agent: Option<&str>,
    task_id: &str,
    task_override: Option<&shelbi_core::IssueLaunchConfig>,
) -> Result<ResolvedWorkspaceLaunch> {
    let session = session_launch_override(project, workspace, agent, task_id, task_override);
    resolve_workspace_launch(project, workspace, agent, session.as_ref().or(task_override))
}

/// Bring the ledger up to date with the conversation `workspace`'s live session,
/// on `runner`, is in. It may have moved to another since its launch.
pub(crate) fn note_live_conversation(project: &Project, workspace: &WorkspaceSpec, runner: RunnerKind) -> Result<()> {
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
    let (host, dir) = (machine.host(), shelbi_core::pool::workspace_dir(project, machine, workspace));
    let own = dir.own().path();
    match runner {
        RunnerKind::Claude => session_plan::note_live(&project.name, workspace, &host, own),
        RunnerKind::Codex => {
            codex_session::note_live(&project.name, workspace, &host, own, AgentDir::of(project, &dir).path())
        }
        _ => Ok(()),
    }
}

/// How the section with a switched-away session's own handoff begins.
pub(crate) const HANDOFF_HEADING: &str = "## Handoff from your previous session";

/// The prompt section carrying the handoff a switched-away session wrote for
/// this one (`agent-provider-switcher`), sending it to that session's saved
/// conversation, or saying that there is neither.
fn session_handoff_section(
    handoff: &shelbi_state::session_runner::WorkspaceHandoff,
    checkout: &crate::branch::Checkout,
    base: &str,
) -> String {
    use shelbi_state::session_runner::WorkspaceHandoff;
    let text = match handoff {
        WorkspaceHandoff::Written(text) => text,
        WorkspaceHandoff::Missing => return missing_handoff_section(checkout, base),
        WorkspaceHandoff::Conversation(file) => return crate::takeover::worker_section(file, checkout, base),
    };
    format!(
        "\n\n{HANDOFF_HEADING}\n\n\
         This session replaces one that was switched to another provider or \
         model mid-task. Before it stopped it wrote this handoff for you; read \
         it first, then carry on from where it left off:\n\n{}\n",
        text.trim()
    )
}

/// [`session_handoff_section`] for a session switched away before it could
/// write a handoff: it may have been stopped mid-turn, so what it did is only
/// in the files it left.
fn missing_handoff_section(checkout: &crate::branch::Checkout, base: &str) -> String {
    let look = match checkout {
        crate::branch::Checkout::NoGit => "look through the files in this folder that the issue is about".to_string(),
        _ => format!(
            "run `git status` and `git diff` for its uncommitted work, and `git log {base}..HEAD` for what it \
             committed"
        ),
    };
    format!(
        "\n\n## No handoff from your previous session\n\n\
         This session replaces one that was switched to another provider or \
         model mid-task. It was stopped without writing a handoff, possibly in \
         the middle of a change. Its files are as it left them. Before you \
         continue, {look}. Keep that work and carry on from it; don't start \
         over.\n"
    )
}

/// Put back a handoff [`shelbi_state::session_runner::take_workspace_handoff`]
/// claimed when the launch it was claimed for failed, so the next launch
/// (a switch's rollback) still gets it. Best-effort.
fn restore_session_handoff(
    project: &str,
    workspace: &str,
    task_id: &str,
    handoff: Option<&shelbi_state::session_runner::WorkspaceHandoff>,
) {
    if let Some(handoff) = handoff {
        if let Err(error) = shelbi_state::session_runner::write_workspace_handoff(project, workspace, task_id, handoff) {
            tracing::warn!(project, workspace, %error, "couldn't keep the session handoff for the next launch");
        }
    }
}

/// Tear down the workspace's pane, switch its worktree to `branch` (creating
/// the worktree off `default_branch` and the branch off `default_branch` if
/// needed), and start the runner with an initial prompt. Bails on a dirty
/// worktree so the user doesn't silently lose work.
pub fn start_workspace_on_task(spec: StartSpec<'_>) -> Result<SessionTarget> {
    // Every dispatch comes through here, whoever asked for it.
    crate::folder::require_admission(spec.project, spec.workspace, spec.task_id)?;
    if spec.started_by == StartedBy::Shelbi {
        crate::offline::refuse_if_not_ready(spec.project, spec.workspace, spec.task_id)?;
    }
    // Cutover gate (`rt-cutover-migration`): on the session backend, never start
    // an agent in a worktree that hasn't finished migrating off tmux — a
    // surviving tmux agent may still hold it. A no-op on the tmux runtime. This
    // is the chokepoint every dispatch path funnels through (CLI `task start`,
    // the review/sidebar loader, and the poller's supervised redispatch), so
    // the gate here covers them all.
    crate::migration::ensure_workspace_dispatchable(&spec.project.name, &spec.workspace.name)?;
    let machine = spec
        .project
        .machine(&spec.workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(spec.workspace.machine.clone()))?
        .clone();
    // Resolve the runner (kind + model + effort) and permission mode from the
    // dispatched agent's manifest chain — falling back to `Workspace.runner`
    // when no agent/manifest/override selects one. The local `--as-pane`
    // wrapper re-derives the same result from `$SHELBI_AGENT` so the two paths
    // launch identically.
    //
    // A "This session" runner override ends with its session: a fresh
    // dispatch drops it (even for this same issue, bounced back), so the
    // session starts on the agent's default (`agent-provider-switcher`). A
    // relaunch of the session it was made for keeps it on top of the chain.
    shelbi_state::session_runner::end_stale_workspace_session_runner(
        &spec.project.name,
        &spec.workspace.name,
        spec.task_id,
        spec.fresh_dispatch,
    );
    let ResolvedWorkspaceLaunch {
        runner,
        permission_mode,
    } = resolve_session_launch(spec.project, spec.workspace, spec.agent, spec.task_id, spec.launch_override)?;

    let host = machine.host();
    // The workspace's own directory (`worktree`: its markers, PR body and
    // result) and, for a No Git project's folder workspace, the folder the
    // agent works in instead (`dir.cwd()`).
    let dir = shelbi_core::pool::workspace_dir(spec.project, &machine, spec.workspace);
    let worktree = dir.own().path().to_path_buf();
    let addr = workspace_target(spec.project, spec.workspace)?;

    // Register this launch with the cancellation registry, scoped to its
    // (project, workspace). If a prior launch on this workspace timed out and
    // bumped the generation (`rt-daemon-cancellation`), that abandoned launch's
    // guard is already tripped: it checks this before every irreversible step
    // below and stands down rather than starting an agent on a now-stale task.
    // A launch started *after* the bump (the redispatch) gets a fresh guard and
    // runs normally.
    let cancel = crate::cancel::register(&spec.project.name, Some(&spec.workspace.name), crate::cancel::JobKind::Launch);

    // 0. Serialize the whole dispatch against any concurrent start for the
    //    same workspace. Without this, two `task start`s racing one
    //    workspace interleave sync-worktree / checkout / pane-recreate and
    //    leave the pane running one branch while the worktree sits on
    //    another. The guard is held until this function returns.
    let _dispatch_lock = shelbi_state::lock_workspace(&spec.project.name, &spec.workspace.name)?;

    // Early bail: if we were cancelled while waiting for the dispatch lock (a
    // timeout + redispatch raced us, or the project was quit), release the lock
    // at once without touching the worktree or the pane.
    if cancel.is_cancelled() {
        return Err(cancelled_launch(spec.task_id, &spec.workspace.name));
    }

    // 0a. If the project asks for auto-mode, claude must be v2.1.83+. Older
    //     versions silently fall back to `default` and the user gets a Bash
    //     prompt on every command — exactly the bug we're trying to avoid.
    //     Surface it up front so the failure mode is "shelbi rejected this
    //     machine" instead of "my workspace keeps pausing for no reason."
    require_auto_mode_supported(&host, &runner, permission_mode.as_deref())?;
    // 0a'. An OpenCode below 2.3 can't run Shelbi's plugin: refuse it here,
    //      naming the upgrade, rather than start a pane that never reports.
    refuse_unsupported_opencode(&host, &runner, &spec.project.name, spec.task_id, &spec.workspace.name)?;

    // 0b. Clear any stale review marker left in the worktree from a previous
    //     task before we reuse the worktree — otherwise the poller could read
    //     an old task id and misfire. Best-effort: a failure here shouldn't
    //     block standing up the workspace.
    let marker = workspace_ready_marker(&machine, spec.workspace);
    let _ = clear_ready_marker(&host, &marker);
    // Also clear the pre-move `.claude/` location: a worktree last used before
    // the markers moved to `.shelbi/` may still carry a stale legacy marker the
    // poller's transition fallback would otherwise misread. Remove with the
    // fallback in a later release.
    let _ = clear_ready_marker(&host, &legacy_workspace_ready_marker(&machine, spec.workspace));
    // Same for any stale agent-transition marker — a fresh dispatch must not
    // inherit a bounce request left behind by the previous task on this worktree.
    let _ = clear_transition_marker(
        &host,
        &workspace_transition_marker(&machine, spec.workspace),
    );
    let _ = clear_transition_marker(
        &host,
        &legacy_workspace_transition_marker(&machine, spec.workspace),
    );
    let _ = clear_deferred_marker(
        &host,
        &workspace_transition_deferred_marker(&machine, spec.workspace),
    );
    // And the review-serving marker: a task loading onto a review slot starts
    // out not serving, whatever the slot's last task got up to.
    let _ = clear_review_loaded_marker(
        &host,
        &workspace_review_loaded_marker(&machine, spec.workspace),
    );
    // And a review-path marker the slot's last task left unread: it names a
    // page of that task's change, not this one's.
    let _ = clear_ready_marker(
        &host,
        &crate::review_path_marker::workspace_review_path_marker(&machine, spec.workspace),
    );

    // 1. Make sure the worktree exists + is on the right branch, clean.
    //    Lock order is workspace -> Git worktrees/refs everywhere. Hold the
    //    project-wide Git lock through the post-checkout verification so a
    //    Zen probe cannot rewrite the ref between checkout and verification.
    //    It must be dropped before pane startup: the pane wrapper may call
    //    ensure_workspace_worktree while this function waits for readiness.
    let git_worktree_lock = shelbi_state::lock_git_worktrees(&spec.project.name)?;
    //    A review slot only serves the branch, so it takes the branch tip as
    //    a detached HEAD (`sync_review_worktree`): a branch checked out in
    //    the hub checkout or another worktree must never block a review
    //    load. `served` carries the commit it checked out.
    //    A failure here (dirty worktree, unreachable origin during the
    //    fresh-cut fetch, git error) aborts the dispatch before any pane
    //    is touched — surface it in events.log so `shelbi events tail`
    //    and the orchestrator see the stall, not just the CLI caller.
    //    A `produces: result` issue has no branch: its worktree is detached
    //    at the fresh base the same way (`sync_detached_worktree`), checked
    //    by commit below.
    let review_slot = spec.project.effective_tags(spec.workspace).contains("review");
    let synced = match spec.checkout {
        // The same session coming back (a provider switch, a stranded slot's
        // resume) keeps the uncommitted files it had, on the commit they're on.
        crate::branch::Checkout::Branch(branch) if review_slot => {
            match (!spec.fresh_dispatch).then(|| commit_under_user_work(&host, &worktree)).flatten() {
                Some(sha) => Ok(Some(sha)),
                None => sync_review_worktree(&host, &machine, &worktree, branch, spec.project.base_branch()).map(Some),
            }
        }
        crate::branch::Checkout::Branch(branch) => sync_worktree(
            spec.project,
            &host,
            &machine,
            &worktree,
            branch,
            spec.project.base_branch(),
        )
        .map(|()| None),
        crate::branch::Checkout::Detached { base } => {
            sync_detached_worktree(&host, &machine, &worktree, base).map(Some)
        }
        // No Git: nothing to check out, only the workspace's own directory
        // to make, and for the folder workspace a listing of what the folder
        // holds as the issue starts. The folder itself is never touched here.
        crate::branch::Checkout::NoGit => crate::folder::ensure_scratch(&host, dir.own()).map(|()| {
            crate::folder::record_listing(
                spec.project,
                spec.workspace,
                &machine,
                spec.task_id,
                shelbi_state::folder_listing::Moment::Start,
            );
            None
        }),
    };
    let served = match synced {
        Ok(served) => served,
        Err(e) => {
            if let Err(log_err) = shelbi_state::append_dispatch_event(
                &spec.project.name,
                spec.task_id,
                &spec.workspace.name,
                "sync-failed",
                &e.to_string(),
            ) {
                eprintln!("shelbi: failed to record dispatch sync failure in events.log: {log_err}");
            }
            return Err(e);
        }
    };

    // 1b. Branch-discipline check (bug-worker-commit-landed-on-hub-main-
    //     checkout): the launch cwd's HEAD must be attached to the task
    //     branch before any agent starts. `sync_worktree` is supposed to
    //     guarantee this, so a mismatch means something raced or healed
    //     wrong — abort the dispatch rather than launch an agent whose
    //     commits would land on the wrong ref. A review slot, and a
    //     branchless issue, are checked by the commit checked out instead,
    //     since they are detached by design.
    let verified = match (&served, spec.checkout) {
        (_, crate::branch::Checkout::NoGit) => Ok(()),
        (Some(sha), _) => verify_worktree_at_commit(&host, &worktree, sha),
        (None, _) => verify_worktree_on_branch(&host, &worktree, spec.checkout.label()),
    };
    if let Err(e) = verified {
        if let Err(log_err) = shelbi_state::append_dispatch_event(
            &spec.project.name,
            spec.task_id,
            &spec.workspace.name,
            "branch-mismatch",
            &e.to_string(),
        ) {
            eprintln!("shelbi: failed to record dispatch branch mismatch in events.log: {log_err}");
        }
        return Err(e);
    }
    drop(git_worktree_lock);
    crate::takeover::clear_other_issue(spec.project, &spec.workspace.name, spec.task_id);

    // Claim the worktree's PR body for this task so `open_pr` can't pick up one
    // a previous task left behind. Resume skips this: it's the same task. A
    // failure doesn't block the dispatch, because the old stamp stays and
    // `open_pr` keeps refusing the file. It only costs this task its own body.
    if let Err(e) = crate::git::claim_worktree_pr_body(&host, &worktree, spec.task_id) {
        if let Err(log_err) = shelbi_state::append_dispatch_event(
            &spec.project.name,
            spec.task_id,
            &spec.workspace.name,
            "pr-body-claim-failed",
            &e.to_string(),
        ) {
            eprintln!("shelbi: failed to record PR body claim failure in events.log: {log_err}");
        }
    }

    // The worktree is now clean and ready, but the old pane is still intact.
    // Validate the runner here so a missing `codex`/`claude` binary is an
    // actionable dispatch error rather than a pane that starts and exits
    // before Shelbi can deliver its startup prompt.
    require_runner_available(&host, &runner)?;

    // Classify the completion contract this dispatch's prompt carries. A
    // `review`-tagged slot serves the branch (no handoff — that handoff on an
    // already-handed-off task is the review-resume churn loop); an agent-owned
    // active gate (e.g. `adversarial-review`) gets review-gate guidance; every
    // other dispatch gets the default developer rebase + ready-marker handoff.
    let handoff = classify_handoff(spec.project, spec.workspace, spec.task_id);

    // 2–7. Deploy the agent context, reset the pane, launch the runner, wait
    //       for readiness, and send the loop-closing dev prompt. Dev
    //       workspaces inject no `PORT` (that's a review-workspace concern).
    let handoff_base = resolve_handoff_base_branch(spec.project, spec.task_id);
    let mut prompt = compose_prompt(
        spec.task_id,
        spec.checkout.label(),
        spec.task_body,
        &marker,
        &handoff_base,
        &spec.project.name,
        shelbi_agent::polls_for_messages(&runner),
        &handoff,
    );
    // Review dispatch: pin the review slot's port into the pane env (finally
    // wiring the long-stubbed `SpawnArgs.port`) and append the workflow's
    // resolved serve recipe to the prompt so the Review agent runs it verbatim
    // instead of auto-detecting a framework/port. A dev dispatch gets neither.
    let (review_port, review_section, review_pgid_file) =
        review_dispatch_extras(spec.project, spec.workspace, spec.task_id, &host);
    if let Some(section) = &review_section {
        prompt.push_str(section);
    }

    // The irreversible step. Everything above is reversible setup (worktree
    // sync, pane validation); `deploy_and_spawn` creates the agent pane and
    // starts the runner. If our generation was superseded while that setup ran
    // — the launch timed out and the task was redispatched, or the project was
    // quit — stop here rather than spawn an agent on a task that no longer
    // wants this launch. This is the check that makes an abandoned launch that
    // wakes late do nothing (`rt-daemon-cancellation`, acceptance criterion 1).
    if cancel.is_cancelled() {
        return Err(cancelled_launch(spec.task_id, &spec.workspace.name));
    }
    // A provider switch's handoff from the session this one replaces (a
    // review slot switched mid-review), spliced in last.
    let session_handoff =
        shelbi_state::session_runner::take_workspace_handoff(&spec.project.name, &spec.workspace.name, spec.task_id);
    if let Some(handoff) = &session_handoff {
        prompt.push_str(&session_handoff_section(handoff, spec.checkout, &handoff_base));
    }
    deploy_and_spawn(SpawnArgs {
        project: spec.project,
        workspace: spec.workspace,
        runner: &runner,
        permission_mode: permission_mode.as_deref(),
        host: &host,
        dir: &dir,
        addr: &addr,
        task_id: spec.task_id,
        agent: spec.agent,
        port: review_port,
        review_pgid_file: review_pgid_file.as_deref(),
        conversation: Conversation::New(if spec.fresh_dispatch { "dispatch" } else { "relaunch" }),
        prompt: &prompt,
    })
    .inspect_err(|_| {
        restore_session_handoff(&spec.project.name, &spec.workspace.name, spec.task_id, session_handoff.as_ref())
    })?;

    Ok(addr)
}

/// The error a launch returns when it stands down because its generation was
/// superseded (a timeout + redispatch) or its project was quit. Mapped by
/// [`shelbi_core::Error::is_cancelled`] so callers treat it as a clean no-op,
/// never a failure to roll back or surface.
fn cancelled_launch(task_id: &str, workspace: &str) -> Error {
    Error::Cancelled(format!(
        "launch of `{task_id}` on `{workspace}` was cancelled before spawning \
         (generation superseded by a timeout + redispatch, or the project was quit); \
         no agent was started"
    ))
}

/// Relaunch a workspace on the task it is ALREADY working, without discarding
/// the in-flight worktree — the recovery sibling of [`start_workspace_on_task`]
/// (`shelbi task resume`). Where `start` clears context (kills the pane and
/// re-checks-out a clean branch, right for a fresh dispatch), `resume` is for a
/// stalled or killed worker: the tmux session was killed, the pane wedged, or
/// the agent stopped mid-task, and we want it going again on the SAME task with
/// its work intact.
///
/// The differences from the dev-start path, all in service of "don't lose the
/// in-flight state":
///
/// - **Worktree preserved as-is.** [`sync_worktree_for_resume`] never bails on
///   a dirty worktree and never resets or re-checks-out the branch — the
///   branch, its commits, and any uncommitted changes stay exactly where the
///   worker left them. It only *recreates* the worktree when it's missing
///   entirely (e.g. a prior teardown removed it), checking out the existing
///   task branch.
/// - **Conversation resumed when the runner supports it.** A Claude or Grok
///   runner relaunches on the conversation it had (`--resume <id>`, the id in the
///   workspace's session ledger) and gets a short note instead of its task
///   again, as long as that conversation is still on the host (see
///   `workspace/session_plan.rs`). One from before Shelbi kept ids relaunches
///   with `--continue`. A Codex runner comes back the same way (`codex resume
///   <id>`), once Shelbi has found out which thread it was in
///   (`workspace/codex_session.rs`). An OpenCode runner reopens the session
///   Shelbi named at its last launch (`--session <id>`, the same generation in
///   the ledger). For every other runner, and a Codex thread Shelbi never found,
///   we fall back to re-injecting the task prompt — the agent continues by
///   reading the work already in its worktree.
///
/// The pane is still recreated (that's how a killed/wedged session is
/// reclaimed — the `duplicate session` case is handled by
/// [`kill_workspace_pane`] inside `deploy_and_spawn`, which tears down any
/// stale pane before the fresh one comes up), and the dispatch is still
/// serialized against concurrent starts for the same workspace.
///
/// A conversation the runner turns down as it starts is replaced by a new one,
/// once, in the same call.
///
/// A resume of Shelbi's own ([`StartedBy::Shelbi`]) is for a dead pane. If
/// another launch has brought it back by the time this one holds the
/// workspace's lock, it stands down with [`Error::Cancelled`].
pub fn resume_workspace_on_task(spec: StartSpec<'_>, why: ResumeReason) -> Result<SessionTarget> {
    relaunch_in_place(spec, Ok(why))
}

/// [`resume_workspace_on_task`] in a new conversation, for `reason` on
/// `events.log`: `issue resume --fresh`, or a switch to another runner.
pub fn relaunch_workspace_fresh(spec: StartSpec<'_>, reason: &'static str) -> Result<SessionTarget> {
    relaunch_in_place(spec, Err(reason))
}

/// Relaunch on the worktree as it is: the task's conversation for a
/// [`ResumeReason`], or a new one for an `events.log` reason.
fn relaunch_in_place(
    spec: StartSpec<'_>,
    back: std::result::Result<ResumeReason, &'static str>,
) -> Result<SessionTarget> {
    crate::folder::require_admission(spec.project, spec.workspace, spec.task_id)?;
    if spec.started_by == StartedBy::Shelbi {
        crate::offline::refuse_if_not_ready(spec.project, spec.workspace, spec.task_id)?;
    }
    // Cutover gate (`rt-cutover-migration`), same as `start_workspace_on_task`:
    // a resume is still a fresh agent in the worktree, so a pending workspace is
    // refused until its tmux session is confirmed gone.
    crate::migration::ensure_workspace_dispatchable(&spec.project.name, &spec.workspace.name)?;
    let machine = spec
        .project
        .machine(&spec.workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(spec.workspace.machine.clone()))?
        .clone();
    // Same manifest-chain resolution as the dev-start path, the session's own
    // runner override (a provider switch) on top. A resume is the same session
    // coming back, so it keeps that override unless a caller says otherwise.
    shelbi_state::session_runner::end_stale_workspace_session_runner(
        &spec.project.name,
        &spec.workspace.name,
        spec.task_id,
        spec.fresh_dispatch,
    );
    let ResolvedWorkspaceLaunch {
        runner,
        permission_mode,
    } = resolve_session_launch(spec.project, spec.workspace, spec.agent, spec.task_id, spec.launch_override)?;

    let host = machine.host();
    let dir = shelbi_core::pool::workspace_dir(spec.project, &machine, spec.workspace);
    let worktree = dir.own().path().to_path_buf();
    let addr = workspace_target(spec.project, spec.workspace)?;

    // Same cancellation registration as the dev-start path: a resume that was
    // superseded (timeout + redispatch) or whose project was quit stands down
    // before touching the pane (`rt-daemon-cancellation`).
    let cancel = crate::cancel::register(&spec.project.name, Some(&spec.workspace.name), crate::cancel::JobKind::Launch);

    // Serialize against any concurrent start/resume for the same workspace —
    // same rationale as the dev path. Held until this function returns.
    let _dispatch_lock = shelbi_state::lock_workspace(&spec.project.name, &spec.workspace.name)?;

    if cancel.is_cancelled() {
        return Err(cancelled_launch(spec.task_id, &spec.workspace.name));
    }
    if spec.started_by == StartedBy::Shelbi && workspace_pane_alive(&host, &addr).unwrap_or(false) {
        return Err(Error::Cancelled(format!(
            "`{}` was brought back by another launch, so this one left it alone",
            spec.workspace.name
        )));
    }

    require_auto_mode_supported(&host, &runner, permission_mode.as_deref())?;
    refuse_unsupported_opencode(&host, &runner, &spec.project.name, spec.task_id, &spec.workspace.name)?;

    // Clear any stale review marker before we relaunch so the poller can't read
    // an old task id and misfire. A task being resumed is in `in_progress`, so
    // any marker present is stale. Best-effort.
    let marker = workspace_ready_marker(&machine, spec.workspace);
    let _ = clear_ready_marker(&host, &marker);
    // Also clear the pre-move `.claude/` location (see the dispatch path).
    let _ = clear_ready_marker(&host, &legacy_workspace_ready_marker(&machine, spec.workspace));
    // Same for any stale agent-transition marker — a resumed task is still
    // in-progress, so any transition request present is stale. Best-effort.
    let _ = clear_transition_marker(
        &host,
        &workspace_transition_marker(&machine, spec.workspace),
    );
    let _ = clear_transition_marker(
        &host,
        &legacy_workspace_transition_marker(&machine, spec.workspace),
    );
    let _ = clear_deferred_marker(
        &host,
        &workspace_transition_deferred_marker(&machine, spec.workspace),
    );

    // Preserve the worktree: don't reset the branch, don't bail on a dirty
    // tree. Only recreate the worktree if it's gone entirely. A failure here
    // aborts before any pane is touched — surface it in events.log so the stall
    // is visible to `shelbi events tail` and the orchestrator, not just the CLI.
    // Lock order is workspace -> Git worktrees/refs. Drop the inner lock
    // before pane startup for the same wrapper-reentry reason as start.
    let git_worktree_lock = shelbi_state::lock_git_worktrees(&spec.project.name)?;
    let resynced = match spec.checkout {
        // No Git: only the workspace's own directory, made again if it went.
        crate::branch::Checkout::NoGit => crate::folder::ensure_scratch(&host, dir.own()),
        _ => sync_worktree_for_resume(&host, &machine, &worktree, spec.checkout, spec.project.base_branch()),
    };
    if let Err(e) = resynced {
        if let Err(log_err) = shelbi_state::append_dispatch_event(
            &spec.project.name,
            spec.task_id,
            &spec.workspace.name,
            "resume-sync-failed",
            &e.to_string(),
        ) {
            eprintln!("shelbi: failed to record resume sync failure in events.log: {log_err}");
        }
        return Err(e);
    }
    drop(git_worktree_lock);

    // As in the dev-start path: a missing binary is an error to act on, not a
    // pane that exits before its prompt.
    require_runner_available(&host, &runner)?;

    // Prefer true conversation-resume: Claude's, Grok's and Codex's own
    // conversation by id, OpenCode's named session, `--continue`. Every other
    // runner falls back to plain prompt re-injection (the agent reads its own
    // prior work).
    let adapter = shelbi_agent::RunnerAdapter::for_spec(&runner);
    let slot = session_plan::Slot {
        project: &spec.project.name,
        workspace: spec.workspace,
        task: spec.task_id,
        host: &host,
        dir: &worktree,
        cwd: AgentDir::of(spec.project, &dir).path(),
    };
    let probe_failed = |e: &Error| {
        append_dispatch_status(
            &spec.project.name,
            spec.task_id,
            &spec.workspace.name,
            "resume-probe-failed",
            &e.to_string(),
        );
    };
    let conversation = match back {
        Err(reason) => Conversation::New(reason),
        Ok(why) if adapter.mints_session_ids() => {
            session_plan::plan_resume(&slot, &runner, why).inspect_err(probe_failed)?
        }
        Ok(why) if adapter.reports_session_ids() && !shelbi_agent::picks_own_session(&runner) => {
            codex_session::plan_resume(&slot, why).inspect_err(probe_failed)?
        }
        Ok(why) => match adapter.resume_strategy() {
            shelbi_agent::ResumeStrategy::NamedSession => {
                session_plan::plan_opencode_resume(&slot, &runner.command, why)
            }
            shelbi_agent::ResumeStrategy::Transcript => Conversation::Resume { why, prompted: false },
            _ => Conversation::New("cold"),
        },
    };
    let handoff = classify_handoff(spec.project, spec.workspace, spec.task_id);
    let handoff_base = resolve_handoff_base_branch(spec.project, spec.task_id);
    // Irreversible step — stand down if our generation was superseded or the
    // project quit while the resume synced its worktree.
    if cancel.is_cancelled() {
        return Err(cancelled_launch(spec.task_id, &spec.workspace.name));
    }
    // A provider switch's handoff from the session this one replaces.
    let session_handoff =
        shelbi_state::session_runner::take_workspace_handoff(&spec.project.name, &spec.workspace.name, spec.task_id);
    let launch = |conversation: Conversation| {
        let mut prompt = match conversation {
            Conversation::Resume { why, prompted: true } => {
                session_plan::restart_note(spec.task_id, spec.checkout, why)
            }
            _ => compose_resume_prompt(
                spec.task_id,
                spec.checkout.label(),
                spec.task_body,
                &marker,
                &handoff_base,
                &spec.project.name,
                shelbi_agent::polls_for_messages(&runner),
                conversation.resume().is_some(),
                &handoff,
            ),
        };
        // One that is back in its own conversation has no use for a copy of it.
        let copy = |handoff: &shelbi_state::session_runner::WorkspaceHandoff| {
            matches!(handoff, shelbi_state::session_runner::WorkspaceHandoff::Conversation(_))
        };
        let resumes = conversation.resume().is_some();
        if let Some(handoff) = session_handoff.as_ref().filter(|h| !(resumes && copy(h))) {
            prompt.push_str(&session_handoff_section(handoff, spec.checkout, &handoff_base));
        }
        deploy_and_spawn(SpawnArgs {
            project: spec.project,
            workspace: spec.workspace,
            runner: &runner,
            permission_mode: permission_mode.as_deref(),
            host: &host,
            dir: &dir,
            addr: &addr,
            task_id: spec.task_id,
            agent: spec.agent,
            port: None,
            // Resume doesn't re-pin the review recipe/port (it replays the resume
            // prompt, not the dispatch recipe), so there's no wrapped serve line to
            // track here. The old server is still reaped: step 3's
            // `kill_workspace_pane` runs `stop_review_server` before relaunch.
            review_pgid_file: None,
            conversation,
            prompt: &prompt,
        })
    };
    let launched = launch(conversation).and_then(|launched| match launched {
        Launched::Up => Ok(()),
        // A quit that came in meanwhile stops the second launch.
        Launched::Refused if cancel.is_cancelled() => Err(cancelled_launch(spec.task_id, &spec.workspace.name)),
        // The new conversation can't be refused.
        Launched::Refused => launch(Conversation::Lost("refused")).map(|_| ()),
    });
    launched.inspect_err(|_| {
        restore_session_handoff(&spec.project.name, &spec.workspace.name, spec.task_id, session_handoff.as_ref())
    })?;

    Ok(addr)
}

/// Inputs to [`deploy_and_spawn`] — the shared spawn tail for the dispatch
/// path ([`start_workspace_on_task`] / [`resume_workspace_on_task`]).
struct SpawnArgs<'a> {
    project: &'a Project,
    workspace: &'a WorkspaceSpec,
    runner: &'a shelbi_core::AgentRunnerSpec,
    /// Permission mode already clamped to the project ceiling (see
    /// [`resolve_workspace_launch`]), or `None` when nothing is configured and
    /// shelbi should pass no `--permission-mode`. Threaded here rather than
    /// re-read from `project.workspace_permissions_mode` so an agent's tighter
    /// request reaches the launch command.
    permission_mode: Option<&'a str>,
    host: &'a Host,
    /// Where the agent works ([`WorkspaceDir::cwd`]), which is where its
    /// runner's settings, hooks and skills are deployed, and the workspace's
    /// own directory.
    dir: &'a WorkspaceDir,
    addr: &'a SessionTarget,
    task_id: &'a str,
    /// Agent whose context is deployed + wired as the runner's system
    /// prompt. `None` skips the agent-context deploy (embed tests).
    agent: Option<&'a str>,
    /// Injected as `PORT` into the pane env when `Some`. Currently always
    /// `None` on the dispatch path; retained so the pane-launch plumbing can
    /// export a slot-derived port without a signature change.
    port: Option<u16>,
    /// Injected as `SHELBI_REVIEW_PGID_FILE` into the pane env when `Some` — the
    /// hub-side path the `shelbi __review-serve` wrapper records the review
    /// server's pgid to. `Some` only for a local review slot (the sole case the
    /// serve line is rendered wrapped). `None` elsewhere, so the local launch
    /// path simply omits the var.
    review_pgid_file: Option<&'a str>,
    /// Whether the pane comes back to the conversation it had
    /// ([`Conversation::Resume`], a `shelbi issue resume`) or starts a new one.
    conversation: Conversation,
    prompt: &'a str,
}

/// REPL-only non-Claude runners do not have a pane-chrome readiness parser
/// Shelbi can trust. Give their TUI a short, conservative startup window
/// before using the shared split text/Enter delivery path. Claude keeps its
/// stronger structural readiness probe below.
const NON_CLAUDE_PASTE_STARTUP_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);

/// How long a resumed runner whose screen Shelbi can't read has to end because
/// it found no conversation to bring back.
const REFUSAL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How [`deploy_and_spawn`] ended, short of an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launched {
    /// The agent is up with its prompt.
    Up,
    /// The runner ended at once, without the conversation it was asked to bring
    /// back ([`session_plan::refused`]). Only a resume can be.
    Refused,
}

/// Steps 2–7 shared by both dispatch paths: deploy the agent's settings +
/// context, reset the pane, launch the runner, wait for the input box, send
/// `prompt`, and confirm submission. Returns [`Launched::Up`] once submission is
/// confirmed; a readiness timeout or lost prompt records an actionable
/// dispatch event and returns `Err`, so the caller can leave the task put
/// for a retry.
fn deploy_and_spawn(a: SpawnArgs<'_>) -> Result<Launched> {
    let resume = a.conversation.resume().is_some();
    let agent_dir = AgentDir::of(a.project, a.dir);
    let worktree = agent_dir.path();
    // The folder workspace's own directory, when the agent works in the
    // project's folder instead: its messages live there, and its hooks are
    // pointed at it (`SHELBI_WORKSPACE_DIR`).
    let scratch = a.dir.folder().map(|_| a.dir.own().path());

    // 1. Refuse to launch a new agent when the daemon has lost its macOS login
    //    session (or is moving into it this moment): every session spawned from that dead bootstrap context
    //    inherits broken DNS, user lookups, and a stale SSH agent, so starting
    //    one does more harm than leaving the task put for a retry. The daemon's
    //    session-health monitor flips this gate and discloses the condition on
    //    `events.log` + the TUI banner; the task stays where it is until the
    //    session recovers (or the operator reopens). See
    //    `shelbi_orchestrator::session_guard`.
    if crate::session_guard::spawning_blocked() {
        let why = shelbi_state::read_session_lost().map_or(
            "the hub daemon isn't in the macOS login session",
            |r| r.banner(),
        );
        return Err(Error::Other(format!(
            "refusing to spawn `{}` for task `{}`: {why}",
            a.workspace.name, a.task_id,
        )));
    }

    // 2. Self-heal Shelbi's hook wiring in `.claude/settings.local.json` —
    //    Claude Code's local, gitignored scope, which merges *additively* with
    //    any committed `.claude/settings.json` so the user's hooks and Shelbi's
    //    both run. We no longer clobber `settings.json` on every dispatch (that
    //    silently overwrote committed project settings); instead we re-run the
    //    same add-time wiring so a worktree that lost the block (a reset/pruned
    //    slot, one materialized by an older shelbi, or a Claude permission-save
    //    that rewrote the file and dropped the hooks) is re-wired before the
    //    session starts. Only Claude reads this file — codex and other polling
    //    runners skip it entirely, so their dispatch path is unaffected. A
    //    parseable user-authored `settings.local.json` is self-healed in place
    //    (Shelbi's hooks merged in additively, user content preserved); only a
    //    shape we can't reason about (unparseable, non-object root, odd `hooks`)
    //    records an orchestrator merge-request and aborts the dispatch so a
    //    human/orchestrator resolves it (see `wire_settings_local`).
    if shelbi_agent::RunnerAdapter::for_spec(a.runner).is_claude() {
        let block = render_workspace_settings_preferring_agent(a.project, a.agent)?;
        match wire_settings_local(a.host, agent_dir, &a.workspace.name, &block)? {
            SettingsWireResult::Wired => {}
            SettingsWireResult::SelfHealed => disclose_settings_selfheal(&a.workspace.name),
            SettingsWireResult::MergeRequired { message } => {
                append_dispatch_status(
                    &a.project.name,
                    a.task_id,
                    &a.workspace.name,
                    "settings-merge-required",
                    "file=.claude/settings.local.json reason=user-authored-settings-needs-hook-merge",
                );
                return Err(Error::Other(message));
            }
        }
    }
    deploy_runner_hooks(a.host, worktree)?;
    // OpenCode reaches the same hook scripts through Shelbi's plugin, which
    // its config layer (written below, once the agent context is staged)
    // loads from `.shelbi/opencode/plugins/shelbi/`.
    let opencode = shelbi_agent::RunnerAdapter::for_spec(a.runner).is_opencode();
    // An agent whose settings deny Claude's edit tools (the review agent's
    // no-edit posture) gets the same deny on the runners that never read those
    // settings (OpenCode, Pi, Grok, Antigravity). Decided before the old pane
    // is reset, so a launch the deny can't be added to is refused with the
    // slot as it was.
    let deny_edits = shelbi_agent::RunnerAdapter::for_spec(a.runner).edit_deny()
        == shelbi_agent::EditDeny::LaunchFlags
        && shelbi_state::settings_deny_edits(&render_workspace_settings_preferring_agent(a.project, a.agent)?);
    let runner = shelbi_agent::with_edits_denied(a.runner, deny_edits).map_err(|e| {
        Error::Other(format!(
            "refusing to launch `{}` on workspace `{}` for task `{}`: {e}",
            a.agent.unwrap_or("the agent"),
            a.workspace.name,
            a.task_id,
        ))
    })?;

    // Decide + record the hub→workspace message channel for THIS launch. The
    // mode is derived from the runner's verified hook health (see
    // `shelbi_agent::message_channel`), not assumed, and the event line makes
    // the choice auditable when a message goes undelivered — polling means the
    // prompt carries the pull contract; hooks means the pane pushes.
    let channel = shelbi_agent::message_channel(a.runner);
    let runner_name = std::path::Path::new(&a.runner.command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(a.runner.command.as_str());
    append_dispatch_status(
        &a.project.name,
        a.task_id,
        &a.workspace.name,
        "message-channel",
        &format!("mode={} runner={}", channel.as_str(), runner_name),
    );
    let ran = reset_session_reports(a.host, scratch.unwrap_or(worktree), a.task_id, channel);
    // Which conversation the slot's last pane ended up in, before this launch's
    // own report replaces it.
    if let Some(ran) = ran {
        let adopted = if ran.source == codex_session::REPORT_SOURCE {
            codex_session::adopt_report(&a.project.name, a.workspace, a.host, worktree, &ran)
        } else {
            ran.adopt(&a.project.name, &a.workspace.name, &a.workspace.machine)
        };
        if let Err(e) = adopted {
            tracing::warn!(workspace = %a.workspace.name, error = %e, "recording the last session's id failed");
        }
    }

    // 2b. Compose the dispatched agent's `instructions.md` (+ preamble) and
    //     mount its skills into the worktree's `.claude/` footprint. The skills
    //     directory is wiped and re-mounted from `agents/<agent>/skills/` so
    //     consecutive dispatches with different agents on the same workspace
    //     don't accumulate skills from earlier runs. Unlike the orchestrator
    //     path, a worker does NOT stage `.claude/agent-instructions.md`: the
    //     composed body is inlined at the top of the startup prompt below (see
    //     `render_startup_prompt`) so every runner receives the selected agent's
    //     charter exactly once, marked authoritative, ahead of the generated
    //     task/workflow context (task #1315). Skipped when `agent` is `None`
    //     (e.g. an embed test that exercises the spawn path without resolving an
    //     agent), which preserves the historical no-agent task prompt.
    //
    //     OpenCode is the exception: its role instructions go in at system
    //     authority, through the `instructions` of its config layer, and its
    //     skills to `.shelbi/opencode/skills/` rather than `.claude/skills/`
    //     (OpenCode reads that too, so they'd load twice). Its startup prompt
    //     then carries only the task.
    let mut opencode_context = None;
    let composed_instructions = match a.agent {
        Some(agent) if opencode => {
            opencode_context = Some(opencode::compose_and_stage_opencode_context(
                a.host,
                agent_dir,
                &a.project.name,
                agent,
            )?);
            None
        }
        Some(agent) => Some(compose_and_mount_agent_context(
            a.host,
            agent_dir,
            &a.project.name,
            agent,
        )?),
        None => None,
    };
    // The single startup prompt for this dispatch — composed agent instructions
    // (when an agent is selected) inlined ahead of the task/workflow context.
    // Both delivery paths use it: the launch-seeded file below AND the
    // paste/fallback submits, so a runner can never receive a different prompt
    // hierarchy depending on how the seed lands.
    // A conversation that already holds the instructions doesn't get them again.
    let composed_instructions = composed_instructions.filter(|_| !a.conversation.is_prompted());
    let startup_prompt = render_startup_prompt(composed_instructions.as_deref(), a.agent, a.prompt);

    let prompt_injection = effective_prompt_injection_for_spawn(a.runner, resume);
    let submit_profile = crate::submit::SubmitProfile::for_runner(a.runner);
    let launch_seed = prompt_injection.kind != PromptInjectionKind::Paste;
    let startup_prompt_rel = if launch_seed {
        deploy_startup_prompt(a.host, worktree, &startup_prompt)?;
        Some(WORKTREE_STARTUP_PROMPT_REL)
    } else {
        None
    };

    // 3. Reset the agent session — that's how we clear context. If it doesn't
    //    exist yet, this is a no-op; otherwise the next step recreates it.
    kill_workspace_pane(
        &a.project.name,
        a.host,
        a.addr,
        &a.workspace.name,
        KillReason::Redispatch,
    )?;
    // The kill only signals a local session, which reads as live under the
    // slot's name until its agent has shut down. A prompt pasted meanwhile goes
    // to that one and is lost.
    if !backend().wait_ended(a.host, a.addr, LOCAL_SESSION_END_GRACE) {
        return Err(Error::Other(format!("workspace `{}`'s previous session is still ending", a.workspace.name)));
    }

    // 4 + 5. Spawn the agent session and launch the agent.
    //
    // Both paths build the launch line the same way (so local and remote can't
    // drift): one `… exec <runner>` string through `workspace_launch_command`,
    // run under a login shell so the agent picks up the user's PATH (Homebrew,
    // asdf, nvm). `LANG=C.UTF-8` keeps every box-drawing/glyph path well-defined
    // regardless of host config.
    //
    // Local: the agent is a detached `shelbi __session` process whose child runs
    //   the launch line directly in the worktree, carrying the per-dispatch env
    //   (the `LaunchIdentity` set, `SHELBI_HUB_SOCK`, `PORT`).
    // Remote: the agent *is* a detached `shelbi __session` started over SSH, so
    //   it outlives the connection. Resolve + gate the remote binary first (a
    //   missing/incompatible one fails the dispatch naming `shelbi machine
    //   setup`), then launch the session running the `cd_launch` line, which
    //   carries the same `LaunchIdentity` env.
    let (runner, plan) =
        with_recorded_session(&a.project.name, a.workspace, a.task_id, worktree, a.conversation, &runner)?;
    // A resumed OpenCode session gets its prompt after the launch, not on the
    // command line, unless OpenCode turns out not to have it (see
    // `crate::opencode_prompt`). Any other launch is on a new session.
    let reopened = plan
        .id()
        .filter(|_| opencode && resume)
        .map(|session| (session, crate::opencode_prompt::session_state(a.host, &a.runner.command, session)))
        .filter(|(_, state)| state.may_exist());
    // OpenCode's config layer: generated from the fully resolved spec (model,
    // ceiling, edit deny) plus the staged context, and read by the launch.
    // A clean slate for the observation record and the runner's own state
    // report: the new pane's plugin reports in (or doesn't) after the spawn
    // below, and a report from the pane this one replaces mustn't speak for it.
    let _ = shelbi_state::clear_observation_degraded(&a.project.name, &a.workspace.name);
    let _ = shelbi_state::clear_runner_state(&a.project.name, &a.workspace.name);
    if opencode {
        opencode::deploy_opencode_layer(opencode::OpenCodeLayerArgs {
            host: a.host,
            dir: agent_dir,
            runner: &shelbi_agent::with_permission_mode(&runner, a.permission_mode),
            agent: a.agent.zip(opencode_context.as_ref()),
            project: &a.project.name,
            task_id: a.task_id,
            workspace: &a.workspace.name,
        })?;
    }
    let launch = workspace_launch_command_with_layer(
        &runner,
        a.permission_mode,
        &plan,
        startup_prompt_rel.filter(|_| reopened.is_none()),
        opencode.then_some(OPENCODE_CONFIG_REL),
    );
    let spawned_at = chrono::Utc::now();
    let identity = shelbi_state::session_identity::issue_session(
        &a.project.name,
        &a.workspace.name,
        Some(a.task_id),
        a.agent,
    )?;
    let identity_file = a.dir.own().path().join(HUB_IDENTITY_REL);
    let spawn = || -> Result<()> {
        crate::takeover::write_private(a.host, &identity_file, identity.reveal())
            .map_err(|e| Error::Other(format!("giving workspace `{}` its hub identity: {e}", a.workspace.name)))?;
        match a.host {
            Host::Local => {
                let hub_sock = shelbi_state::hub_socket_path()
                    .map_err(|e| Error::Other(format!("resolving hub socket path: {e}")))?;
                let spec = LocalDispatchArgs {
                    target: a.addr,
                    workspace: &a.workspace.name,
                    task_id: a.task_id,
                    agent: a.agent,
                    project: &a.project.name,
                    hub_sock: &hub_sock.to_string_lossy(),
                    worktree,
                    scratch,
                    launch: &launch,
                    port: a.port,
                    review_pgid_file: a.review_pgid_file,
                    hub_identity: Some(&identity_file),
                };
                backend().spawn_local_pane(a.host, spec).map_err(|e| {
                    Error::Other(format!(
                        "session startup failure for workspace `{}` using {} runner `{}`: {e}",
                        a.workspace.name,
                        runner_label(&a.runner.command),
                        a.runner.command,
                    ))
                })?;
            }
            Host::Ssh { .. } => {
                let pin = a.project.machine(&a.workspace.machine).and_then(|m| m.forward);
                let identity = LaunchIdentity {
                    project: &a.project.name,
                    workspace: &a.workspace.name,
                    task_id: a.task_id,
                    agent: a.agent,
                    hub_identity: Some(&identity_file),
                };
                let cd_launch = remote_cd_launch(a.host, pin, &identity, worktree, &launch, a.port);
                let bin = crate::remote_session::resolve_remote_bin(&a.workspace.machine).map_err(
                    |e| Error::Other(format!("remote dispatch for workspace `{}`: {e}", a.workspace.name)),
                )?;
                let spec = crate::remote_session::remote_launch_spec(
                    crate::session_process_backend::session_name(a.addr),
                    worktree.to_path_buf(),
                    Some(a.task_id.to_string()),
                    cd_launch,
                );
                crate::remote_session::spawn_remote_session(a.host, &bin, &spec).map_err(|e| {
                    Error::Other(format!(
                        "remote session startup failure for workspace `{}` using {} runner `{}`: {e}",
                        a.workspace.name,
                        runner_label(&a.runner.command),
                        a.runner.command,
                    ))
                })?;
            }
        }
        Ok(())
    };
    if let Err(e) = spawn() {
        end_hub_identity(&a.project.name, &a.workspace.name);
        return Err(e);
    }
    // Best-effort: one that can't be seen yet is tied to its session by the
    // first request it makes (`crate::hub_caller`).
    if let crate::session_backend::SlotSession::Live(id) = backend().slot_session(a.host, a.addr) {
        if let Err(e) = shelbi_state::session_identity::bind_session(identity.reveal(), &id) {
            tracing::warn!(workspace = %a.workspace.name, error = %e, "tying the session's hub identity to it failed");
        }
    }

    // Stamp the pane's launch time now that it exists. The poller's orphan
    // reaper reads it to hold a launch-age grace over a still-settling slot, so
    // a dispatch whose card is briefly rolled back (a CLI launch timeout) or
    // racing a stale remote-board snapshot is never reaped out from under a live
    // worker. Best-effort: a stamp failure only forfeits that grace for this
    // slot, never the launch itself.
    let _ = stamp_launch_epoch(a.host, a.addr);

    // OpenCode's plugin is its state channel: wait for its beacon, and fall
    // back to reading the pane's dialogs (reported as degraded) without it.
    let plugin_up = opencode
        && opencode::observe_opencode_plugin(
            a.host,
            worktree,
            &a.project.name,
            a.task_id,
            &a.workspace.name,
            OPENCODE_PLUGIN_BEACON_WAIT,
        );

    // The pane came up on the conversation it was launched on.
    let confirm_session = || {
        let Some(id) = plan.id() else { return };
        if let Err(e) = shelbi_state::confirm_agent_session(&a.project.name, &a.workspace.name, a.task_id, id) {
            tracing::warn!(workspace = %a.workspace.name, error = %e, "confirming the agent session failed");
        }
    };

    let refused = || session_plan::refused(a.host, a.addr, &plan, spawned_at);

    if let Some((session, before)) = &reopened {
        let pane = crate::opencode_prompt::ReopenedPane {
            host: a.host,
            addr: a.addr,
            workdir: worktree,
            command: &a.runner.command,
            session,
            before,
            plugin_up,
        };
        let outcome = crate::opencode_prompt::deliver(&pane, &startup_prompt);
        if matches!(outcome, crate::opencode_prompt::FirstPrompt::Started { .. }) {
            confirm_session();
        }
        return finish_reopened_delivery(&a.project.name, a.addr, a.task_id, &a.workspace.name, outcome)
            .map(|()| Launched::Up);
    }

    if launch_seed {
        // The pane was just killed + recreated (step 3), so it carries no
        // scrollback from a prior run — any busy signal is genuinely this
        // dispatch. The prompt was seeded via the launch command itself
        // (positional arg / flag-file / stdin), NOT typed into the input box,
        // so this pass is verify-only (nothing to deliver).
        let baseline = crate::submit::PaneBaseline::fresh(submit_profile);

        // A delivery-only runner exposes no pane chrome to verify; the shared
        // split delivery already ran through the launch command, so record it
        // as explicitly unverified (the same verdict the paste path gives these
        // runners) rather than demand a busy signal we cannot read.
        if !submit_profile.has_ui_verifier() {
            if plan == SessionPlan::Legacy && !a.host.is_ssh() {
                let deadline = std::time::Instant::now() + REFUSAL_WAIT;
                while std::time::Instant::now() < deadline {
                    if refused() {
                        return Ok(Launched::Refused);
                    }
                    std::thread::sleep(crate::ready::READY_POLL_INTERVAL);
                }
            }
            append_dispatch_status(
                &a.project.name,
                a.task_id,
                &a.workspace.name,
                "unverified",
                "verification_unsupported",
            );
            return Ok(Launched::Up);
        }

        // Confirm the seed ONLY on a positive busy signal. Crucially we do NOT
        // accept a cleared/empty input box here: the seed was never typed into
        // the box, so an idle empty box (claude sitting at `Ctx 0`) trivially
        // "doesn't hold our text" and would false-confirm a seed that never
        // submitted — the recurring submission-race bug (observed 2026-07-15
        // re-dispatching to bravo: the pane sat idle at an empty prompt while
        // the board read `in_progress`). `verify_seeded` leans only on the
        // `shelbi:working` title marker / active-processing footer.
        if crate::submit::verify_seeded(a.host, a.addr, &baseline, crate::ready::READY_TIMEOUT, refused) {
            confirm_session();
            append_dispatch_status(
                &a.project.name,
                a.task_id,
                &a.workspace.name,
                "confirmed",
                "seed_busy_observed",
            );
            return Ok(Launched::Up);
        }
        if refused() {
            return Ok(Launched::Refused);
        }

        // The seed did not drive the pane busy. Fall back to a readiness-gated
        // typed paste of the same prompt: wait for the input box, then type +
        // verified-submit into it. Its cleared-box signal IS trustworthy here
        // because we type the text into the box, and `send_verified`'s single
        // retry Enter bounds the attempts. Only claude exposes the readiness
        // parser this fallback needs.
        if shelbi_agent::RunnerAdapter::for_spec(a.runner).needs_claude_readiness_probe()
            && crate::ready::wait_for_claude_ready(a.host, a.addr, crate::ready::READY_TIMEOUT)?
        {
            confirm_session();
            match crate::submit::send_verified(a.host, a.addr, &startup_prompt, &baseline)? {
                crate::submit::SubmitStatus::Submitted { detail } => {
                    append_dispatch_status(
                        &a.project.name,
                        a.task_id,
                        &a.workspace.name,
                        "confirmed",
                        detail,
                    );
                    return Ok(Launched::Up);
                }
                crate::submit::SubmitStatus::DeliveredUnverified { detail } => {
                    append_dispatch_status(
                        &a.project.name,
                        a.task_id,
                        &a.workspace.name,
                        "unverified",
                        detail,
                    );
                    return Ok(Launched::Up);
                }
                // No submission signal even after the paste + retry Enter — fall
                // through to the terminal stuck event below.
                crate::submit::SubmitStatus::EligibilityRevoked
                | crate::submit::SubmitStatus::StillInBox
                | crate::submit::SubmitStatus::Unconfirmed => {}
            }
        }

        // Seed never went busy and the paste fallback did not submit either.
        // Emit a visible `status=stuck` event (not a false `confirmed`) so the
        // orchestrator and `shelbi events tail` see the stall, and fail loudly
        // so the caller leaves the task in its ready-category column for a
        // clean retry.
        append_dispatch_status(
            &a.project.name,
            a.task_id,
            &a.workspace.name,
            "stuck",
            "no_busy_signal_after_seed_and_paste",
        );
        return Err(Error::Other(format!(
            "dispatch to {} was not confirmed — the launch-seeded prompt never \
             drove the pane busy and the readiness-gated paste fallback did not \
             submit either. Dispatch aborted so the task stays put for retry; \
             check the workspace pane.",
            a.addr.label(),
        )));
    }

    // 6. For Claude, wait until the session is live and its input box is
    //    structurally ready before typing the prompt. A fixed sleep is
    //    fragile: Claude's boot time varies with load, and on a
    //    freshly-created worktree it may interpose a "trust this folder"
    //    dialog first (which `wait_for_claude_ready` auto-confirms). Other
    //    runners must not be inspected with this Claude-specific parser;
    //    explicit `paste` runners use the conservative startup settle above,
    //    then the shared delivery-only submit profile.
    //
    //    If the probe times out we do NOT fire-and-forget. Typing into a
    //    not-yet-ready UI silently drops the whole prompt: the keystrokes land
    //    nowhere and claude sits at a fresh idle box, yet the old code sent
    //    anyway and the caller then marked the task `in_progress` — stranding a
    //    dead workspace "active" forever with no prompt (observed 2026-07-02 on
    //    alpha). Instead we abort the dispatch cleanly: record an actionable
    //    `status=stalled` event and return an error so the caller leaves the
    //    task in its ready-category column for a clean retry.
    //
    //    The spawn above returns once the session process is started, not once
    //    it is bound, so a delivery can still find "no live session" while the
    //    launch settles. That is retried (re-waiting for readiness) until the
    //    shared deadline rather than failing the launch — the reopen resume
    //    sent its `--continue` prompt ~100ms after the spawn, lost it to "no
    //    live session", and left four workers idle at their prompts with the
    //    board reading them `working` (`reopen-dev-resume-races-launch`).
    let deadline = std::time::Instant::now() + crate::ready::READY_TIMEOUT;
    let uses_claude_ui = submit_profile.uses_claude_ui();
    if !uses_claude_ui {
        std::thread::sleep(NON_CLAUDE_PASTE_STARTUP_SETTLE);
    }
    let outcome = deliver_when_live(
        deadline,
        crate::ready::READY_POLL_INTERVAL,
        |left| {
            if uses_claude_ui {
                crate::ready::wait_for_claude_ready_unless(a.host, a.addr, left, refused).inspect(|ready| {
                    if *ready {
                        confirm_session();
                    }
                })
            } else {
                Ok(true)
            }
        },
        || backend().probe(a.host, a.addr, None).is_alive(),
        || {
            // Baseline the pane's pre-delivery state BEFORE we deliver the
            // prompt. On a claude `--continue` resume the pane replays the
            // prior conversation into the scrollback — token-usage footers
            // (`… ↑ 3.2k tokens)`) and all — so the busy probe would read that
            // replay as "busy" and false-confirm a prompt whose Enter was
            // actually dropped (the workspace then sits idle at Ctx 0 while the
            // board shows `in_progress`; observed 2026-07-09 on bravo after a
            // `task resume`). The baseline tells the verifier which signals
            // predate this delivery so it can suppress them and rely on the
            // reliable ones (title flipping to `shelbi:working` / input box
            // clearing). Re-captured per attempt: a retry lands in a session
            // that was not live for the previous one.
            let baseline = crate::submit::PaneBaseline::capture(a.host, a.addr, submit_profile);
            // 7. Deliver the prompt and verify it actually got submitted, not
            //    just typed into the input box — `crate::submit::send_verified`
            //    sends the text, settles, sends Enter as a separate key event,
            //    and polls for a submit signal (retrying the Enter once if the
            //    prompt is visibly parked in the box).
            crate::submit::send_verified(a.host, a.addr, &startup_prompt, &baseline)
        },
    );
    if matches!(outcome, LiveDelivery::NotReady | LiveDelivery::Unreachable { .. }) && refused() {
        return Ok(Launched::Refused);
    }
    finish_live_delivery(&a.project.name, a.addr, a.task_id, &a.workspace.name, outcome).map(|()| Launched::Up)
}

/// [`finish_live_delivery`] for a resumed OpenCode session: `confirmed` when
/// its prompt went in, else `stalled` and an error.
fn finish_reopened_delivery(
    project: &str,
    addr: &SessionTarget,
    task_id: &str,
    workspace: &str,
    outcome: crate::opencode_prompt::FirstPrompt,
) -> Result<()> {
    match outcome {
        crate::opencode_prompt::FirstPrompt::Started { detail } => {
            append_dispatch_status(project, task_id, workspace, "confirmed", &detail);
            Ok(())
        }
        crate::opencode_prompt::FirstPrompt::Undelivered { detail, why } => {
            append_dispatch_status(project, task_id, workspace, "stalled", detail);
            Err(Error::Other(format!(
                "OpenCode reopened its session on {} but didn't get its prompt: {why}. The agent is \
                 sitting idle; check the workspace pane, then resume the task again.",
                addr.label(),
            )))
        }
    }
}

/// Record how a launch's prompt delivery ended and turn it into the dispatch
/// result: a submitted (or explicitly unverified) prompt is `Ok`; anything
/// else records `status=stalled` — the event the orchestrator's heartbeat
/// sweep keys on — and returns an error so the caller leaves the task put. A
/// resume that comes up idle without its prompt is therefore a visible stall,
/// never a silent `working` slot that isn't working.
fn finish_live_delivery(
    project: &str,
    addr: &SessionTarget,
    task_id: &str,
    workspace: &str,
    outcome: LiveDelivery,
) -> Result<()> {
    let (detail, why) = match outcome {
        // If no submission signal ever lands, the prompt is lost — do not mark
        // the task active. `record_dispatch_submit` records a `status=stalled`
        // dispatch event; we then return an error so the caller leaves the task
        // in its ready-category column, exactly like a readiness timeout,
        // instead of moving it to `in_progress` on a workspace that never got
        // the prompt.
        LiveDelivery::Delivered(status) => {
            if !record_dispatch_submit(project, addr, task_id, workspace, status) {
                return Err(Error::Other(format!(
                    "prompt was not accepted on {} — no submission signal after a retry \
                     Enter. Dispatch aborted so the task stays put for retry; check the \
                     workspace pane.",
                    addr.label(),
                )));
            }
            return Ok(());
        }
        LiveDelivery::NotReady => (
            "readiness_timeout",
            format!(
                "claude readiness probe timed out after {}s on {} — dispatch aborted, \
                 prompt NOT sent so the task stays put for retry. Check the workspace \
                 pane, then re-run the dispatch.",
                crate::ready::READY_TIMEOUT.as_secs(),
                addr.label(),
            ),
        ),
        LiveDelivery::Unreachable { last_error } => (
            "session_unreachable",
            format!(
                "no live session on {} within {}s of launch — dispatch aborted, prompt \
                 NOT sent so the task stays put for retry{}. Check the workspace pane, \
                 then re-run the dispatch.",
                addr.label(),
                crate::ready::READY_TIMEOUT.as_secs(),
                last_error.map(|e| format!(" (last delivery error: {e})")).unwrap_or_default(),
            ),
        ),
        LiveDelivery::Failed(e) => (
            "delivery_failed",
            format!(
                "delivering the prompt to {} failed: {e} — dispatch aborted so the task \
                 stays put for retry; check the workspace pane.",
                addr.label(),
            ),
        ),
    };
    append_dispatch_status(project, task_id, workspace, "stalled", detail);
    Err(Error::Other(why))
}

/// How [`deliver_when_live`] ended.
#[derive(Debug)]
enum LiveDelivery {
    /// The prompt was delivered into a live, ready session; carries the
    /// submit verifier's verdict.
    Delivered(crate::submit::SubmitStatus),
    /// The session was live by the deadline but never showed a ready input
    /// box (a hung boot, an unknown modal).
    NotReady,
    /// No live session by the deadline: the launch never came up (or never
    /// bound its socket). Carries the last delivery error when an attempt
    /// raced the launch.
    Unreachable { last_error: Option<String> },
    /// Delivery into a live session failed outright — not the launch race, so
    /// not retried.
    Failed(String),
}

/// Deliver a launch's startup prompt only once the session is live and ready,
/// retrying while the launch is still settling, until `deadline`.
///
/// Each attempt first waits for readiness (`wait_ready`, handed the time left
/// before `deadline`), then delivers. A readiness wait or a delivery that
/// errors while the session is **not** live is the launch race — the spawn
/// returned before the session bound its socket, or a stale same-named session
/// was read — so it sleeps `poll` and tries again rather than failing the
/// launch. An error against a live session is a real failure and returns at
/// once. The pane reads, liveness probe, and delivery are injected so the
/// retry rules are unit-testable without a live session.
fn deliver_when_live(
    deadline: std::time::Instant,
    poll: std::time::Duration,
    mut wait_ready: impl FnMut(std::time::Duration) -> Result<bool>,
    mut is_live: impl FnMut() -> bool,
    mut deliver: impl FnMut() -> Result<crate::submit::SubmitStatus>,
) -> LiveDelivery {
    let mut last_error: Option<String> = None;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return if is_live() {
                LiveDelivery::NotReady
            } else {
                LiveDelivery::Unreachable { last_error }
            };
        }
        let attempt = match wait_ready(left) {
            Ok(true) => deliver().map(LiveDelivery::Delivered),
            Ok(false) => {
                return if is_live() {
                    LiveDelivery::NotReady
                } else {
                    LiveDelivery::Unreachable { last_error }
                };
            }
            Err(e) => Err(e),
        };
        match attempt {
            Ok(done) => return done,
            Err(e) if !is_live() => {
                last_error = Some(e.to_string());
                std::thread::sleep(poll.min(deadline.saturating_duration_since(std::time::Instant::now())));
            }
            Err(e) => return LiveDelivery::Failed(e.to_string()),
        }
    }
}

/// Map a verified-submit verdict onto the dispatch ledger: record the
/// `dispatch … status=confirmed/unverified/stalled` event (so `shelbi events
/// tail` and the orchestrator see it) and report whether the dispatch may
/// proceed. An unsupported runner probe is accepted as explicitly unverified:
/// the shared split text/Enter delivery ran, but Shelbi did not apply Claude's
/// pane parser to an unrelated TUI. The submit probing itself lives in
/// [`crate::submit`] — the same primitive every other pane-injection path
/// (`shelbi send`, supervision re-injection) routes through.
///
/// Both non-submitted verdicts collapse to the long-standing
/// `stalled detail=no_busy_signal_after_retry` event, which orchestrator
/// reaction rules already key on: whether the prompt is visibly parked in
/// the box or simply unproven, the dispatch must not mark the task active.
fn record_dispatch_submit(
    project: &str,
    addr: &SessionTarget,
    task_id: &str,
    workspace: &str,
    status: crate::submit::SubmitStatus,
) -> bool {
    match status {
        crate::submit::SubmitStatus::Submitted { detail } => {
            append_dispatch_status(project, task_id, workspace, "confirmed", detail);
            true
        }
        crate::submit::SubmitStatus::DeliveredUnverified { detail } => {
            append_dispatch_status(project, task_id, workspace, "unverified", detail);
            true
        }
        crate::submit::SubmitStatus::EligibilityRevoked
        | crate::submit::SubmitStatus::StillInBox
        | crate::submit::SubmitStatus::Unconfirmed => {
            eprintln!(
                "shelbi: dispatched prompt to {} but no submission signal appeared \
                 after a retry Enter — dispatch stalled; leaving the task unmoved",
                addr.label(),
            );
            append_dispatch_status(
                project,
                task_id,
                workspace,
                "stalled",
                "no_busy_signal_after_retry",
            );
            false
        }
    }
}

/// Outcome of one auto-resume nudge on a usage-limit-stalled pane. Every
/// variant is a normal, recorded result — only transport errors surface as
/// `Err` from [`resume_limit_stalled_pane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitResumeOutcome {
    /// The resume prompt was delivered and provably submitted.
    Submitted,
    /// The pane is no longer on the limit banner (or is actively working) —
    /// someone already resumed it, so we touched nothing.
    SkippedBannerGone,
    /// A newer structurally valid banner replaced the scheduled incident.
    SkippedIncidentChanged,
    /// The workspace no longer owns the scheduled active Claude task.
    SkippedIneligible,
    /// The limit modal never gave way to a ready input box — the window
    /// likely hasn't actually reset yet. Nothing was typed.
    InputNotReady,
    /// The modal disappeared without exposing a ready input box.
    DeliveryUncertain,
    /// Ownership changed while the delivered prompt was still parked, so
    /// the guarded shared submit primitive withheld its retry Enter.
    PromptParkedIneligible,
    /// The prompt was typed but no submission signal appeared even after the
    /// retry Enter — it may be sitting unsubmitted in the input box.
    SubmitUnconfirmed,
}

/// Nudge a worker pane stalled on claude's usage/session-limit modal back to
/// work, once its limit window has reset. Called by the hub poller when a
/// scheduled resume comes due (see the poller's limit-resume state machine).
///
/// The sequence mirrors what a human does at the pane, wrapped in the same
/// safeguards the dispatch path uses:
///
/// 1. Re-verify the exact scheduled stall on a fresh capture. A missing or
///    different current banner means a manual resume or newer incident beat
///    us. Check `is_eligible` immediately before the first pane mutation.
/// 2. Enter selects the modal's default option (`Stop and wait for limit to
///    reset`), which returns claude to its input box once the window has
///    reset; then wait for readiness exactly like dispatch does.
/// 3. Re-check `is_eligible` after readiness and immediately before delivery.
/// 4. Deliver `prompt` and verify it provably submitted (title marker, busy
///    signal, or the input box clearing — with one retry Enter), via the
///    guarded form of the same [`crate::submit::send_verified`] primitive
///    dispatch uses. Its pre-delivery baseline suppresses stale busy signals
///    from the prior conversation's scrollback, and its guard is re-checked
///    before a retry Enter.
pub fn resume_limit_stalled_pane<F>(
    host: &Host,
    addr: &SessionTarget,
    expected_stall: &crate::ready::UsageLimitStall,
    prompt: &str,
    is_eligible: F,
) -> Result<LimitResumeOutcome>
where
    F: Fn() -> bool,
{
    let target = addr.clone();
    let screen = backend().snapshot(host, &target)?;
    match classify_limit_resume_screen(&screen, expected_stall) {
        LimitResumeScreen::ExpectedIncident => {}
        LimitResumeScreen::BannerGone => return Ok(LimitResumeOutcome::SkippedBannerGone),
        LimitResumeScreen::IncidentChanged => {
            return Ok(LimitResumeOutcome::SkippedIncidentChanged);
        }
    }
    if !is_eligible() {
        return Ok(LimitResumeOutcome::SkippedIneligible);
    }
    backend().send_enter(host, &target)?;
    if !crate::ready::wait_for_claude_ready(host, addr, crate::ready::READY_TIMEOUT)? {
        let after_wait = backend().snapshot(host, &target)?;
        return Ok(
            if classify_limit_resume_screen(&after_wait, expected_stall)
                == LimitResumeScreen::ExpectedIncident
            {
                LimitResumeOutcome::InputNotReady
            } else {
                LimitResumeOutcome::DeliveryUncertain
            },
        );
    }
    let baseline =
        crate::submit::PaneBaseline::capture(host, addr, crate::submit::SubmitProfile::ClaudeUi);
    if !is_eligible() {
        return Ok(LimitResumeOutcome::SkippedIneligible);
    }
    match crate::submit::send_verified_guarded(host, addr, prompt, &baseline, is_eligible)? {
        crate::submit::SubmitStatus::Submitted { .. } => Ok(LimitResumeOutcome::Submitted),
        crate::submit::SubmitStatus::EligibilityRevoked => {
            Ok(LimitResumeOutcome::PromptParkedIneligible)
        }
        crate::submit::SubmitStatus::DeliveredUnverified { .. }
        | crate::submit::SubmitStatus::StillInBox
        | crate::submit::SubmitStatus::Unconfirmed => Ok(LimitResumeOutcome::SubmitUnconfirmed),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitResumeScreen {
    ExpectedIncident,
    BannerGone,
    IncidentChanged,
}

fn classify_limit_resume_screen(
    screen: &str,
    expected_stall: &crate::ready::UsageLimitStall,
) -> LimitResumeScreen {
    match crate::ready::detect_usage_limit(screen) {
        None => LimitResumeScreen::BannerGone,
        // The incident is its banner and reset; the display-only fields
        // (the limit's name) don't make a different incident.
        Some(current)
            if current.banner == expected_stall.banner && current.reset == expected_stall.reset =>
        {
            LimitResumeScreen::ExpectedIncident
        }
        Some(_) => LimitResumeScreen::IncidentChanged,
    }
}

/// Start what the pane reports about its session from a known state, and return
/// which conversation the last pane here reported running
/// ([`session_plan::AGENT_SESSION_REL`]), which this removes.
///
/// The `<task>.session` beacon is what `shelbi message` reads to decide whether
/// anything will take a message.
/// A hooks runner gets no beacon until its SessionStart hook writes one, so the
/// previous session's can't vouch for this launch. A polling runner has no hook
/// to write one, so dispatch records that it polls, and the CLI goes by whether
/// its pane is alive.
///
/// Best effort, like the channel event above: on failure a message may be
/// reported undeliverable, which the sender sees, and the launch is unaffected.
fn reset_session_reports(
    host: &Host,
    worktree: &Path,
    task_id: &str,
    channel: shelbi_agent::MessageChannel,
) -> Option<session_plan::Ran> {
    let beacon = match channel {
        shelbi_agent::MessageChannel::Hooks => r#"rm -f "$1/$2.session""#,
        shelbi_agent::MessageChannel::Polling => {
            r#"mkdir -p "$1" && echo polling > "$1/$2.session.tmp" && mv "$1/$2.session.tmp" "$1/$2.session""#
        }
    };
    let script = format!(r#"[ -f "$3" ] && head -n 1 "$3"; rm -f "$3"; {beacon}"#);
    let messages_dir = worktree.join(".shelbi").join("messages");
    let messages_dir = messages_dir.to_string_lossy();
    let report = worktree.join(session_plan::AGENT_SESSION_REL);
    let done = shelbi_ssh::run(host, ["sh", "-c", &script, "sh", &messages_dir, task_id, &report.to_string_lossy()]);
    match done {
        Ok(out) if out.status.success() => session_plan::Ran::parse(&String::from_utf8_lossy(&out.stdout)),
        _ => {
            tracing::warn!(task = task_id, "resetting the session's reports failed");
            None
        }
    }
}

fn append_dispatch_status(project: &str, task_id: &str, workspace: &str, status: &str, detail: &str) {
    if let Err(e) = shelbi_state::append_dispatch_event(project, task_id, workspace, status, detail)
    {
        eprintln!("shelbi: failed to record dispatch {status} in events.log: {e}");
    }
}

/// Disclose a launch/add-time self-heal of `settings.local.json` (case 4 of
/// [`wire_settings_local`]): record one `events.log` line and print a one-line
/// notice to the dispatch/add output. Shared by both wiring call sites (the
/// dispatch path here and `workspace add` in the CLI) so the disclosure is
/// identical wherever the merge happens.
///
/// The merge is safe and additive (see [`merge_shelbi_hooks_into`]), but it
/// modifies a user-facing config file — so per the project's never-silently-
/// modify-user-config principle, every such write leaves a visible trace. The
/// no-op wiring cases ([`SettingsWireResult::Wired`]) call nothing.
pub fn disclose_settings_selfheal(workspace: &str) {
    if let Err(e) = append_settings_selfheal_event(workspace) {
        eprintln!("shelbi: failed to record settings self-heal in events.log: {e}");
    }
    eprintln!("{}", settings_selfheal_notice(workspace));
}

/// The `events.log` half of [`disclose_settings_selfheal`], for a caller that
/// can't print (the desktop, through `pool_admin`). Logs a failed append
/// instead of printing it.
pub fn record_settings_selfheal(workspace: &str) {
    if let Err(e) = append_settings_selfheal_event(workspace) {
        tracing::warn!(workspace, error = %e, "failed to record settings self-heal in events.log");
    }
}

/// The one-line notice [`disclose_settings_selfheal`] prints.
pub fn settings_selfheal_notice(workspace: &str) -> String {
    format!(
        "shelbi: self-healed {WORKTREE_SETTINGS_LOCAL_REL} for workspace `{workspace}` \
         — merged Shelbi's hook block into your settings (user content preserved)"
    )
}

fn append_settings_selfheal_event(workspace: &str) -> shelbi_core::Result<()> {
    shelbi_state::append_settings_selfheal_event(
        workspace,
        WORKTREE_SETTINGS_LOCAL_REL,
        "hooks-merged",
    )
}

/// The minimum claude version that understands `--permission-mode auto`.
/// Older versions either silently fall back to `default` or reject the flag,
/// and the workspace pauses on every Bash prompt.
const CLAUDE_AUTO_MODE_MIN: (u32, u32, u32) = (2, 1, 83);

/// If the project wants auto-mode and the runner is claude, ensure the
/// workspace host's claude is new enough to understand it. Quiet pass-through
/// when the probe fails for unrelated reasons (claude missing from PATH,
/// weird output) — `wait_for_claude_ready` will surface a launch failure
/// downstream with a clearer signal than "version probe failed."
fn require_auto_mode_supported(
    host: &Host,
    runner: &shelbi_core::AgentRunnerSpec,
    mode: Option<&str>,
) -> Result<()> {
    if mode != Some("auto") {
        return Ok(());
    }
    // Only the `claude` CLI accepts `--permission-mode`; other runners
    // (codex etc.) reject the flag, so the version probe is meaningless
    // for them.
    if !shelbi_agent::RunnerAdapter::for_spec(runner).is_claude() {
        return Ok(());
    }
    let Some(version) = probe_claude_version(host) else {
        eprintln!(
            "shelbi: couldn't read `claude --version` on {host:?}; \
             skipping auto-mode compatibility check (claude {}+ required)",
            format_version(CLAUDE_AUTO_MODE_MIN),
        );
        return Ok(());
    };
    if version < CLAUDE_AUTO_MODE_MIN {
        return Err(Error::Other(format!(
            "claude {} on this workspace is too old for workspace_permissions_mode: auto \
             (need {}+, classifier-based auto-approval). Either upgrade claude on the \
             workspace host, or set `workspace_permissions_mode` in this project's config to \
             `acceptEdits` (auto-accept edits but still gate Bash) or `bypassPermissions` \
             (no seatbelt — auto-accept everything).",
            format_version(version),
            format_version(CLAUDE_AUTO_MODE_MIN),
        )));
    }
    Ok(())
}

/// Validate the runner shape and ensure the executable is visible from the
/// workspace host before we tear down the old pane. This turns a missing
/// `codex`/`claude` binary into an immediate dispatch error instead of a tmux
/// pane that starts, prints "command not found", and exits before Shelbi can
/// deliver the startup prompt.
fn require_runner_available(host: &Host, runner: &shelbi_core::AgentRunnerSpec) -> Result<()> {
    let command = runner.command.trim();
    if command.is_empty() {
        return Err(Error::Other(
            "invalid runner config: runner command is empty".into(),
        ));
    }
    if command.contains('\n') || command.contains('\0') {
        return Err(Error::Other(format!(
            "invalid runner config: runner command `{command:?}` contains an unsupported control character"
        )));
    }

    let script = if command.contains('/') {
        format!("test -x {}", shelbi_agent::shell_escape(command))
    } else {
        format!(
            "command -v -- {} >/dev/null",
            shelbi_agent::shell_escape(command)
        )
    };
    let out = match host {
        Host::Local => shelbi_ssh::run(host, ["sh", "-lc", &script]),
        Host::Ssh { .. } => crate::git::run_login_shell_script(host, &script),
    }
    .map_err(|e| Error::Other(format!("checking runner binary `{command}` failed: {e}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "missing {} binary: runner command `{command}` was not found on the workspace host. \
             Install it there or update this workspace's runner config.",
            runner_label(command),
        )));
    }
    Ok(())
}

/// Record this launch of `task_id` in the workspace's session ledger
/// ([`shelbi_state::begin_agent_session`]) and return the runner it launches as
/// and the conversation it runs. The ledger also feeds `status.yaml`, `shelbi
/// send`'s route and the OpenCode archive pass.
///
/// OpenCode runs on a session Shelbi names (`--session <id>`), never the
/// directory's newest one: a resume reopens this task's session on this slot,
/// any other launch starts the next one. Codex comes back on the thread that is
/// resumed (`codex resume <id> -C <cwd>`). Any other runner comes back unchanged
/// ([`workspace_launch_command_with_layer`] adds a Claude conversation's id),
/// and failing to record it doesn't stop the launch, which then runs without an
/// id.
fn with_recorded_session(
    project: &str,
    workspace: &WorkspaceSpec,
    task_id: &str,
    cwd: &Path,
    conversation: Conversation,
    runner: &shelbi_core::AgentRunnerSpec,
) -> Result<(shelbi_core::AgentRunnerSpec, SessionPlan)> {
    let adapter = shelbi_agent::RunnerAdapter::for_spec(runner);
    let mint = adapter.mints_session_ids() && !shelbi_agent::picks_own_session(runner);
    let resume = conversation.resume();
    let launch = shelbi_state::SessionLaunch {
        runner: adapter.kind(),
        command: &runner.command,
        machine: &workspace.machine,
        cwd,
        resume,
        mint,
    };
    let plan = shelbi_state::begin_agent_session(project, &workspace.name, task_id, &launch);
    if adapter.is_opencode() {
        let plan = plan?;
        let named = plan.id().map(|id| {
            let title = shelbi_core::opencode_session_title(&workspace.name, task_id);
            shelbi_agent::with_opencode_session(runner, id, &title)
        });
        return Ok((named.unwrap_or_else(|| runner.clone()), plan));
    }
    let plan = plan.unwrap_or_else(|e| {
        tracing::warn!(workspace = %workspace.name, error = %e, "recording the agent session failed");
        match resume {
            Some(_) => SessionPlan::Legacy,
            None => SessionPlan::Fresh { id: None },
        }
    });
    if mint || adapter.reports_session_ids() {
        let by_id = matches!(plan, SessionPlan::Resume { .. });
        session_plan::log_conversation((project, &workspace.name, task_id), adapter.kind(), conversation, by_id);
    }
    let runner = match &plan {
        SessionPlan::Resume { id, .. } => shelbi_agent::with_codex_resume(runner, id, cwd),
        _ => runner.clone(),
    };
    Ok((runner, plan))
}

/// Refuse to launch an OpenCode too old for Shelbi to drive (below
/// [`shelbi_core::OPENCODE_MIN_VERSION`]). On 1.x Shelbi's plugin silently
/// does nothing and `--standalone` doesn't exist, so the pane would start but
/// never report state or take messages. Probes the runner's own command on
/// the workspace host; when its version can't be read, the dispatch goes
/// ahead (a probe failure isn't evidence of an old install).
pub(crate) fn require_opencode_supported(host: &Host, runner: &shelbi_core::AgentRunnerSpec) -> Result<()> {
    if !shelbi_agent::RunnerAdapter::for_spec(runner).is_opencode() {
        return Ok(());
    }
    let command = runner.command.trim();
    let out = match host {
        Host::Local => shelbi_ssh::run(host, [command, "--version"]),
        Host::Ssh { .. } => crate::git::run_login_shell_script(
            host,
            &format!("{} --version", shelbi_agent::shell_escape(command)),
        ),
    };
    let Ok(out) = out else {
        eprintln!("shelbi: couldn't run `{command} --version` on {host:?}; skipping the OpenCode version check");
        return Ok(());
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    opencode_version_gate(&text)
}

/// [`require_opencode_supported`] for a dispatch: a refusal also records one
/// `opencode-unsupported` dispatch event, so the orchestrator sees why the
/// task didn't start.
fn refuse_unsupported_opencode(
    host: &Host,
    runner: &shelbi_core::AgentRunnerSpec,
    project: &str,
    task_id: &str,
    workspace: &str,
) -> Result<()> {
    require_opencode_supported(host, runner).inspect_err(|e| {
        let (major, minor) = shelbi_core::OPENCODE_MIN_VERSION;
        append_dispatch_status(
            project,
            task_id,
            workspace,
            "opencode-unsupported",
            &format!("min_version={major}.{minor} fix=\"opencode upgrade\" error=\"{e}\""),
        );
    })
}

/// [`require_opencode_supported`]'s verdict on `opencode --version` output.
fn opencode_version_gate(version_output: &str) -> Result<()> {
    match shelbi_core::parse_opencode_version(version_output) {
        Some((major, minor, patch)) if (major, minor) < shelbi_core::OPENCODE_MIN_VERSION => Err(Error::Other(
            shelbi_core::opencode_unsupported_message(&format!("{major}.{minor}.{patch}")),
        )),
        _ => Ok(()),
    }
}

fn runner_label(command: &str) -> &'static str {
    match shelbi_agent::RunnerAdapter::for_command(command).kind() {
        shelbi_core::RunnerKind::Claude => "Claude",
        shelbi_core::RunnerKind::Codex => "Codex",
        shelbi_core::RunnerKind::OpenCode => "OpenCode",
        shelbi_core::RunnerKind::Grok => "Grok",
        shelbi_core::RunnerKind::Antigravity => "Antigravity",
        shelbi_core::RunnerKind::Pi => "Pi",
        shelbi_core::RunnerKind::Generic => "agent runner",
    }
}

/// Run `claude --version` on `host` and parse `(major, minor, patch)` from
/// its stdout. Returns `None` on any failure — caller decides how to react.
///
/// Local: shelbi's own PATH (inherited from the user's terminal) already
/// has claude. Remote: ssh's default non-login shell strips Homebrew /
/// nvm / asdf off PATH, so we re-exec through `$SHELL -lc` to source the
/// user's login rc — same trick we use to launch the agent itself.
fn probe_claude_version(host: &Host) -> Option<(u32, u32, u32)> {
    let out = match host {
        Host::Local => shelbi_ssh::run(host, ["claude", "--version"]).ok()?,
        // Remote: reuse the canonical login-shell bootstrap. Passing a bare
        // `$SHELL` / pre-quoted `'claude --version'` argv used to work only
        // because the SSH boundary did no escaping; now that it escapes
        // (Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/process-boundaries.md F2), route through `run_login_shell_script` so `$SHELL` still
        // expands and the raw script isn't double-quoted.
        Host::Ssh { .. } => crate::git::run_login_shell_script(host, "claude --version").ok()?,
    };
    if !out.status.success() {
        return None;
    }
    parse_claude_version(&String::from_utf8_lossy(&out.stdout))
}

/// The version of the Claude Code `command` runs on `host`, asked under the login
/// shell an agent is launched with. `None` when it can't be read.
pub(crate) fn claude_command_version(host: &Host, command: &str) -> Option<(u32, u32, u32)> {
    let script = format!("{} --version", shelbi_agent::shell_escape(command));
    let deadline = std::time::Duration::from_secs(20);
    let out = crate::git::run_login_shell_script_with_deadline(host, &script, deadline).ok()?;
    // A login shell may print lines of its own.
    String::from_utf8_lossy(&out.stdout).lines().find_map(parse_claude_version)
}

/// Parse `2.1.83 (Claude Code)` (or similar) into `(2, 1, 83)`.
fn parse_claude_version(s: &str) -> Option<(u32, u32, u32)> {
    let token = s.split_whitespace().next()?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn format_version((maj, min, pat): (u32, u32, u32)) -> String {
    format!("{maj}.{min}.{pat}")
}

/// Render the workspace `settings.json` for `project`, preferring the
/// dispatched agent's per-role `agents/<role>/settings.json` over the
/// project-wide `workspace-settings.json.template` when one is present.
///
/// Per-role precedence matters because the Phase 7 message hooks
/// live in the role's settings file — a user editing
/// `agents/developer/settings.json` to add a project-specific hook
/// should see that change on the next dispatch, not silently lose it to
/// the project-wide fallback. Substitutes the legacy
/// `{{workspace_permissions_mode}}` placeholder for backwards-compat
/// with user-authored templates that still reference it.
///
/// Falls back to the project-wide template when `agent` is `None` (e.g.
/// embed tests) or when the role doesn't ship a settings.json (e.g.
/// a future codex-only role).
pub fn render_workspace_settings_preferring_agent(
    project: &shelbi_core::Project,
    agent: Option<&str>,
) -> Result<String> {
    let body = match agent {
        Some(name) => shelbi_state::load_agent_settings(&project.name, name)
            .map_err(|e| Error::Other(format!("{e}")))?,
        None => None,
    };
    // A per-agent `settings.json` written by an older shelbi references the
    // pre-rename hook paths (`.shelbi/hooks/claude.<x>`), which no longer exist
    // on disk (`<x>.sh` now) — deploying that block makes every hook fire `No
    // such file or directory`. Those files are content-refreshed only on
    // `shelbi reload`, so at dispatch time discard a stale block and fall back
    // to the current project-wide template, whose hook paths match the deployed
    // scripts. The marker never appears in the current template, so this only
    // ever drops dead debris, never a live customization.
    let body = body.filter(|b| !b.contains(shelbi_state::STALE_HOOK_COMMAND_MARKER));
    let template = match body {
        Some(b) => b,
        None => shelbi_state::render_workspace_settings(project)
            .map_err(|e| Error::Other(format!("{e}")))?,
    };
    let template = shelbi_state::apply_workspace_permissions_mode(
        &template,
        project.workspace_permissions_mode.as_deref(),
    );
    // Deploy-time migration: anchor any relative `.shelbi/hooks/…` hook command
    // against `$CLAUDE_PROJECT_DIR` so it resolves from any CWD. A relative path
    // breaks the moment the agent `cd`s out of the worktree root (`/bin/sh:
    // .shelbi/hooks/pane-working.sh: No such file or directory`), silencing the
    // pane-state title signal. Normalizing here — not just in the shipped
    // template — heals every legacy source in one place: a per-agent
    // `settings.json` or a project-wide `workspace-settings.json.template` left
    // on disk by an older shelbi still carries the relative form, and both flow
    // through this function before deploy.
    //
    // Then wrap each anchored path in shell double-quotes so a worktree path
    // containing a space (e.g. `/Users/j/To Do/…`) survives `/bin/sh`
    // word-splitting when Claude runs the hook — an unquoted `$CLAUDE_PROJECT_DIR`
    // expansion would split and fire `No such file or directory`. Ordered after
    // anchoring so both legacy relative and legacy anchored-but-unquoted sources
    // land on the quoted form; each pass is idempotent.
    Ok(quote_shelbi_hook_commands(&anchor_shelbi_hook_paths(
        &template,
    )))
}

/// Rewrite relative Shelbi hook commands (`".shelbi/hooks/…"`) to the
/// CWD-independent `"$CLAUDE_PROJECT_DIR/.shelbi/hooks/…"` form. Matches on the
/// opening quote of the JSON string value so it only touches a *relative* hook
/// path (one whose value begins with `.shelbi/hooks/`); the already-anchored
/// form has a `/` before `.shelbi/hooks/`, never a quote, so this is idempotent
/// and never double-prefixes. `.shelbi/hooks/` is Shelbi's exclusive scratch
/// namespace, so any command under it is Shelbi's own — anchoring it is strictly
/// a correctness fix and never rewrites a user-authored hook (those point
/// elsewhere, e.g. `./my-hook.sh`).
///
/// Exposed so the version-agnostic config validate-and-upgrade pass
/// (`shelbi-cli`'s `config_upgrade`) drives the *same* transform when it
/// write-back-heals a `SETTINGS_HOOK_PATH_UNANCHORED` finding — one source of
/// truth for the anchoring rule, so the deploy-time heal and the upgrade pass
/// can never disagree.
pub fn anchor_shelbi_hook_paths(settings: &str) -> String {
    settings.replace(
        "\".shelbi/hooks/",
        "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/",
    )
}

/// Wrap an anchored Shelbi hook command's path in shell double-quotes so a
/// worktree path containing a space survives `/bin/sh` word-splitting. Claude
/// Code runs each hook command through `/bin/sh`, so the unquoted value
/// `$CLAUDE_PROJECT_DIR/.shelbi/hooks/x.sh` splits on the space in a path like
/// `/Users/j/To Do/…` — the hook then fires `No such file or directory` and the
/// pane-state title / message signal is lost.
///
/// Rewrites the JSON value `"$CLAUDE_PROJECT_DIR/.shelbi/hooks/x.sh"` to
/// `"\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/x.sh\""` — the shell double-quotes are
/// literal characters *inside* the JSON string, so the parsed command Claude
/// runs is `"$CLAUDE_PROJECT_DIR/.shelbi/hooks/x.sh"` (quoted for the shell).
/// Run after [`anchor_shelbi_hook_paths`] so every Shelbi command is already in
/// the `$CLAUDE_PROJECT_DIR/…` form this matches.
///
/// Idempotent: a value already carrying the `\"` shell-quote wrapper (the
/// byte before the JSON open-quote is a backslash) is left untouched, so a
/// re-deploy never double-wraps. Scoped to Shelbi's exclusive `.shelbi/hooks/`
/// namespace — a user-authored hook pointing elsewhere is never rewritten.
///
/// Exposed so the config validate-and-upgrade pass drives the *same* transform
/// when it write-back-heals a `SETTINGS_HOOK_CMD_UNQUOTED` finding (see
/// [`anchor_shelbi_hook_paths`] for the same rationale).
pub fn quote_shelbi_hook_commands(settings: &str) -> String {
    const MARKER: &str = "$CLAUDE_PROJECT_DIR/.shelbi/hooks/";
    let bytes = settings.as_bytes();
    let mut out = String::with_capacity(settings.len() + 16);
    let mut cursor = 0usize; // byte index of the next unemitted char
    let mut search = 0usize; // where to resume scanning for the marker
    while let Some(rel) = settings[search..].find(MARKER) {
        let marker = search + rel;
        // The anchored form always places the marker immediately after the JSON
        // string's opening quote. If the preceding byte isn't that quote this
        // isn't a value we understand — skip it rather than guess.
        if marker == 0 || bytes[marker - 1] != b'"' {
            search = marker + MARKER.len();
            continue;
        }
        let open_quote = marker - 1;
        // Already wrapped? The wrapped form is `"\"$CLAUDE…`, so the byte before
        // the JSON open-quote is a backslash. Leave it alone (idempotent).
        if open_quote > 0 && bytes[open_quote - 1] == b'\\' {
            search = marker + MARKER.len();
            continue;
        }
        // Find the JSON string's closing quote: the first `"` at/after the
        // marker. A Shelbi command path carries no embedded quote, so the next
        // `"` terminates the value.
        let Some(close_rel) = settings[marker..].find('"') else {
            break; // malformed tail — leave it verbatim
        };
        let close_quote = marker + close_rel;
        // Emit up to and including the JSON open-quote, then the shell-quote
        // wrapper around the path, then the JSON close-quote.
        out.push_str(&settings[cursor..=open_quote]);
        out.push_str("\\\"");
        out.push_str(&settings[marker..close_quote]);
        out.push_str("\\\"");
        out.push('"');
        cursor = close_quote + 1;
        search = cursor;
    }
    out.push_str(&settings[cursor..]);
    out
}

/// Relative path (from the worktree root) of Claude Code's local settings
/// scope, where Shelbi wires its window-title + message hooks. This is
/// gitignored and merges *additively* with a committed `.claude/settings.json`,
/// so the user's hooks and Shelbi's both run.
pub const WORKTREE_SETTINGS_LOCAL_REL: &str = ".claude/settings.local.json";

/// The identifying marker for Shelbi's injected hooks: every command Shelbi
/// wires references a script under this worktree-relative directory. Because
/// the substring is exclusive to Shelbi's own scratch namespace, its presence
/// anywhere in a hook command is a reliable, version-stable signal that a given
/// hook is Shelbi's — even after the block has been merged into a larger
/// user-authored file. Classifiers match with `contains`, not `starts_with`,
/// because the shipped command anchors the path with a `$CLAUDE_PROJECT_DIR/`
/// prefix (so the hook resolves regardless of the agent's CWD) — the marker sits
/// mid-string there, not at the head. Refreshing the block never depends on
/// byte-for-byte template equality, so template changes across shelbi versions
/// don't misclassify.
pub(crate) const SHELBI_HOOK_COMMAND_PREFIX: &str = ".shelbi/hooks/";

/// Outcome of [`wire_settings_local`].
pub enum SettingsWireResult {
    /// The hook block is present without a user-facing config write worth
    /// disclosing: it was written into an absent file (case 1), refreshed in a
    /// Shelbi-only file (case 2), or already merged in and left untouched
    /// (case 3, a no-op). Callers pass silently.
    Wired,
    /// A user-authored `settings.local.json` was self-healed in place: Shelbi
    /// additively merged its hook block into a parseable, hook-less user file
    /// (case 4), preserving every user key. Because this modifies a user-facing
    /// config file, callers disclose it (an events.log line + a one-line
    /// notice) rather than passing silently like [`SettingsWireResult::Wired`].
    SelfHealed,
    /// A user-authored `settings.local.json` without Shelbi's block is on disk.
    /// Shelbi refuses to mechanically merge or overwrite it; `message` is the
    /// orchestrator-addressed instruction (naming the workspace + file and
    /// printing the exact hook template to merge).
    MergeRequired { message: String },
}

/// Wire Shelbi's hook block into `<worktree>/.claude/settings.local.json`
/// without ever clobbering user-authored content. Decision tree:
///
/// 1. **Absent** (the normal case — the file is gitignored, so it isn't in a
///    fresh checkout) → write Shelbi's block directly.
/// 2. **Present, Shelbi-only** (the only top-level key is `hooks` and every
///    command is Shelbi-owned) → refresh in place with the current block.
/// 3. **Present, user content that already contains Shelbi's block** (a prior
///    self-heal / orchestrator merge) → nothing to do; the hooks are wired.
/// 4. **Present, user content WITHOUT Shelbi's block, but a parseable object we
///    can additively merge into** → self-heal by merging Shelbi's hooks in,
///    preserving every user key (see [`merge_shelbi_hooks_into`]). This is the
///    common recovery case: Claude Code rewrote the file on a permission grant
///    (leaving e.g. `{ "permissions": { "allow": [...] } }`) or the worktree was
///    re-materialized, and the hook block was lost. Shelbi re-adds hooks it
///    fully owns without touching the user's content, so dispatch no longer
///    stalls on a manual merge.
/// 5. **Present, but content we can't reason about structurally** (unparseable
///    JSON, a non-object root, or a `hooks` value that isn't the expected
///    object-of-arrays) → do not touch it. Return
///    [`SettingsWireResult::MergeRequired`] carrying the orchestrator-addressed
///    merge instruction.
///
/// `shelbi_block` is the rendered hooks JSON (see
/// [`render_workspace_settings_preferring_agent`]). Only Claude Code reads this
/// file — callers gate on the runner being Claude.
pub(crate) fn wire_settings_local(
    host: &Host,
    dir: AgentDir<'_>,
    workspace_name: &str,
    shelbi_block: &str,
) -> Result<SettingsWireResult> {
    let settings_local = dir.path().join(WORKTREE_SETTINGS_LOCAL_REL);
    // In the user's own folder their file is kept as it was, so removing the
    // workspace can put it back.
    dir.keep_users_settings()?;
    match read_worktree_text(host, &settings_local)? {
        None => {
            // Case 1: absent → write our block directly.
            write_worktree_text(host, &settings_local, shelbi_block, "settings-local")?;
            cleanup_legacy_shelbi_settings_json(host, dir)?;
            Ok(SettingsWireResult::Wired)
        }
        Some(content) => match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(value) if is_shelbi_only_settings(&value) => {
                // Case 2: Shelbi-only → refresh in place.
                write_worktree_text(host, &settings_local, shelbi_block, "settings-local")?;
                cleanup_legacy_shelbi_settings_json(host, dir)?;
                Ok(SettingsWireResult::Wired)
            }
            Ok(value) if settings_contain_shelbi_hooks(&value) => {
                // Case 3: user content that already carries our block (a prior
                // self-heal / orchestrator merge). Usually nothing to do — but a
                // block written by a pre-anchoring shelbi carries *stale* Shelbi
                // hook commands: relative paths (break the moment the agent `cd`s
                // out of the worktree root), unquoted anchored paths (break on a
                // spaced worktree path), or pre-rename `claude.*` script names
                // (point at files that no longer exist). Case 2 can't fix those —
                // it only fires for a Shelbi-*only* file, and this file also holds
                // user keys (e.g. a user-added `permissions` block). Re-heal in
                // place: replace only Shelbi's own hook groups with the freshly
                // rendered, anchored + quoted block, preserving every user key and
                // any user-authored hook group.
                if shelbi_hooks_need_reheal(&value) {
                    if let Some(healed) = reheal_shelbi_hooks_into(&value, shelbi_block) {
                        write_worktree_text(host, &settings_local, &healed, "settings-local")?;
                        cleanup_legacy_shelbi_settings_json(host, dir)?;
                        return Ok(SettingsWireResult::SelfHealed);
                    }
                }
                cleanup_legacy_shelbi_settings_json(host, dir)?;
                Ok(SettingsWireResult::Wired)
            }
            // Case 4: user-authored content without our block. If it's a plain
            // JSON object we can additively merge into, self-heal by merging our
            // hooks in — preserving every user key. This recovers a worktree
            // whose hook block was dropped (a Claude permission-save rewrite, or
            // a re-materialized worktree) without stalling dispatch on a manual
            // merge.
            Ok(value) => match merge_shelbi_hooks_into(&value, shelbi_block) {
                Some(merged) => {
                    write_worktree_text(host, &settings_local, &merged, "settings-local")?;
                    cleanup_legacy_shelbi_settings_json(host, dir)?;
                    Ok(SettingsWireResult::SelfHealed)
                }
                // Case 5: a shape we can't reason about (non-object root, or a
                // `hooks` value that isn't the expected object-of-arrays).
                // Never mechanically merge; ask the orchestrator to do it.
                None => Ok(SettingsWireResult::MergeRequired {
                    message: orchestrator_merge_message(
                        workspace_name,
                        &settings_local,
                        shelbi_block,
                    ),
                }),
            },
            // Case 5: unparseable JSON — we can't safely reason about it.
            Err(_) => Ok(SettingsWireResult::MergeRequired {
                message: orchestrator_merge_message(
                    workspace_name,
                    &settings_local,
                    shelbi_block,
                ),
            }),
        },
    }
}

/// True iff `value` is exactly Shelbi's own wiring: an object whose sole
/// top-level key is `hooks`, with at least one hook command and *every* command
/// referencing a Shelbi-owned script (the [`SHELBI_HOOK_COMMAND_PREFIX`]
/// marker). This is the "refresh in place" (case 2) signal — a file we know we
/// own entirely and may overwrite.
fn is_shelbi_only_settings(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.len() != 1 {
        return false;
    }
    let Some(hooks) = obj.get("hooks") else {
        return false;
    };
    let mut saw_command = false;
    let all_shelbi = for_each_hook_command(hooks, &mut |cmd| {
        saw_command = true;
        cmd.contains(SHELBI_HOOK_COMMAND_PREFIX)
    });
    all_shelbi && saw_command
}

/// True iff `value`'s `hooks` contain at least one Shelbi-owned command. Unlike
/// [`is_shelbi_only_settings`] this tolerates arbitrary surrounding user
/// content — it answers "has Shelbi's block already been merged into this
/// file?" (case 3), so a re-run after an orchestrator merge succeeds instead of
/// looping on the merge request.
fn settings_contain_shelbi_hooks(value: &serde_json::Value) -> bool {
    let Some(hooks) = value.as_object().and_then(|o| o.get("hooks")) else {
        return false;
    };
    let mut found = false;
    // Return `true` from the visitor to keep scanning; we only need one hit.
    for_each_hook_command(hooks, &mut |cmd| {
        if cmd.contains(SHELBI_HOOK_COMMAND_PREFIX) {
            found = true;
        }
        true
    });
    found
}

/// Additively merge Shelbi's hook block into a parseable, Shelbi-hook-less
/// user `settings.local.json`, preserving every user key. This is the
/// launch-time self-heal for the common failure where Claude Code rewrote the
/// file on a permission grant (leaving e.g.
/// `{ "permissions": { "allow": [...] } }`) or a worktree was re-materialized,
/// dropping Shelbi's hook block.
///
/// Returns `Some(pretty_json)` when the merge is unambiguously safe — `user` is
/// a JSON object with no `hooks` key, or a `hooks` object whose per-event values
/// are arrays we can *append* Shelbi's groups to. Appending (never replacing)
/// means the merge strictly preserves any user-authored hooks: their hooks and
/// Shelbi's both run, matching how Claude Code merges hook groups.
///
/// Returns `None` (→ orchestrator merge request) for shapes we can't reason
/// about structurally: a non-object root, or a `hooks` value that isn't the
/// expected object-of-arrays.
///
/// Callers only reach here when Shelbi's own hooks are *not* already present
/// (case 3 caught that), so a merge never duplicates Shelbi's block, and a
/// re-run after a self-heal is a no-op.
fn merge_shelbi_hooks_into(user: &serde_json::Value, shelbi_block: &str) -> Option<String> {
    let user_obj = user.as_object()?;
    let block: serde_json::Value = serde_json::from_str(shelbi_block).ok()?;
    let shelbi_hooks = block.as_object()?.get("hooks")?.as_object()?;

    let mut merged = user_obj.clone();
    // Start from the user's existing `hooks` (must be an object if present) or
    // an empty map when there's no `hooks` key at all.
    let mut hooks = match merged.get("hooks") {
        Some(serde_json::Value::Object(existing)) => existing.clone(),
        // A `hooks` value that isn't an object is a shape we won't guess at.
        Some(_) => return None,
        None => serde_json::Map::new(),
    };
    for (event, groups) in shelbi_hooks {
        let shelbi_groups = groups.as_array()?;
        match hooks.get_mut(event) {
            Some(serde_json::Value::Array(existing)) => {
                existing.extend(shelbi_groups.iter().cloned());
            }
            // An event value that isn't an array is unexpected — bail rather
            // than clobber it.
            Some(_) => return None,
            None => {
                hooks.insert(event.clone(), serde_json::Value::Array(shelbi_groups.clone()));
            }
        }
    }
    merged.insert("hooks".to_string(), serde_json::Value::Object(hooks));
    let mut out = serde_json::to_string_pretty(&serde_json::Value::Object(merged)).ok()?;
    out.push('\n');
    Some(out)
}

/// The current, CWD-safe form of a Shelbi hook command as it appears *parsed*
/// out of the JSON string value: shell-double-quoted around a
/// `$CLAUDE_PROJECT_DIR`-anchored path. The leading `"` is the literal shell
/// quote (see [`quote_shelbi_hook_commands`]), not the JSON string delimiter.
const HEALTHY_SHELBI_HOOK_COMMAND_PREFIX: &str = "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/";

/// True iff `cmd` is a Shelbi-owned hook command already in the current,
/// CWD-safe form: shell-quoted, `$CLAUDE_PROJECT_DIR`-anchored, and pointing at
/// a current (post-rename) script name — i.e. nothing the re-heal would change.
/// A command that is relative, anchored-but-unquoted, or still names a pre-rename
/// `.shelbi/hooks/claude.*` script is *not* healthy and must be re-healed.
fn is_healthy_shelbi_hook_command(cmd: &str) -> bool {
    cmd.starts_with(HEALTHY_SHELBI_HOOK_COMMAND_PREFIX)
        && !cmd.contains(shelbi_state::STALE_HOOK_COMMAND_MARKER)
}

/// True iff `value`'s `hooks` carry at least one Shelbi-owned command that is
/// *not* in the current CWD-safe form ([`is_healthy_shelbi_hook_command`]) — the
/// signal that a user-authored `settings.local.json` (Case 3) still holds a
/// pre-anchoring Shelbi block and needs re-healing.
///
/// Exposed so the version-agnostic config validate-and-upgrade pass
/// (`shelbi-cli`'s `config_upgrade`) can surface the same finding for a deployed
/// workspace worktree file using the *same* health rule the deploy-time heal
/// applies — the two can never disagree about what counts as stale.
pub fn shelbi_hooks_need_reheal(value: &serde_json::Value) -> bool {
    let Some(hooks) = value.as_object().and_then(|o| o.get("hooks")) else {
        return false;
    };
    let mut stale = false;
    // Return `true` from the visitor so the walk keeps scanning every command.
    for_each_hook_command(hooks, &mut |cmd| {
        if cmd.contains(SHELBI_HOOK_COMMAND_PREFIX) && !is_healthy_shelbi_hook_command(cmd) {
            stale = true;
        }
        true
    });
    stale
}

/// True iff `group` is a Shelbi-owned hook group: a `{ "hooks": [ { command } ] }`
/// group with at least one command and *every* command referencing Shelbi's
/// exclusive `.shelbi/hooks/` namespace. Shelbi wires one command per group, so
/// this cleanly distinguishes a Shelbi group from a user-authored one pointing
/// elsewhere.
fn hook_group_is_shelbi_owned(group: &serde_json::Value) -> bool {
    let Some(inner) = group.get("hooks").and_then(|h| h.as_array()) else {
        return false;
    };
    if inner.is_empty() {
        return false;
    }
    inner.iter().all(|hook| {
        hook.get("command")
            .and_then(|c| c.as_str())
            .map(|c| c.contains(SHELBI_HOOK_COMMAND_PREFIX))
            .unwrap_or(false)
    })
}

/// Remove every Shelbi-owned hook group ([`hook_group_is_shelbi_owned`]) from a
/// parsed `hooks` map, leaving user-authored groups intact. An event whose array
/// empties out is dropped so the subsequent re-merge re-inserts it cleanly.
fn strip_shelbi_hook_groups(hooks: &mut serde_json::Map<String, serde_json::Value>) {
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        let Some(serde_json::Value::Array(groups)) = hooks.get_mut(&event) else {
            continue;
        };
        groups.retain(|group| !hook_group_is_shelbi_owned(group));
        if groups.is_empty() {
            hooks.remove(&event);
        }
    }
}

/// Re-heal a user-authored `settings.local.json` (Case 3) whose Shelbi hook
/// block is stale: strip Shelbi's own hook groups and re-merge the freshly
/// rendered `shelbi_block` (already anchored + quoted, current script names),
/// preserving every user key and any user-authored hook group.
///
/// Returns `Some(pretty_json)` on success, or `None` for a shape we can't reason
/// about (non-object root, or a `hooks`/event value that isn't the expected
/// object-of-arrays) — the caller then leaves the file untouched. Idempotent:
/// re-running on an already-healthy file reproduces it.
fn reheal_shelbi_hooks_into(user: &serde_json::Value, shelbi_block: &str) -> Option<String> {
    let mut merged = user.as_object()?.clone();
    match merged.get_mut("hooks") {
        Some(serde_json::Value::Object(hooks)) => strip_shelbi_hook_groups(hooks),
        // A `hooks` value that isn't an object is a shape we won't guess at.
        Some(_) => return None,
        None => {}
    }
    // With Shelbi's stale groups gone, `merge_shelbi_hooks_into`'s precondition
    // (no Shelbi hooks already present) holds, so it re-adds the block without
    // duplication.
    let remerged = merge_shelbi_hooks_into(&serde_json::Value::Object(merged), shelbi_block)?;
    // Run the same anchor + quote transforms the deploy path applies so the
    // re-merged Shelbi commands land in the current CWD-safe form no matter what
    // form `shelbi_block` arrived in — one source of truth for the target shape,
    // and the reason a re-heal is idempotent (a second pass is a no-op).
    Some(quote_shelbi_hook_commands(&anchor_shelbi_hook_paths(&remerged)))
}

/// Walk every `command` string in a Claude-Code `hooks` object
/// (`{ Event: [ { hooks: [ { command }, ... ] }, ... ] }`), calling `f` on
/// each. Returns `true` iff `f` returned `true` for every command AND the shape
/// was well-formed throughout; a structurally unexpected node short-circuits to
/// `false`. Pure structural walk — used by both classifiers above.
fn for_each_hook_command(hooks: &serde_json::Value, f: &mut dyn FnMut(&str) -> bool) -> bool {
    let Some(events) = hooks.as_object() else {
        return false;
    };
    for groups in events.values() {
        let Some(groups) = groups.as_array() else {
            return false;
        };
        for group in groups {
            let Some(inner) = group.get("hooks").and_then(|h| h.as_array()) else {
                return false;
            };
            for hook in inner {
                let Some(cmd) = hook.get("command").and_then(|c| c.as_str()) else {
                    return false;
                };
                if !f(cmd) {
                    return false;
                }
            }
        }
    }
    true
}

/// Build the orchestrator-addressed message for case 4 — a user-authored
/// `settings.local.json` we won't touch. Pure so it's unit-testable. It names
/// the workspace + file, prints the exact hook JSON to merge, and is explicitly
/// addressed to the orchestrator (which merges intelligently, writes the file,
/// and re-runs `shelbi workspace add`).
fn orchestrator_merge_message(
    workspace_name: &str,
    settings_local: &std::path::Path,
    shelbi_block: &str,
) -> String {
    format!(
        "workspace `{ws}`: a user-authored {path} already exists and does not \
contain Shelbi's hook block.\n\
Shelbi will not overwrite or blind-merge it.\n\
ORCHESTRATOR: merge these hooks into the existing settings.local.json, \
preserving the user's content, then re-run `shelbi workspace add {ws}` \
(which will then see the block is present and succeed).\n\
\n\
----- BEGIN shelbi hook template -----\n\
{block}\n\
----- END shelbi hook template -----\n",
        ws = workspace_name,
        path = settings_local.display(),
        block = shelbi_block.trim_end(),
    )
}

/// Remove a *legacy* Shelbi-written `.claude/settings.json` left by an older
/// shelbi that clobbered the committed scope. We only delete it when it is (a)
/// git-untracked (a deploy artifact, not a file the user committed) and (b)
/// exclusively Shelbi's own hook block — so a project that *commits*
/// `settings.json` keeps it verbatim. Without this, Claude would merge the
/// stale `settings.json` hooks with the new `settings.local.json` hooks and run
/// each twice. Best-effort: a removal failure is not fatal to wiring.
///
/// Only in a worktree: no Shelbi ever wrote one in a No Git project's folder, so
/// one there is the user's.
fn cleanup_legacy_shelbi_settings_json(host: &Host, dir: AgentDir<'_>) -> Result<()> {
    let AgentDir::Checkout(worktree) = dir else {
        return Ok(());
    };
    let settings = worktree.join(".claude").join("settings.json");
    let Some(content) = read_worktree_text(host, &settings)? else {
        return Ok(());
    };
    // A committed settings.json (git-tracked) is the user's — never touch it.
    if git_tracks_path(host, worktree, ".claude/settings.json") {
        return Ok(());
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
        if is_shelbi_only_settings(&value) {
            let _ = shelbi_ssh::run(host, ["rm", "-f", &settings.to_string_lossy()]);
        }
    }
    Ok(())
}

/// True iff `rel` (worktree-relative) is tracked in the worktree's git index.
/// A non-git worktree or any git failure reports `false` (treat as untracked).
/// Only for a worktree: whether an entry is the user's in any directory an
/// agent works in is [`AgentDir::is_users`]'s to say.
pub(crate) fn git_tracks_path(host: &Host, worktree: &std::path::Path, rel: &str) -> bool {
    let wt = worktree.to_string_lossy();
    shelbi_ssh::run(host, ["git", "-C", &wt, "ls-files", "--error-unmatch", rel])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Read a worktree text file on `host`, returning `None` when it's absent.
/// Local hosts read the filesystem directly; remote hosts `cat` over SSH (a
/// non-zero exit — the missing-file case — maps to `None`).
fn read_worktree_text(host: &Host, path: &std::path::Path) -> Result<Option<String>> {
    match host {
        Host::Local => match std::fs::read_to_string(path) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(e)),
        },
        Host::Ssh { .. } => {
            let path = path.to_string_lossy();
            let out = shelbi_ssh::run(host, ["cat", path.as_ref()]).map_err(Error::Io)?;
            if !out.status.success() {
                return Ok(None);
            }
            Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
        }
    }
}

/// Write `body` to `dest_path` on `host`, creating the parent dir first.
/// Mirrors [`deploy_agent_instructions`]'s local-vs-remote split.
fn write_worktree_text(
    host: &Host,
    dest_path: &std::path::Path,
    body: &str,
    tag: &str,
) -> Result<()> {
    let dir = dest_path.parent().ok_or_else(|| {
        Error::Other(format!("invalid worktree path `{}`", dest_path.display()))
    })?;
    match host {
        Host::Local => {
            std::fs::create_dir_all(dir).map_err(Error::Io)?;
            std::fs::write(dest_path, body).map_err(Error::Io)?;
            Ok(())
        }
        Host::Ssh { host: ssh_host } => scp_text_to_remote(
            ssh_host,
            &dir.to_string_lossy(),
            &dest_path.to_string_lossy(),
            body,
            tag,
        ),
    }
}

/// Canonical relative path (from a worktree/workdir root) for a staged agent
/// `instructions.md`, kept in `.claude/` alongside the settings + review marker
/// so the whole shelbi deploy footprint is gitignored together. Only the
/// orchestrator pane stages and reads this file now (via
/// [`deploy_agent_context`] / `--append-system-prompt`); worker dispatch inlines
/// the composed charter into the startup prompt instead of emitting it (see
/// [`render_startup_prompt`], task #1315).
pub const WORKTREE_AGENT_INSTRUCTIONS_REL: &str = ".claude/agent-instructions.md";
/// Shelbi-owned, session-scoped plugin bundle staged for built-in
/// orchestrators. It is deliberately separate from runner registries.
pub const ORCHESTRATOR_SYSTEM_PLUGIN_REL: &str =
    ".claude/shelbi-system-plugins/update-shelbi-configuration";
pub const ORCHESTRATOR_SYSTEM_SKILLS_REL: &str =
    ".claude/shelbi-system-plugins/update-shelbi-configuration/skills";
/// Session-scoped awareness (v2) delivery plugin, staged beside the
/// configuration plugin only for a project on `orchestrator.awareness:
/// awareness` (see [`deploy_orchestrator_awareness_plugin`]).
pub const ORCHESTRATOR_AWARENESS_PLUGIN_REL: &str =
    ".claude/shelbi-system-plugins/shelbi-awareness";
/// Grok Stop hook staged in the orchestrator workdir (see
/// [`deploy_orchestrator_grok_stop_hook`]). Not a git checkout, so it never
/// lands on a workspace agent.
pub const ORCHESTRATOR_GROK_STOP_HOOK_REL: &str = ".grok/hooks/shelbi-stop.json";
/// The Stop hook body. No `UserPromptSubmit`: on Grok 1.0.106 that hook acks
/// and then the text is discarded, so installing it would drop the batch.
/// No `SessionStart`: Grok reads only a top-level `systemMessage` there, and
/// `shelbi orchestrator hook session-start` prints `additionalContext`.
pub(crate) const GROK_STOP_HOOK_BODY: &str = r#"{
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "shelbi orchestrator hook stop || true",
            "timeout": 15
          }
        ]
      }
    ]
  }
}
"#;
pub const WORKTREE_STARTUP_PROMPT_REL: &str = ".shelbi/startup-prompt.md";

/// The folder workspace's own directory, for its hook scripts: they keep the
/// workspace's messages there rather than in the project's folder, where the
/// agent works. Unset for every other workspace, whose hooks run in it.
pub const WORKSPACE_DIR_ENV: &str = "SHELBI_WORKSPACE_DIR";

/// Relative path (from the worktree root) where the dispatched agent's
/// `skills/` directory is mounted. Claude Code auto-loads any
/// `.claude/skills/` entries on launch.
pub const WORKTREE_AGENT_SKILLS_REL: &str = ".claude/skills";

/// Per-worktree manifest recording which `.claude/skills/` entry names Shelbi
/// mounted on the last dispatch (one name per line). It lets a refresh remove
/// exactly Shelbi's own mounts before re-mounting the current agent's skills,
/// so user-authored skills Shelbi never placed are left untouched. Lives under
/// the worktree's gitignored `.shelbi/` scratch, not inside `.claude/skills/`
/// (which must contain only real skill entries).
const WORKTREE_OWNED_SKILLS_REL: &str = ".shelbi/mounted-claude-skills";

/// Header comment written once above Shelbi's block in a worktree's
/// `info/exclude`, so a human inspecting the file sees who put the lines there.
const SHELBI_EXCLUDE_HEADER: &str = "# shelbi-mounted, never-committed agent context (skills/hooks)";

// SessionStart hook: make the task's message channel readable by this session.
// It starts nothing in the background; it only leaves two small files behind.
//
// `<task>.cursor` holds the 1-indexed number of the next unread line of
// `<task>.log`, the same format the polling contract uses
// ([`message_polling_section`]), so a task that changes runner keeps its place.
// It is seeded at the log's end only when missing. A cursor that already exists
// is left alone so a session that resumes, clears or compacts still gets what
// the last one didn't drain, and never replays what it did.
//
// `<task>.session` is the beacon `shelbi message` checks before it accepts a
// message: the agent session's pid and start time. The start time means a reused
// pid can't pass for a live session, and a beacon left by a dead session needs no
// cleanup. The session is the first non-shell ancestor (the hook runner may wrap
// this script in `sh -c`). Without `ps` neither the ancestry nor the start time
// can be read, so the beacon says `unverified`, and `shelbi message` takes the
// session's word for it rather than refusing every message on that host.
//
// It also reports the conversation the pane is in, for the next resume
// ([`session_plan`]): Claude moves to a new id on `/clear`. The payload on stdin
// has it, and there may be no `jq`. Claude alone is asked: it sets
// `CLAUDE_PROJECT_DIR`, and Shelbi's OpenCode plugin, which runs this script too,
// removes it. The first session to report after a launch is the pane's own, and
// after that only the same process can replace it: a `claude` the agent runs from
// its shell inherits `TASK_ID` and fires this hook as well.
const MESSAGE_SESSION_START_SH: &str = r#"#!/bin/sh
if [ -n "${SHELBI_WORKSPACE_DIR:-}" ]; then cd "$SHELBI_WORKSPACE_DIR" || exit 0; fi
mkdir -p .shelbi/messages
if [ -z "${TASK_ID:-}" ]; then
  printf '%s no TASK_ID in env; message channel not started (sidebar-click pane, or dispatch env leak)\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> .shelbi/messages/.no-task-id.log
  echo 'shelbi: SessionStart hook: TASK_ID unset; message channel disabled for this session' >&2
  exit 0
fi
LOG=.shelbi/messages/$TASK_ID.log
CURSOR=.shelbi/messages/$TASK_ID.cursor
BEACON=.shelbi/messages/$TASK_ID.session
touch "$LOG"
case "$(cat "$CURSOR" 2>/dev/null)" in
  ''|*[!0-9]*|0)
    echo $(($(wc -l < "$LOG") + 1)) > "$CURSOR.tmp" && mv "$CURSOR.tmp" "$CURSOR" ;;
esac
SESSION=unverified
if command -v ps >/dev/null 2>&1; then
  SESSION_PID=$PPID
  while :; do
    case "$(ps -o comm= -p "$SESSION_PID" 2>/dev/null)" in
      sh|bash|dash|zsh|ksh|*/sh|*/bash|*/dash|*/zsh|*/ksh|-*) ;;
      *) break ;;
    esac
    UP=$(ps -o ppid= -p "$SESSION_PID" 2>/dev/null | tr -d ' ')
    case "$UP" in ''|*[!0-9]*|0|1) break ;; esac
    SESSION_PID=$UP
  done
  # Fixed locale and zone: `shelbi message` reads this back from another shell,
  # possibly over SSH. Unquoted to fold the padding `ps` puts in the date.
  STARTED=$(echo $(LC_ALL=C TZ=UTC ps -o lstart= -p "$SESSION_PID" 2>/dev/null))
  [ -n "$STARTED" ] && SESSION="$SESSION_PID $STARTED"
fi
echo "$SESSION" > "$BEACON.tmp" && mv "$BEACON.tmp" "$BEACON"
if [ -n "${CLAUDE_PROJECT_DIR:-}" ] && [ ! -t 0 ] && cd "${SHELBI_WORKSPACE_DIR:-$CLAUDE_PROJECT_DIR}"; then
  PAYLOAD=$(tr '\n' ' ')
  field() { printf '%s\n' "$PAYLOAD" | sed -n "s/.*\"$1\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p"; }
  ID=$(field session_id)
  REPORT=.shelbi/agent-session
  OWNER=-
  [ -f "$REPORT" ] && read -r _ _ _ OWNER < "$REPORT"
  RUNS=-
  [ "$SESSION" = unverified ] || RUNS=$SESSION_PID
  if [ -n "$ID" ] && { [ "$OWNER" = - ] || [ "$RUNS" = - ] || [ "$OWNER" = "$RUNS" ]; }; then
    mkdir -p .shelbi
    SOURCE=$(field source)
    echo "$ID ${SOURCE:--} $TASK_ID $RUNS" > "$REPORT.tmp" && mv "$REPORT.tmp" "$REPORT"
  fi
fi
exit 0
"#;

// Stop hook: inject every message past the task's read cursor into the agent's
// context, ack each one back to the hub so `shelbi message` can report real
// delivery, then advance the cursor.
//
// The cursor moves last and atomically, so a hook killed part way delivers the
// batch again next time rather than losing it: at-least-once, never silently
// dropped. Only complete lines are read (`wc -l` counts newlines, and `head`
// stops at that count), so a line still being written waits for the next drain.
// A cursor past the end means the log was replaced, so it starts over. A missing
// cursor is seeded at the end, not the start: `shelbi message` won't append
// until SessionStart has written one, so all that can be there is history.
//
// Ack robustness (the "0 acks for 12" bug): the ack extraction must NOT depend
// on `jq`. `jq` is absent on stock macOS and minimal Linux images, and the old
// `command -v jq && command -v nc` gate silently skipped the entire ack block
// when either was missing — so every message ended up `ack=timeout` even though
// it was drained fine. We now pull `msg_id` out of each JSON line with `sed`
// (in every POSIX toolbox) and send the ack over `nc` if present, else
// `python3` (a far more portable fallback than nc on many hosts). Only the hub
// address is a hard precondition now.
//
// How the batch reaches the agent depends on who ran the hook. Claude Code
// keeps a Stop hook's stdout out of the conversation: a batch printed there was
// acked and never read. What Claude does read is the stderr of a Stop hook that
// exits 2, and it carries on with it instead of stopping. Its next Stop finds
// nothing unread and exits 0, so this can't loop. Claude sets
// `CLAUDE_PROJECT_DIR` for the hooks it runs; Shelbi's OpenCode plugin, which
// runs the script itself and reads its stdout, removes it.
const MESSAGE_DRAIN_STOP_SH: &str = r#"#!/bin/sh
if [ -n "${SHELBI_WORKSPACE_DIR:-}" ]; then cd "$SHELBI_WORKSPACE_DIR" || exit 0; fi
[ -n "${TASK_ID:-}" ] || exit 0
LOG=.shelbi/messages/$TASK_ID.log
CURSOR=.shelbi/messages/$TASK_ID.cursor
[ -f "$LOG" ] || exit 0
TOTAL=$(($(wc -l < "$LOG")))
set_cursor() { echo "$1" > "$CURSOR.tmp" && mv "$CURSOR.tmp" "$CURSOR"; }
NEXT=$(cat "$CURSOR" 2>/dev/null)
case "$NEXT" in
  ''|*[!0-9]*|0) set_cursor $((TOTAL + 1)); exit 0 ;;
esac
[ "$NEXT" -le $((TOTAL + 1)) ] || NEXT=1
[ "$NEXT" -le "$TOTAL" ] || exit 0
BATCH=$(tail -n +"$NEXT" "$LOG" | head -n $((TOTAL - NEXT + 1)))
STATUS=0
[ -z "${CLAUDE_PROJECT_DIR:-}" ] || { STATUS=2; exec >&2; }
echo "<system-reminder>New orchestrator messages:"
printf '%s\n' "$BATCH"
echo "</system-reminder>"
HUB_ADDR="${SHELBI_HUB_ADDR:-${SHELBI_HUB_SOCK:+unix:$SHELBI_HUB_SOCK}}"
# The ack peer must half-close its write side after sending so the hub reader
# sees EOF instead of a lingering (or leaked) connection. This differs by nc
# flavour: openbsd netcat (the default nc on Debian/Ubuntu CI and most Linux)
# only half-closes when given -N, whereas macOS/BSD nc closes on stdin EOF by
# DEFAULT and repurposes -N for an unrelated numeric arg (num_probes), so
# passing -N there breaks the send. Detect the flavour from `nc -h`; anything
# that is neither (e.g. nmap ncat, busybox) falls through to python3, whose
# shutdown(SHUT_WR) is correct everywhere.
NC_HALF=
NC_OK=
if command -v nc >/dev/null 2>&1; then
  NC_HELP=$(nc -h 2>&1)
  case "$NC_HELP" in
    *"after EOF"*) NC_HALF=-N; NC_OK=1 ;;
    *num_probes*|*--apple-*) NC_OK=1 ;;
  esac
fi
shelbi_ack_send() {
  # $1 = one newline-terminated JSON line to deliver to $HUB_ADDR.
  if [ -n "$NC_OK" ]; then
    case "$HUB_ADDR" in
      tcp:*) HP=${HUB_ADDR#tcp:}; printf '%s' "$1" | nc $NC_HALF "${HP%:*}" "${HP##*:}" 2>/dev/null || true ;;
      unix:*) printf '%s' "$1" | nc $NC_HALF -U "${HUB_ADDR#unix:}" 2>/dev/null || true ;;
    esac
  elif command -v python3 >/dev/null 2>&1; then
    printf '%s' "$1" | python3 -c 'import socket,sys
addr=sys.argv[1]; data=sys.stdin.buffer.read()
try:
    if addr.startswith("unix:"):
        s=socket.socket(socket.AF_UNIX); s.connect(addr[5:])
    elif addr.startswith("tcp:"):
        host,_,port=addr[4:].rpartition(":"); s=socket.socket(socket.AF_INET); s.connect((host,int(port)))
    else:
        sys.exit(0)
    s.sendall(data); s.shutdown(socket.SHUT_WR)
except Exception:
    pass' "$HUB_ADDR" 2>/dev/null || true
  fi
}
if [ -n "$HUB_ADDR" ]; then
  printf '%s\n' "$BATCH" | sed -n 's/.*"msg_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | while IFS= read -r MSG_ID; do
    [ -n "$MSG_ID" ] || continue
    ACK=$(printf '{"verb":"message-ack","project":"%s","task_id":"%s","msg_id":"%s"}\n' "$PROJECT" "$TASK_ID" "$MSG_ID")
    shelbi_ack_send "$ACK"
  done >/dev/null
fi
set_cursor $((TOTAL + 1))
exit $STATUS
"#;

// Stop hook: mark the pane idle (awaiting input) at the end of a turn, unless
// the turn left background work in flight.
//
// A worker that backgrounds a long command (`cargo test --workspace`) and ends
// its turn "waiting on the run" is not waiting on a human: Claude Code resumes
// it by itself when the job exits. Claude Code's Stop payload (JSON on stdin)
// carries a `background_tasks` array for exactly this ("session is paused
// waiting for background work to wake it"; empty when nothing is in flight), so
// a non-empty one writes `shelbi:background`, which on a worker pane reads as
// working: no awaiting-input notification and no `-> awaiting_input`
// workspace-free event. The orchestrator reads the same marker as waiting for
// the user (`PaneMarker::orchestrator_state`): its event-feed Monitor is in
// flight at every turn end, so the suppression is the reader's call, not ours.
// Claude's own housekeeping (`dream` memory consolidation, `auto-mode scan`,
// `memory import`, `memory save`) never resumes the agent's work, so it doesn't
// count. The payload is one line of JSON and `jq` is absent on stock macOS, so
// the entries' `"type"` values are pulled out with POSIX tools: string values
// escape their quotes, so a bare `"type":"` can only be a real key, and
// everything before the `background_tasks` key (including
// `last_assistant_message`) is cut off first. A missing or unreadable payload
// (an older Claude Code, a manual run on a tty) falls back to `shelbi:idle`.
const PANE_IDLE_SH: &str = r#"#!/bin/sh
MARKER=idle
if [ ! -t 0 ]; then
  PENDING=$(tr '\n' ' ' \
    | sed -n 's/.*"background_tasks"[[:space:]]*:[[:space:]]*\[//p' \
    | grep -o '"type"[[:space:]]*:[[:space:]]*"[^"]*"' \
    | sed 's/.*"\([^"]*\)"$/\1/' \
    | grep -v -x -e 'dream' -e 'auto-mode scan' -e 'memory import' -e 'memory save')
  [ -n "$PENDING" ] && MARKER=background
fi
printf '\033]2;shelbi:%s\007' "$MARKER"
"#;
const PANE_WORKING_SH: &str = "#!/bin/sh\nprintf '\\033]2;shelbi:working\\007'\n";
const PANE_BLOCKED_SH: &str = "#!/bin/sh\nprintf '\\033]2;shelbi:blocked\\007'\n";

pub(crate) struct RunnerHookFile {
    pub(crate) rel_path: &'static str,
    pub(crate) body: &'static str,
    pub(crate) executable: bool,
}

pub(crate) const RUNNER_HOOK_FILES: &[RunnerHookFile] = &[
    RunnerHookFile {
        rel_path: ".shelbi/hooks/session-start.sh",
        body: MESSAGE_SESSION_START_SH,
        executable: true,
    },
    RunnerHookFile {
        rel_path: ".shelbi/hooks/stop.sh",
        body: MESSAGE_DRAIN_STOP_SH,
        executable: true,
    },
    RunnerHookFile {
        rel_path: ".shelbi/hooks/pane-idle.sh",
        body: PANE_IDLE_SH,
        executable: true,
    },
    RunnerHookFile {
        rel_path: ".shelbi/hooks/pane-working.sh",
        body: PANE_WORKING_SH,
        executable: true,
    },
    RunnerHookFile {
        rel_path: ".shelbi/hooks/pane-blocked.sh",
        body: PANE_BLOCKED_SH,
        executable: true,
    },
];

/// Deploy Shelbi-owned hook implementations under `<worktree>/.shelbi/hooks`.
///
/// The scripts are runner-neutral: one copy of each hook body
/// (`session-start.sh`, `stop.sh`, `pane-idle.sh`, ...) lives here and each
/// runner's config shim points at the shared path. Only Claude has a
/// Shelbi-wired hook channel today: its `.claude/settings.json` maps the
/// SessionStart/Stop/Notification/UserPromptSubmit/PreToolUse events onto these
/// scripts. Codex is not wired for hooks — the installed CLI rejects the
/// `-c core.hooksPath` override under strict validation and its only hook config
/// layers (`~/.codex/`, `<repo>/.codex/`) are user-owned, so Codex falls back to
/// prompt-level polling (see [`shelbi_agent::message_channel`]) and deploys no
/// hook config of its own. The bodies live in Shelbi's scratch namespace so
/// dispatches never overwrite user-owned `.codex/`/`.claude/` config and only
/// rewrite Shelbi-owned files. A workspace deployed by an older shelbi keeps its
/// stale `claude.*` filenames on disk; nothing regenerates them, and the next
/// launch re-renders settings.json to reference the neutral scripts, so a live
/// workspace converges on relaunch without manual cleanup.
pub fn deploy_runner_hooks(host: &Host, worktree: &Path) -> Result<()> {
    for file in RUNNER_HOOK_FILES {
        deploy_runner_hook_file(host, worktree, file)?;
    }
    Ok(())
}

fn deploy_runner_hook_file(host: &Host, worktree: &Path, file: &RunnerHookFile) -> Result<()> {
    let dest = worktree.join(file.rel_path);
    let dest_dir = dest
        .parent()
        .ok_or_else(|| Error::Other(format!("invalid runner hook path `{}`", file.rel_path)))?;
    match host {
        Host::Local => {
            std::fs::create_dir_all(dest_dir).map_err(Error::Io)?;
            std::fs::write(&dest, file.body).map_err(Error::Io)?;
            if file.executable {
                set_executable(&dest)?;
            }
            Ok(())
        }
        Host::Ssh { host: ssh_host } => {
            scp_text_to_remote(
                ssh_host,
                &dest_dir.to_string_lossy(),
                &dest.to_string_lossy(),
                file.body,
                "runner-hook",
            )?;
            if file.executable {
                let chmod = shelbi_ssh::run(host, ["chmod", "755", &dest.to_string_lossy()])
                    .map_err(Error::Io)?;
                if !chmod.status.success() {
                    return Err(Error::Command {
                        cmd: format!("chmod 755 {}", dest.display()),
                        status: chmod.status.to_string(),
                        stderr: String::from_utf8_lossy(&chmod.stderr).into_owned(),
                    });
                }
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut perms = std::fs::metadata(path).map_err(Error::Io)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(Error::Io)
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// Deploy the dispatched agent's `instructions.md` to the worktree and
/// mount the agent's `skills/` directory into `.claude/skills/`. One
/// orchestration helper so the spawn path doesn't have to manage the
/// individual primitives; the caller just hands us a (host, worktree,
/// project, agent) tuple and we do the rest.
///
/// Idempotent and non-destructive: every call rewrites the instructions
/// file and refreshes *only Shelbi's own* mounted skills (tracked via a
/// manifest — see [`refresh_agent_skills`]), so the worktree's agent
/// context reflects the *current* agent while any user-authored
/// `.claude/skills/` content is left untouched — the same
/// own-only-what-you-own discipline [`wire_settings_local`] uses.
/// Compose the agent's instruction body (preamble + `instructions.md`) and mount
/// its skills into the worktree. Returns the composed body **without** writing
/// `.claude/agent-instructions.md`, so each caller decides how the body is
/// delivered:
///
/// - **Workers** ([`deploy_and_spawn`]) inline the returned body at the top of
///   the startup prompt (see [`render_startup_prompt`]) — no file is emitted,
///   because no worker launch path reads one any more (task #1315).
/// - **The orchestrator** ([`deploy_agent_context`]) stages the body as
///   `.claude/agent-instructions.md`, whose launch/reload paths still `cat` it
///   through `--append-system-prompt`.
///
/// Sharing this composition keeps the two paths from drifting without forcing a
/// worker to emit an otherwise-unused file.
pub(crate) fn compose_and_mount_agent_context(
    host: &Host,
    dir: AgentDir<'_>,
    project_name: &str,
    agent: &str,
) -> Result<String> {
    // Compose preamble (`agents/_shared/preamble.md`, if present) + the
    // agent's `instructions.md` into one body. `compose_agent_prompt`
    // handles the missing-preamble case (just the agent's prompt). Any
    // file-read failure surfaces from there with the same shape the old
    // direct-read used.
    let composed = shelbi_state::compose_agent_prompt(project_name, agent)
        .map_err(|e| Error::Other(format!("{e}")))?;

    let skills_src = shelbi_state::agent_skills_dir(project_name, agent)?;
    refresh_agent_skills(host, dir, &skills_src)?;
    if agent == shelbi_state::ORCHESTRATOR_AGENT {
        deploy_orchestrator_system_skill(host, dir, &skills_src)?;
    }
    deploy_docs_skill(host, dir, &skills_src)?;

    // Best-effort: nudge the user toward the new agents/ layout the
    // first time a dispatch lands while a legacy CLAUDE.md is still on
    // disk. Idempotent across multiple dispatches per orchestrator
    // session (state-flag gated). Don't fail the dispatch on a hint
    // write error — the user can still hand-migrate.
    let _ = shelbi_state::maybe_emit_claude_md_migration_hint(project_name);
    Ok(composed)
}

/// Compose + mount the agent context (see [`compose_and_mount_agent_context`])
/// **and** stage the composed body as `.claude/agent-instructions.md`. This is
/// the orchestrator's file-staging path: its launch and reload paths still
/// `cat` that file through `--append-system-prompt`. Worker dispatch does not
/// call this — it inlines the composed body into the startup prompt instead.
///
/// `handoff` is what the previous orchestrator left, which the launch has already
/// claimed ([`shelbi_state::claim_orchestrator_handoff`]). It is spliced onto the
/// end of the body as a `<system-reminder>` block so the new instance picks up
/// where the old one left off. This function never reads `handoff.md` itself:
/// whether the launch succeeded, and so what becomes of the file, is the
/// launch's call.
///
/// `awareness` picks which event system the body teaches: the instructions'
/// `<!-- shelbi:heartbeat -->` / `<!-- shelbi:awareness -->` blocks are kept
/// or dropped by it ([`shelbi_state::select_awareness_variant`]) before the
/// handoff is spliced on, so the handoff itself is never filtered.
pub fn deploy_agent_context(
    host: &Host,
    worktree: &Path,
    project_name: &str,
    agent: &str,
    awareness: shelbi_core::AwarenessMode,
    handoff: Option<&str>,
) -> Result<()> {
    let dir = AgentDir::orchestrators(project_name, worktree);
    let composed = compose_and_mount_agent_context(host, dir, project_name, agent)?;
    let mut composed = shelbi_state::select_awareness_variant(&composed, awareness);
    if let Some(handoff) = handoff {
        composed = splice_orchestrator_handoff(&composed, handoff);
    }
    deploy_agent_instructions(host, worktree, &composed)?;
    Ok(())
}

/// Install Shelbi's reserved configuration skill after user/project skills
/// have been mirrored. Installing last gives the system name deterministic
/// precedence and keeps customized orchestrator prompts from disabling this
/// operational safety workflow.
fn deploy_orchestrator_system_skill(
    host: &Host,
    dir: AgentDir<'_>,
    role_skills: &Path,
) -> Result<()> {
    let plugin = crate::system_plugin::resolve_system_plugin();
    for warning in &plugin.warnings {
        eprintln!("shelbi: warning: {warning}");
        tracing::warn!("{warning}");
    }

    let reserved = crate::system_plugin::SYSTEM_PLUGIN_NAME;
    warn_reserved_role_skill(role_skills, reserved, "Shelbi's system configuration skill");

    // Materialize the complete resolved bundle in a Shelbi-owned path. Claude
    // receives this root through `--plugin-dir`; Codex receives its `skills/`
    // child through app-server's process-scoped extra-root API. Neither path
    // installs the plugin or mutates a runner-owned registry.
    for (rel, body) in [
        (
            PathBuf::from(ORCHESTRATOR_SYSTEM_PLUGIN_REL)
                .join(crate::system_plugin::CLAUDE_MANIFEST_REL),
            plugin.claude_manifest.as_str(),
        ),
        (
            PathBuf::from(ORCHESTRATOR_SYSTEM_PLUGIN_REL)
                .join(crate::system_plugin::CODEX_MANIFEST_REL),
            plugin.codex_manifest.as_str(),
        ),
        (
            PathBuf::from(ORCHESTRATOR_SYSTEM_PLUGIN_REL)
                .join(crate::system_plugin::SYSTEM_SKILL_REL),
            plugin.skill.as_str(),
        ),
        (
            PathBuf::from(ORCHESTRATOR_SYSTEM_PLUGIN_REL).join(crate::system_plugin::CLAUDE_HOOKS_REL),
            crate::system_plugin::CLAUDE_HOOKS,
        ),
    ] {
        write_worktree_text(host, &dir.path().join(rel), body, "system-plugin")?;
    }

    // Keep the reserved discovery copies installed last as a compatibility
    // layer for runner versions predating session injection. The isolated
    // bundle above remains the authoritative source used by built-in sessions.
    mount_reserved_skill_copies(
        host,
        dir,
        reserved,
        &plugin.skill,
        "Shelbi's version is served via --plugin-dir",
    )?;
    let _ = gitignore_worktree_paths(host, dir, &[".claude/shelbi-system-plugins/".to_string()]);
    Ok(())
}

/// Mount Shelbi's `shelbi-docs` skill for every agent, after the agent's own
/// skills (so the reserved name wins over a project skill of the same name):
/// `.claude/skills/shelbi-docs/` for Claude Code and `.agents/skills/
/// shelbi-docs/` for Codex. OpenCode workers get theirs in
/// `.shelbi/opencode/skills/` instead ([`opencode`]).
fn deploy_docs_skill(host: &Host, dir: AgentDir<'_>, role_skills: &Path) -> Result<()> {
    let plugin = crate::docs_plugin::resolve_docs_plugin();
    for warning in &plugin.warnings {
        eprintln!("shelbi: warning: {warning}");
        tracing::warn!("{warning}");
    }
    let reserved = crate::docs_plugin::DOCS_PLUGIN_NAME;
    warn_reserved_role_skill(role_skills, reserved, "Shelbi's docs skill");
    clear_legacy_docs_skill(host, dir)?;
    mount_reserved_skill_copies(
        host,
        dir,
        reserved,
        plugin.skill(),
        "Shelbi's docs skill is not mounted for Claude Code or Codex",
    )
}

/// Remove the copies of the docs skill an earlier Shelbi mounted under its
/// pre-rename name ([`crate::docs_plugin::LEGACY_DOCS_PLUGIN_NAME`]), so an
/// agent has `shelbi-docs` only, never both. A git-tracked one is the
/// user's and stays.
pub(crate) fn clear_legacy_docs_skill(host: &Host, dir: AgentDir<'_>) -> Result<()> {
    let legacy = crate::docs_plugin::LEGACY_DOCS_PLUGIN_NAME;
    for rel in [format!(".claude/skills/{legacy}"), format!(".agents/skills/{legacy}")] {
        let path = dir.path().join(&rel);
        if worktree_entry_exists(host, &path) && !dir.is_users(host, &rel) {
            remove_worktree_entry(host, &path)?;
            dir.forget(&rel)?;
        }
    }
    Ok(())
}

/// Warn when the agent's own `skills/` carries an entry under a name Shelbi
/// reserves (`what` names Shelbi's skill in the message).
fn warn_reserved_role_skill(role_skills: &Path, reserved: &str, what: &str) {
    let role_collision = role_skills.join(reserved);
    if role_collision.exists() {
        eprintln!(
            "shelbi: warning: suppressing project skill `{reserved}` at {}; the name is reserved for {what}",
            role_collision.display()
        );
    }
}

/// Write a reserved Shelbi skill's `SKILL.md` (`skill`) as a real file at
/// `.claude/skills/<reserved>/` and `.agents/skills/<reserved>/`, record the
/// `.claude/skills/` copy as Shelbi-owned, and keep both out of `git status`.
///
/// Non-destructive discipline: the reserved name is Shelbi's own, so
/// warn-then-overwrite is acceptable here, but ONLY when the collision isn't a
/// git-tracked user file. If a user has committed a skill of the reserved
/// name, we never rewrite it on disk (that would dirty the tree / destroy
/// tracked content); `tracked_note` says what that means for Shelbi's copy.
/// When we do mount, we first remove any pre-existing entry (e.g. a symlink
/// `refresh_agent_skills` mounted from the agent's own `skills/` source) so we
/// never write *through* a symlink into the source tree.
fn mount_reserved_skill_copies(
    host: &Host,
    dir: AgentDir<'_>,
    reserved: &str,
    skill: &str,
    tracked_note: &str,
) -> Result<()> {
    let mut owned_reserved: Vec<String> = Vec::new();
    for dir_rel in [
        format!(".claude/skills/{reserved}"),
        format!(".agents/skills/{reserved}"),
    ] {
        let dir_dest = dir.path().join(&dir_rel);
        let skill_dest = dir_dest.join("SKILL.md");
        if dir.is_users(host, &dir_rel) {
            eprintln!(
                "shelbi: warning: reserved skill `{reserved}` collides with the user's own skill at {}; leaving it in place ({tracked_note})",
                dir_dest.display()
            );
            tracing::warn!(
                skill = reserved,
                path = %dir_dest.display(),
                "reserved system skill collides with the user's own skill; not overwriting on disk",
            );
            continue;
        }
        if read_worktree_text(host, &skill_dest)?.is_some_and(|existing| existing != skill) {
            eprintln!(
                "shelbi: warning: suppressing colliding skill `{reserved}` at {}; Shelbi's system skill takes precedence",
                skill_dest.display()
            );
        }
        // Remove any existing entry (real dir or symlink) before writing our
        // real copy, so a symlink mounted by `refresh_agent_skills` doesn't
        // relay the write into its source.
        remove_worktree_entry(host, &dir_dest)?;
        if let Some(parent) = Path::new(&dir_rel).parent() {
            dir.note_dirs(&parent.to_string_lossy())?;
        }
        write_worktree_text(host, &skill_dest, skill, "system-skill")?;
        dir.record(&dir_rel)?;
        owned_reserved.push(dir_rel);
    }

    // Record the `.claude/skills/` copy as Shelbi-owned so a later dispatch
    // clears it via the manifest, and keep every Shelbi-mounted path out of
    // the worktree's `git status`.
    if owned_reserved
        .iter()
        .any(|r| r == &format!(".claude/skills/{reserved}"))
    {
        add_owned_skill(host, dir.path(), reserved)?;
    }
    let _ = gitignore_worktree_paths(host, dir, &owned_reserved);
    Ok(())
}

/// Stage (or, when `enabled` is false, remove) the `shelbi-awareness` plugin
/// in the orchestrator's workdir. Returns whether a complete bundle is staged,
/// which is what the launch keys its `--plugin-dir` and bootstrap prompt on: a
/// failed stage falls back to the v1 self-driven drain rather than pointing
/// Claude at a missing plugin. The directory sits under the already-ignored
/// `.claude/shelbi-system-plugins/`.
pub fn deploy_orchestrator_awareness_plugin(
    host: &Host,
    workdir: &Path,
    enabled: bool,
) -> Result<bool> {
    let root = workdir.join(ORCHESTRATOR_AWARENESS_PLUGIN_REL);
    // Start clean either way, so a file dropped from the bundle (or the whole
    // plugin, after switching back to v1) never lingers.
    remove_worktree_entry(host, &root)?;
    if !enabled {
        return Ok(false);
    }
    let plugin = crate::awareness_plugin::resolve_awareness_plugin();
    for warning in &plugin.warnings {
        eprintln!("shelbi: warning: {warning}");
        tracing::warn!("{warning}");
    }
    for (rel, body) in &plugin.files {
        write_worktree_text(host, &root.join(rel), body, "awareness-plugin")?;
    }
    Ok(true)
}

/// Stage (or, when `enabled` is false, remove) the Grok orchestrator's Stop
/// hook at [`ORCHESTRATOR_GROK_STOP_HOOK_REL`].
///
/// Only Stop. There is no prompt hook: on Grok 1.0.106 a `UserPromptSubmit`
/// hook acks and then the text is discarded. The orchestrator workdir is
/// `~/.shelbi/projects/<name>/`, which is not a git checkout, so the file
/// does not land on workspace agents. Grok skips project hooks in that
/// directory until the folder is trusted; the orchestrator launch passes
/// `--trust`. It loads no project hooks from `$HOME` itself, and this cwd
/// is under the home directory without being `$HOME`.
pub fn deploy_orchestrator_grok_stop_hook(host: &Host, workdir: &Path, enabled: bool) -> Result<()> {
    let dest = workdir.join(ORCHESTRATOR_GROK_STOP_HOOK_REL);
    if !enabled {
        return remove_worktree_entry(host, &dest);
    }
    write_worktree_text(host, &dest, GROK_STOP_HOOK_BODY, "grok-stop-hook")
}

/// Wrap `handoff` in a `<system-reminder>` block and append it to
/// `composed`. The block is rendered as plain text — the orchestrator's
/// claude runtime renders it as a system-reminder in the conversation
/// transcript, which is exactly how we want the next instance to read
/// it (load-bearing context from the previous instance, distinct from
/// the evergreen instructions above it).
///
/// Pure on its inputs so it's unit-testable without a real handoff
/// file on disk.
fn splice_orchestrator_handoff(composed: &str, handoff: &str) -> String {
    let mut out = String::with_capacity(composed.len() + handoff.len() + 64);
    out.push_str(composed);
    if !composed.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str("<system-reminder>\n");
    out.push_str(handoff);
    if !handoff.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("</system-reminder>\n");
    out
}

/// Write `instructions` to `<root>/.claude/agent-instructions.md` so the
/// orchestrator's claude launch can read it with `--append-system-prompt-file`
/// (the worker path no longer stages this file — see [`deploy_agent_context`]).
/// Mirrors [`write_worktree_text`]'s local-vs-remote split.
pub fn deploy_agent_instructions(host: &Host, worktree: &Path, instructions: &str) -> Result<()> {
    let claude_dir = worktree.join(".claude");
    let dest_path = claude_dir.join("agent-instructions.md");
    match host {
        Host::Local => {
            std::fs::create_dir_all(&claude_dir).map_err(Error::Io)?;
            std::fs::write(&dest_path, instructions).map_err(Error::Io)?;
            Ok(())
        }
        Host::Ssh { host: ssh_host } => scp_text_to_remote(
            ssh_host,
            &claude_dir.to_string_lossy(),
            &dest_path.to_string_lossy(),
            instructions,
            "agent-instructions",
        ),
    }
}

/// Assemble the canonical startup prompt every worker runner receives: the
/// selected agent's composed instructions inlined at the very top and marked
/// authoritative, followed by the generated task/workflow context.
///
/// This is the single prompt hierarchy for *all* runners and *both* delivery
/// paths (launch-seeded file and paste/fallback). Claude no longer gets a
/// separate `--append-system-prompt` copy and non-Claude runners no longer read
/// their role out of `.claude/agent-instructions.md`, so the selected agent's
/// charter is delivered exactly once and identically everywhere (task #1315).
/// The selected agent — not the generated task/gate wording — defines the
/// worker's role, required work, and completion criteria; the authoritative
/// framing keeps a generic gate/task prompt from steering a specialized agent
/// off its charter.
///
/// `instructions` is `None` only when no agent was selected (embed tests); the
/// startup prompt is then just the task `prompt`, byte-identical to the old
/// no-agent path.
fn render_startup_prompt(instructions: Option<&str>, agent: Option<&str>, prompt: &str) -> String {
    let mut out = String::new();
    if let Some(instructions) = instructions {
        let role = match agent {
            Some(agent) => format!("You are the `{agent}` agent for this Shelbi workspace. "),
            None => String::new(),
        };
        out.push_str(&format!(
            "{role}The instructions in the AGENT INSTRUCTIONS block below are \
             authoritative: they define your role, the work required of you, and \
             what counts as completion. Where the task and workflow context that \
             follows the block appears to ask for a different role, a different \
             scope, or a different bar for completion, these instructions win.\n\n"
        ));
        out.push_str("===== BEGIN AGENT INSTRUCTIONS =====\n\n");
        out.push_str(instructions.trim_end());
        out.push_str("\n\n===== END AGENT INSTRUCTIONS =====\n\n---\n\n");
    }
    out.push_str(prompt);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn deploy_startup_prompt(host: &Host, worktree: &Path, prompt: &str) -> Result<()> {
    let dest_path = worktree.join(WORKTREE_STARTUP_PROMPT_REL);
    let dest_dir = dest_path.parent().ok_or_else(|| {
        Error::Other(format!(
            "invalid startup prompt path `{WORKTREE_STARTUP_PROMPT_REL}`"
        ))
    })?;
    match host {
        Host::Local => {
            std::fs::create_dir_all(dest_dir)
                .map_err(|e| Error::Other(format!("startup prompt delivery failure: {e}")))?;
            std::fs::write(&dest_path, prompt)
                .map_err(|e| Error::Other(format!("startup prompt delivery failure: {e}")))?;
            Ok(())
        }
        Host::Ssh { host: ssh_host } => scp_text_to_remote(
            ssh_host,
            &dest_dir.to_string_lossy(),
            &dest_path.to_string_lossy(),
            prompt,
            "startup-prompt",
        )
        .map_err(|e| Error::Other(format!("startup prompt delivery failure: {e}"))),
    }
}

/// Mount the entries of `skills_src` into `<worktree>/.claude/skills/`,
/// refreshing *only Shelbi's own* mounts and never touching user-authored
/// content that Shelbi didn't place.
///
/// Ownership is tracked in a per-worktree manifest
/// ([`WORKTREE_OWNED_SKILLS_REL`]): each call removes the entries it
/// mounted last time, then mounts the current agent's `skills/` entries and
/// records the new set. The `.claude/skills/` directory itself is never
/// `rm -rf`'d — a user's `.claude/skills/my-skill/` survives across any
/// number of dispatches, mirroring the own-only-what-you-own discipline of
/// [`wire_settings_local`].
///
/// Mount mechanism: local hosts symlink each entry to its source under the
/// Shelbi-managed agent `skills/` dir (never committed, single source of
/// truth); remote hosts copy (the source lives on the hub, so a symlink
/// would dangle). Either way the mounted names are added to the worktree's
/// git exclude so they never show as changes in `git status`.
///
/// Collision: if a pre-existing entry occupies a name Shelbi wants to mount,
/// Shelbi's version wins for that name UNLESS the existing entry is
/// git-tracked — in which case we never overwrite it on disk (that would
/// dirty the tree / destroy tracked content); we log a warning and skip.
///
/// A non-existent or empty `skills_src` just produces no Shelbi mounts — the
/// v1 default agents ship with no skills, so this is the normal happy path.
pub(crate) fn refresh_agent_skills(host: &Host, dir: AgentDir<'_>, skills_src: &Path) -> Result<()> {
    let worktree = dir.path();
    let skills_dir = worktree.join(".claude").join("skills");

    // Remove ONLY the entries Shelbi mounted on a previous dispatch (a
    // carry-over from a different agent on the same workspace). We never touch
    // entries Shelbi didn't place, and never remove the dir itself.
    unmount_owned_skills(host, dir)?;

    // Always ensure the destination exists — even with no skills we want
    // `.claude/skills/` present so the runner's skill loader doesn't trip on a
    // missing path. In the user's own folder, the directories made here are
    // recorded so removing the workspace takes them out again.
    dir.note_dirs(WORKTREE_AGENT_SKILLS_REL)?;
    let skills_str = skills_dir.to_string_lossy().into_owned();
    let mkdir = shelbi_ssh::run(host, ["mkdir", "-p", &skills_str]).map_err(Error::Io)?;
    if !mkdir.status.success() {
        return Err(Error::Command {
            cmd: format!("mkdir -p {skills_str}"),
            status: mkdir.status.to_string(),
            stderr: String::from_utf8_lossy(&mkdir.stderr).into_owned(),
        });
    }

    let mut owned: Vec<String> = Vec::new();
    if skills_src.is_dir() {
        for entry in std::fs::read_dir(skills_src).map_err(Error::Io)? {
            let entry = entry.map_err(Error::Io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let dest = skills_dir.join(&name);
            // After removing prev-owned entries above, anything still present at
            // this name is user content Shelbi didn't place — a collision. In the
            // user's own folder every such entry is theirs.
            let rel = format!(".claude/skills/{name}");
            if worktree_entry_exists(host, &dest) {
                if dir.is_users(host, &rel) {
                    eprintln!(
                        "shelbi: warning: skill `{name}` collides with the user's own skill at {}; leaving the user's version in place (Shelbi's skill is not mounted for this name)",
                        dest.display()
                    );
                    tracing::warn!(
                        skill = %name,
                        path = %dest.display(),
                        "skipping Shelbi skill mount over the user's own skill",
                    );
                    continue;
                }
                eprintln!(
                    "shelbi: warning: mounting Shelbi skill `{name}` over a pre-existing untracked entry at {}",
                    dest.display()
                );
                tracing::warn!(
                    skill = %name,
                    path = %dest.display(),
                    "overwriting an untracked entry with a Shelbi skill mount",
                );
                remove_worktree_entry(host, &dest)?;
            }
            mount_skill_entry(host, &entry.path(), &dest)?;
            dir.record(&rel)?;
            owned.push(name);
        }
    }

    write_owned_skills(host, worktree, &owned)?;

    // Keep every Shelbi-mounted path — plus the worktree's `.shelbi/` scratch
    // (which holds the manifest) — out of `git status` in the user's repo.
    let mut ignore_rels: Vec<String> = owned
        .iter()
        .map(|n| format!(".claude/skills/{n}"))
        .collect();
    ignore_rels.push(".shelbi/".to_string());
    let _ = gitignore_worktree_paths(host, dir, &ignore_rels);
    Ok(())
}

/// Remove the `.claude/skills/` entries Shelbi mounted on an earlier dispatch,
/// by its manifest. In the user's own folder, one they have changed or put
/// their own in place of is theirs now, and stays.
fn unmount_owned_skills(host: &Host, dir: AgentDir<'_>) -> Result<()> {
    for name in &read_owned_skills(host, dir.path())? {
        let rel = format!("{WORKTREE_AGENT_SKILLS_REL}/{name}");
        let theirs = matches!(dir, AgentDir::Folder(_)) && dir.is_users(host, &rel);
        if !theirs {
            remove_worktree_entry(host, &dir.path().join(&rel))?;
        }
        dir.forget(&rel)?;
    }
    Ok(())
}

/// Mount a single skill source entry at `dest`. Local hosts symlink (an
/// absolute link to the Shelbi-managed source — never committed, single
/// source of truth); remote hosts copy, since the source lives on the hub and
/// a symlink would dangle. `dest` must not already exist (callers clear stale
/// or colliding entries first).
fn mount_skill_entry(host: &Host, src: &Path, dest: &Path) -> Result<()> {
    match host {
        Host::Local => {
            // Defensive: a stale entry here would make symlink() fail with
            // EEXIST. Callers already clear owned/colliding entries; clear any
            // straggler too so the mount is idempotent.
            if dest.symlink_metadata().is_ok() {
                remove_worktree_entry(host, dest)?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(src, dest).map_err(Error::Io)?;
            #[cfg(not(unix))]
            copy_skill_local(src, dest)?;
            Ok(())
        }
        Host::Ssh { host: ssh_host } => {
            if src.is_dir() {
                let dest_str = dest.to_string_lossy().into_owned();
                let mkdir = shelbi_ssh::run(host, ["mkdir", "-p", &dest_str]).map_err(Error::Io)?;
                if !mkdir.status.success() {
                    return Err(Error::Command {
                        cmd: format!("ssh {ssh_host} mkdir -p {dest_str}"),
                        status: mkdir.status.to_string(),
                        stderr: String::from_utf8_lossy(&mkdir.stderr).into_owned(),
                    });
                }
                copy_dir_contents_to_remote(ssh_host, src, dest)?;
            } else {
                let dest_str = dest.to_string_lossy().into_owned();
                let dest_uri = scp_remote_target(ssh_host, &dest_str);
                let out = scp(ssh_host, src, &dest_uri)?;
                if !out.status.success() {
                    return Err(Error::Command {
                        cmd: format!("scp {} {dest_uri}", src.display()),
                        status: out.status.to_string(),
                        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                    });
                }
            }
            Ok(())
        }
    }
}

/// `rm -rf` a single worktree entry (a skill mount or manifest-listed name).
/// Idempotent — succeeds whether the path exists or not. Never called on the
/// `.claude/skills/` directory itself, only on individual entries.
fn remove_worktree_entry(host: &Host, path: &Path) -> Result<()> {
    let p = path.to_string_lossy().into_owned();
    let rm = shelbi_ssh::run(host, ["rm", "-rf", &p]).map_err(Error::Io)?;
    if !rm.status.success() {
        return Err(Error::Command {
            cmd: format!("rm -rf {p}"),
            status: rm.status.to_string(),
            stderr: String::from_utf8_lossy(&rm.stderr).into_owned(),
        });
    }
    Ok(())
}

/// True iff a filesystem entry (including a broken symlink) exists at `path`
/// on `host`. Local hosts stat without following; remote hosts probe with
/// `test -e || test -L` so a dangling link still reads as present.
fn worktree_entry_exists(host: &Host, path: &Path) -> bool {
    match host {
        Host::Local => path.symlink_metadata().is_ok(),
        Host::Ssh { .. } => {
            let q = shelbi_core::shell_escape(&path.to_string_lossy());
            shelbi_ssh::run(host, ["sh", "-c", &format!("test -e {q} || test -L {q}")])
                .map(|o| o.status.success())
                .unwrap_or(false)
        }
    }
}

/// Read the per-worktree manifest of Shelbi-owned `.claude/skills/` entry
/// names (one per line). Absent manifest → empty set.
fn read_owned_skills(host: &Host, worktree: &Path) -> Result<Vec<String>> {
    let manifest = worktree.join(WORKTREE_OWNED_SKILLS_REL);
    Ok(read_worktree_text(host, &manifest)?
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}

/// Overwrite the per-worktree owned-skills manifest with `names`.
fn write_owned_skills(host: &Host, worktree: &Path, names: &[String]) -> Result<()> {
    let manifest = worktree.join(WORKTREE_OWNED_SKILLS_REL);
    let mut body = String::new();
    for n in names {
        body.push_str(n);
        body.push('\n');
    }
    write_worktree_text(host, &manifest, &body, "owned-skills")
}

/// Append `name` to the owned-skills manifest if not already present.
fn add_owned_skill(host: &Host, worktree: &Path, name: &str) -> Result<()> {
    let mut owned = read_owned_skills(host, worktree)?;
    if !owned.iter().any(|n| n == name) {
        owned.push(name.to_owned());
        write_owned_skills(host, worktree, &owned)?;
    }
    Ok(())
}

/// Add `rels` (worktree-relative paths) to the worktree's git exclude file so
/// Shelbi's never-committed mounts don't show as untracked changes in
/// `git status`. Uses `info/exclude` (git's personal, never-committed,
/// never-shared-via-push ignore file) resolved against the worktree — unlike
/// appending to the repo's `.gitignore`, which is a tracked working file whose
/// uncommitted edits don't even propagate into a linked worktree.
///
/// Fully best-effort: a non-git worktree or any git/IO failure is swallowed
/// (callers invoke via `let _ =`), because a dirty `git status` is a cosmetic
/// nuisance, not a reason to fail a dispatch.
///
/// Only in a worktree: nothing runs git in a No Git project's folder, and its
/// exclude file, if it has one, is the user's.
fn gitignore_worktree_paths(host: &Host, dir: AgentDir<'_>, rels: &[String]) -> Result<()> {
    let AgentDir::Checkout(worktree) = dir else {
        return Ok(());
    };
    if rels.is_empty() {
        return Ok(());
    }
    let wt = worktree.to_string_lossy().into_owned();
    let out = match shelbi_ssh::run(
        host,
        ["git", "-C", &wt, "rev-parse", "--git-path", "info/exclude"],
    ) {
        Ok(out) if out.status.success() => out,
        // Not a git repo, or git is unavailable — nothing to exclude.
        _ => return Ok(()),
    };
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Ok(());
    }
    // `--git-path` returns a path relative to the worktree (we passed `-C`) or
    // an absolute path (common when the git dir lives outside a linked
    // worktree). Resolve against the worktree in the relative case.
    let exclude_path = if Path::new(&raw).is_absolute() {
        PathBuf::from(&raw)
    } else {
        worktree.join(&raw)
    };
    let existing = read_worktree_text(host, &exclude_path)?.unwrap_or_default();
    let already: std::collections::HashSet<&str> =
        existing.lines().map(str::trim).collect();
    let to_add: Vec<&String> = rels.iter().filter(|r| !already.contains(r.as_str())).collect();
    if to_add.is_empty() {
        return Ok(());
    }
    let mut body = existing;
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    if !body.contains(SHELBI_EXCLUDE_HEADER) {
        body.push_str(SHELBI_EXCLUDE_HEADER);
        body.push('\n');
    }
    for rel in to_add {
        body.push_str(rel);
        body.push('\n');
    }
    write_worktree_text(host, &exclude_path, &body, "git-exclude")
}

/// Keep a worktree's `.shelbi/` scratch (runner hooks, markers, messages) out
/// of `git status`, in the worktree and in the repo it belongs to: the exclude
/// lives in the repo's shared `info/exclude`, and the repo's own `git status`
/// would otherwise list the `.shelbi/wt/` worktrees themselves. `workspace add`
/// calls this so a new project is clean before its first dispatch; dispatch
/// writes the same entry again from the skill-mount step. Best-effort, like
/// [`gitignore_worktree_paths`].
pub fn exclude_shelbi_scratch(host: &Host, worktree: &Path) {
    let _ = gitignore_worktree_paths(host, AgentDir::Checkout(worktree), &[".shelbi/".to_string()]);
}

/// Copy the skill `src` (a directory or a file) to `dest`, where nothing is
/// yet. A copy that fails partway is taken out again: a No Git project's folder
/// records a skill once it's mounted, so part of one left there would count as
/// the user's from then on. Local hosts mount skills via symlink
/// ([`mount_skill_entry`]), so this fallback is only reached on non-unix
/// targets where symlinks aren't available.
#[cfg(any(not(unix), test))]
fn copy_skill_local(src: &Path, dest: &Path) -> Result<()> {
    let copied = if src.is_dir() {
        std::fs::create_dir_all(dest).map_err(Error::Io).and_then(|()| copy_dir_contents_local(src, dest))
    } else {
        std::fs::copy(src, dest).map(drop).map_err(Error::Io)
    };
    if copied.is_err() {
        let _ = remove_worktree_entry(&Host::Local, dest);
    }
    copied
}

/// Recursively copy the contents of `src` (a directory) into `dest`, which
/// must already exist ([`copy_skill_local`]).
#[cfg(any(not(unix), test))]
fn copy_dir_contents_local(src: &Path, dest: &Path) -> Result<()> {
    for entry in std::fs::read_dir(src).map_err(Error::Io)? {
        let entry = entry.map_err(Error::Io)?;
        let file_type = entry.file_type().map_err(Error::Io)?;
        let entry_path = entry.path();
        let target = dest.join(entry.file_name());
        if file_type.is_dir() {
            std::fs::create_dir_all(&target).map_err(Error::Io)?;
            copy_dir_contents_local(&entry_path, &target)?;
        } else {
            std::fs::copy(&entry_path, &target).map_err(Error::Io)?;
        }
    }
    Ok(())
}

/// Copy the local `src` to `dest` ([`scp_remote_target`]) on `ssh_host`. It
/// opens a connection of its own, signing in as every other one there does, once
/// the shared one is in: a sign-in that waits for an approval would hold `scp`
/// up.
fn scp(ssh_host: &str, src: &Path, dest: &str) -> Result<std::process::Output> {
    let host = Host::Ssh { host: ssh_host.to_string() };
    if let Some(failed) = shelbi_ssh::not_ready(&host, shelbi_ssh::SIGN_IN_DEADLINE).map_err(Error::Io)? {
        return Ok(failed);
    }
    shelbi_ssh::output(scp_command(ssh_host, src, dest)).map_err(Error::Io)
}

fn scp_command(ssh_host: &str, src: &Path, dest: &str) -> std::process::Command {
    let mut cmd = shelbi_core::platform::command("scp");
    cmd.args(shelbi_ssh::connection_opts(ssh_host));
    // -q quiets scp's progress chatter; -B disables interactive prompts
    // (we expect keys via ssh-agent).
    cmd.arg("-q").arg("-B").arg(src).arg(dest);
    cmd
}

/// Recursively copy `src` (a directory's contents) into a remote `dest`
/// over SCP. v1 default agents ship with empty skills, so this happy
/// path is normally a no-op; when users start populating `skills/` the
/// tree is expected to be small (a handful of `.md`s + maybe an
/// `assets/` dir). Per-file SCP is plenty.
fn copy_dir_contents_to_remote(ssh_host: &str, src: &Path, dest: &Path) -> Result<()> {
    for entry in std::fs::read_dir(src).map_err(Error::Io)? {
        let entry = entry.map_err(Error::Io)?;
        let file_type = entry.file_type().map_err(Error::Io)?;
        let entry_path = entry.path();
        let target = dest.join(entry.file_name());
        let target_str = target.to_string_lossy().into_owned();
        if file_type.is_dir() {
            let mkdir = shelbi_ssh::run(
                &Host::Ssh {
                    host: ssh_host.to_string(),
                },
                ["mkdir", "-p", &target_str],
            )
            .map_err(Error::Io)?;
            if !mkdir.status.success() {
                return Err(Error::Command {
                    cmd: format!("ssh {ssh_host} mkdir -p {target_str}"),
                    status: mkdir.status.to_string(),
                    stderr: String::from_utf8_lossy(&mkdir.stderr).into_owned(),
                });
            }
            copy_dir_contents_to_remote(ssh_host, &entry_path, &target)?;
        } else {
            let dest_uri = scp_remote_target(ssh_host, &target_str);
            let out = scp(ssh_host, &entry_path, &dest_uri)?;
            if !out.status.success() {
                return Err(Error::Command {
                    cmd: format!("scp {} {dest_uri}", entry_path.display()),
                    status: out.status.to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                });
            }
        }
    }
    Ok(())
}

/// Build the `cd <wt> && … exec $SHELL -lc <launch>` line we send into
/// the remote tmux pane, prefixing the exec with `SHELBI_HUB_SOCK=<path>`
/// so the agent picks up the SSH-reverse-forwarded hub socket
/// ([`shelbi_state::remote_hub_socket_path`], default
/// `/tmp/shelbi-hub-<uid>.sock`). Worker→hub events (`pane_alive=false`,
/// future verbs) flow through that socket; with no `SHELBI_HUB_SOCK` set
/// the agent's instructions paragraph falls through to a no-op and loss
/// is accepted (the spec calls this "best-effort + hub-side detection").
///
/// Inputs to [`local_pane_tmux_argv`] — mirrors the local dispatch
/// path's tmux invocation exactly so tests can assert on the argv shape
/// without spinning up a tmux server.
pub struct LocalDispatchArgs<'a> {
    /// The workspace's session target; names the session the agent runs under.
    target: &'a SessionTarget,
    /// The workspace's name, injected as `SHELBI_WORKSPACE`
    /// ([`shelbi_state::WORKSPACE_ENV`]) so a `shelbi job` the agent starts
    /// records which worker to report back to.
    workspace: &'a str,
    /// The worktree the agent starts in (the session's cwd).
    worktree: &'a Path,
    /// The workspace's own directory when the agent starts in a No Git
    /// project's folder instead, given to its hooks as
    /// `SHELBI_WORKSPACE_DIR` ([`WORKSPACE_DIR_ENV`]).
    scratch: Option<&'a Path>,
    /// The agent launch command line (runner invocation with its startup-prompt
    /// seeding), as built by [`workspace_launch_command_with_startup_prompt`] —
    /// the same builder the remote path uses, so the two can't drift.
    launch: &'a str,
    task_id: &'a str,
    /// The dispatched agent (role). Injected as `SHELBI_AGENT` so the agent's
    /// Phase 7 hooks and any downstream resolution see the dispatched role.
    /// `None` on a bare (agentless) launch.
    agent: Option<&'a str>,
    project: &'a str,
    hub_sock: &'a str,
    /// Deterministic dev-server port for a review workspace, injected as
    /// `PORT`. `None` on the dev path (no `PORT`).
    port: Option<u16>,
    /// Hub-side path the `shelbi __review-serve` wrapper records the review
    /// server's pgid to, injected as `SHELBI_REVIEW_PGID_FILE`. `Some` only on a
    /// local review slot; `None` otherwise (the var is then omitted).
    review_pgid_file: Option<&'a str>,
    /// See [`LaunchIdentity::hub_identity`].
    hub_identity: Option<&'a Path>,
}

impl LocalDispatchArgs<'_> {
    /// Map this local-dispatch spec to a session-process [`SpawnSpec`]. The
    /// per-dispatch variables (the [`LaunchIdentity`] set, `SHELBI_HUB_SOCK`,
    /// and `PORT` / the review pgid file when set) plus
    /// `SHELBI_MANAGED_CONTEXT=1` (so the commit guard governs the agent) are
    /// placed as an env prefix before an `exec` of the runner launch line under
    /// a login shell (for the user's PATH), the POSIX idiom the remote path
    /// (`remote_cd_launch`) also uses. The session's cwd is the worktree, so the
    /// agent starts in it directly. The session is named with the plan's
    /// readable convention `<project>/ws/<workspace>`, matching what every later
    /// `SessionTarget`-derived lookup resolves to.
    pub(crate) fn to_session_spawn_spec(&self) -> shelbi_session::SpawnSpec {
        let identity = LaunchIdentity {
            project: self.project,
            workspace: self.workspace,
            task_id: self.task_id,
            agent: self.agent,
            hub_identity: self.hub_identity,
        };
        let mut env_prefix = format!(
            "{identity}SHELBI_HUB_SOCK={} SHELBI_MANAGED_CONTEXT=1 LANG=C.UTF-8",
            shelbi_agent::shell_escape(self.hub_sock),
            identity = identity.env_prefix(),
        );
        if let Some(port) = self.port {
            env_prefix.push_str(&format!(" PORT={port}"));
        }
        if let Some(scratch) = self.scratch {
            env_prefix.push_str(&format!(
                " {WORKSPACE_DIR_ENV}={}",
                shelbi_agent::shell_escape(&scratch.to_string_lossy()),
            ));
        }
        if let Some(pgid_file) = self.review_pgid_file {
            env_prefix.push_str(&format!(
                " {}={}",
                shelbi_state::REVIEW_SERVE_PGID_FILE_ENV,
                shelbi_agent::shell_escape(pgid_file),
            ));
        }
        // `$SHELL -lc` (login shell) so the agent picks up the user's PATH; the
        // env-prefix-before-`exec` scopes the per-dispatch vars to the runner.
        let shell = crate::local_login_shell();
        // Windows' shell is a path like `C:\Program Files\Git\bin\sh.exe`,
        // which needs quoting inside the line.
        let inner_shell = if cfg!(windows) { shelbi_agent::shell_escape(&shell) } else { shell.clone() };
        let line = format!(
            "{env_prefix} exec {inner_shell} -lc {launch}",
            launch = shelbi_agent::shell_escape(self.launch),
        );
        let (cols, rows) = crate::session_process_backend::SessionProcessBackend::default_size();
        shelbi_session::SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: crate::session_process_backend::session_name(self.target),
            cwd: self.worktree.to_path_buf(),
            cols,
            rows,
            task: Some(self.task_id.to_string()),
            raw_output_log: false,
            child_argv: vec![shell, "-lc".to_string(), line],
        }
    }
}

/// Who a worker session is: the project, workspace, task and agent its launch
/// names in its environment. Both dispatch paths (local and remote) build their
/// env prefix from this one place, so the two can't drift.
///
/// Every variable is set explicitly, never inherited: the session's
/// environment comes from whatever started it (the hub daemon, a TUI), and one
/// started inside another project's pane carried that project's
/// `SHELBI_PROJECT`, so a worker's bare `shelbi job run` filed its job under
/// the other project and the result never reached the worker
/// (`worker-env-stale-shelbi-project`).
pub(crate) struct LaunchIdentity<'a> {
    pub project: &'a str,
    pub workspace: &'a str,
    pub task_id: &'a str,
    /// The dispatched agent (role), `None` on a bare (agentless) launch.
    pub agent: Option<&'a str>,
    /// The file on the worker's machine its identity for the hub was left in
    /// ([`HUB_IDENTITY_REL`]). Any account can read a command line, so the line
    /// names the file, and removes it once it has been read.
    pub hub_identity: Option<&'a Path>,
}

/// Where a launch leaves the session's [`shelbi_state::session_identity`] for
/// its launch line to pick up, in the workspace's own directory. Readable by the
/// user only, and gone once the session has started.
const HUB_IDENTITY_REL: &str = ".shelbi/hub-identity";

impl LaunchIdentity<'_> {
    /// `TASK_ID=… PROJECT=… SHELBI_PROJECT=… SHELBI_SESSION=shelbi-<p>
    /// SHELBI_WORKSPACE=… [SHELBI_AGENT=…] `, shell-escaped, with a trailing
    /// space. `SHELBI_PROJECT` is what every `shelbi` command resolves its
    /// project from; `PROJECT` is the older spelling hooks and the job router
    /// read. `SHELBI_SESSION` names the project's session, as the
    /// orchestrator's launch does.
    pub(crate) fn env_prefix(&self) -> String {
        let esc = shelbi_agent::shell_escape;
        let mut out = format!(
            "TASK_ID={task} PROJECT={proj} SHELBI_PROJECT={proj} SHELBI_SESSION={sess} {ws_var}={ws} ",
            task = esc(self.task_id),
            proj = esc(self.project),
            sess = esc(&format!("shelbi-{}", self.project)),
            ws_var = shelbi_state::WORKSPACE_ENV,
            ws = esc(self.workspace),
        );
        if let Some(agent) = self.agent {
            out.push_str(&format!("SHELBI_AGENT={} ", esc(agent)));
        }
        if let Some(file) = self.hub_identity {
            let file = esc(&file.to_string_lossy());
            out.push_str(&format!(
                "{var}=\"$(cat {file} && rm -f {file})\" ",
                var = shelbi_state::session_identity::HUB_IDENTITY_ENV,
            ));
        }
        out
    }
}

/// Runs under any POSIX shell, and `exec`s the remote user's own login shell for
/// the agent.
///
/// We park the assignment immediately before `exec` so it scopes to the
/// agent process (the surrounding `$SHELL -lc` strips its own
/// environment otherwise — env-prefix-before-exec is the POSIX idiom
/// for "set var for THIS command only and inherit it"). `port`, when
/// `Some`, is injected as `PORT` in the same env prefix (review
/// workspaces); dev workspaces pass `None`.
///
/// `host` selects how the worker reaches the hub. The pane always gets
/// `SHELBI_HUB_ADDR` (scheme-tagged: `unix:<path>` or `tcp:<addr>:<port>`) so
/// the send helper can dispatch either transport; on a Unix-forward host we
/// *also* set the legacy `SHELBI_HUB_SOCK` so the plain `nc -U "$SHELBI_HUB_SOCK"`
/// path keeps working unchanged. A TCP-fallback host (Tailscale SSH) gets only
/// `SHELBI_HUB_ADDR`, since there is no usable Unix landing socket there.
/// `forward_pin` is the machine's `forward:` setting, which beats any persisted
/// decision. `identity` names the worker ([`LaunchIdentity`]).
fn remote_cd_launch(
    host: &Host,
    forward_pin: Option<shelbi_core::ForwardMode>,
    identity: &LaunchIdentity<'_>,
    worktree: &Path,
    launch: &str,
    port: Option<u16>,
) -> String {
    let hub_env = remote_hub_env_prefix(host, forward_pin);
    // The same project / workspace / task identity a local worker gets, so a
    // remote worker's `shelbi job run` files under its own project too.
    let identity_env = identity.env_prefix();
    // Review workspaces (Some port) pin a deterministic dev-server PORT so the
    // review agent binds a slot that won't collide with a concurrent review
    // workspace. Dev workspaces pass `None` and get none.
    let port_env = match port {
        Some(p) => format!("PORT={p} "),
        None => String::new(),
    };
    // `SHELBI_MANAGED_CONTEXT=1` marks this as a Shelbi-managed pane so the
    // commit guard governs the agent (a no-op in a plain shell). See `githook`.
    format!(
        "cd {wd} && LANG=C.UTF-8 SHELBI_MANAGED_CONTEXT=1 {identity_env}{port_env}{hub_env}exec \"${{SHELL:-/bin/sh}}\" -lc {launch}",
        wd = shelbi_agent::shell_escape(&worktree.to_string_lossy()),
        launch = shelbi_agent::shell_escape(launch),
    )
}

/// Build the `SHELBI_HUB_ADDR=… [SHELBI_HUB_SOCK=…] ` env prefix (trailing
/// space included) a remote pane needs to reach the hub daemon, resolving the
/// per-host forward decision. Shared by [`remote_cd_launch`] and the
/// `shelbi spawn` path so the two can't drift.
pub fn remote_hub_env_prefix(
    host: &Host,
    forward_pin: Option<shelbi_core::ForwardMode>,
) -> String {
    let hostname = match host {
        Host::Local => return String::new(),
        Host::Ssh { host } => host.as_str(),
    };
    match shelbi_state::remote_hub_endpoint(hostname, forward_pin) {
        endpoint @ shelbi_state::HubEndpoint::Unix(_) => {
            // Unix forward: set both the scheme-tagged addr and the legacy
            // SHELBI_HUB_SOCK path the existing worker snippets consume.
            let sock = match &endpoint {
                shelbi_state::HubEndpoint::Unix(p) => p.to_string_lossy().into_owned(),
                _ => unreachable!(),
            };
            format!(
                "SHELBI_HUB_ADDR={addr} SHELBI_HUB_SOCK={sock} ",
                addr = shelbi_agent::shell_escape(&endpoint.addr_env_value()),
                sock = shelbi_agent::shell_escape(&sock),
            )
        }
        endpoint @ shelbi_state::HubEndpoint::Tcp { .. } => {
            // TCP loopback: no Unix socket exists, so only the addr is set.
            format!(
                "SHELBI_HUB_ADDR={addr} ",
                addr = shelbi_agent::shell_escape(&endpoint.addr_env_value()),
            )
        }
    }
}

/// Construct the shell command that launches the agent runner for a workspace
/// pane — the single launch-command builder shared by BOTH host paths so the
/// local and remote dispatch flows can't drift:
///
/// - **Local** panes run the `shelbi open <ws> --as-pane` lifecycle wrapper,
///   which calls this to build the command it execs (see the wrapper in
///   `shelbi-cli`'s `open/pane.rs`).
/// - **Remote** panes have no shelbi binary to run the wrapper, so
///   [`deploy_and_spawn`] calls this directly and sends the result into the
///   pane via [`remote_cd_launch`].
///
/// `--permission-mode <mode>` is injected onto the runner's command line (via
/// [`shelbi_agent::with_permission_mode`]) rather than trusted to the rendered
/// `.claude/settings.json`: settings-based mode is fragile (silent fallback to
/// interactive on any I/O race or version regression), so the CLI flag is
/// authoritative and belongs to the spawn path where we already know the
/// project's mode.
///
/// A worker no longer receives `--append-system-prompt`: the selected agent's
/// instructions are inlined at the top of the startup prompt for every runner
/// (see [`render_startup_prompt`]) so the charter is delivered exactly once and
/// no runner gets a duplicate copy (task #1315). The orchestrator's own launch
/// path keeps its `--append-system-prompt` wiring (see
/// `orchestrator_launch_command`); it is unrelated to this worker builder.
pub fn workspace_launch_command(
    runner: &shelbi_core::AgentRunnerSpec,
    permissions_mode: Option<&str>,
    plan: &SessionPlan,
) -> String {
    workspace_launch_command_with_startup_prompt(runner, permissions_mode, plan, None)
}

pub fn workspace_launch_command_with_startup_prompt(
    runner: &shelbi_core::AgentRunnerSpec,
    permissions_mode: Option<&str>,
    plan: &SessionPlan,
    startup_prompt_rel: Option<&str>,
) -> String {
    workspace_launch_command_with_layer(runner, permissions_mode, plan, startup_prompt_rel, None)
}

/// [`workspace_launch_command_with_startup_prompt`], with an OpenCode runner
/// reading its config layer from `opencode_config_rel` (the worktree's
/// generated [`OPENCODE_CONFIG_REL`]) instead of inline config. Other
/// runners ignore it.
pub fn workspace_launch_command_with_layer(
    runner: &shelbi_core::AgentRunnerSpec,
    permissions_mode: Option<&str>,
    plan: &SessionPlan,
    startup_prompt_rel: Option<&str>,
    opencode_config_rel: Option<&str>,
) -> String {
    // Which conversation the pane runs. An id is Claude's or Grok's here:
    // OpenCode was given its session along with its title, and Codex its thread
    // along with its folder ([`with_recorded_session`]).
    let runner_with_mode = shelbi_agent::with_permission_mode(runner, permissions_mode);
    let runner_resolved = match plan {
        SessionPlan::Fresh { id: Some(id) } => shelbi_agent::with_session_id(&runner_with_mode, id),
        SessionPlan::Fresh { id: None } => runner_with_mode,
        SessionPlan::Resume { id, .. } => shelbi_agent::with_resume_id(&runner_with_mode, id),
        SessionPlan::Legacy => shelbi_agent::with_continue(&runner_with_mode, true),
    };
    let launch = match opencode_config_rel {
        Some(rel) if shelbi_agent::RunnerAdapter::for_spec(&runner_resolved).is_opencode() => {
            shelbi_agent::opencode_launch_command_with(
                &runner_resolved,
                shelbi_agent::OpenCodeConfigSource::File(rel),
            )
        }
        _ => shelbi_agent::launch_command(&runner_resolved),
    };
    with_startup_prompt(&launch, startup_prompt_rel, runner, plan.resumes())
}

fn effective_prompt_injection_for_spawn(
    runner: &shelbi_core::AgentRunnerSpec,
    resume: bool,
) -> shelbi_core::PromptInjectionSpec {
    if resume && shelbi_agent::RunnerAdapter::for_spec(runner).is_claude() {
        return shelbi_core::PromptInjectionSpec::paste();
    }
    runner.effective_prompt_injection()
}

fn with_startup_prompt(
    launch: &str,
    startup_prompt_rel: Option<&str>,
    runner: &shelbi_core::AgentRunnerSpec,
    resume: bool,
) -> String {
    let Some(rel) = startup_prompt_rel else {
        return launch.to_string();
    };
    match effective_prompt_injection_for_spawn(runner, resume).kind {
        PromptInjectionKind::PositionalArg => format!(
            "{launch} \"$(cat {rel})\"",
            rel = shelbi_agent::shell_escape(rel),
        ),
        PromptInjectionKind::FlagFile => {
            let spec = effective_prompt_injection_for_spawn(runner, resume);
            let flag = spec.flag.as_deref().unwrap_or("--message-file");
            format!(
                "{launch} {flag} {rel}",
                flag = shelbi_agent::shell_escape(flag),
                rel = shelbi_agent::shell_escape(rel),
            )
        }
        PromptInjectionKind::FlagValue => {
            let spec = effective_prompt_injection_for_spawn(runner, resume);
            let flag = spec.flag.as_deref().unwrap_or("--prompt");
            format!(
                "{launch} {flag} \"$(cat {rel})\"",
                flag = shelbi_agent::shell_escape(flag),
                rel = shelbi_agent::shell_escape(rel),
            )
        }
        PromptInjectionKind::Stdin => format!(
            "cat {rel} | {launch}",
            rel = shelbi_agent::shell_escape(rel),
        ),
        PromptInjectionKind::Paste => launch.to_string(),
    }
}

/// Build the `host:path` target scp expects, shell-escaping the *path*
/// half. scp splits its target on the first `:` and hands everything after
/// it to the remote login shell, which re-tokenizes it — so a spaced or
/// metacharacter path word-splits there exactly like an unescaped SSH argv
/// would. This is the one remote path shelbi drives that doesn't ride
/// through `shelbi_ssh` (and its per-arg escaping), so it escapes here.
fn scp_remote_target(ssh_host: &str, remote_path: &str) -> String {
    format!("{ssh_host}:{}", shelbi_agent::shell_escape(remote_path))
}

/// Push `body` to `remote_path` on `ssh_host`, ensuring `remote_dir`
/// exists first. Shared by the workspace-settings and agent-instructions
/// deploy paths so both go through the same scp + mkdir routine. `tag`
/// is folded into the local tempfile name so a crash mid-deploy leaves
/// debuggable breadcrumbs.
fn scp_text_to_remote(
    ssh_host: &str,
    remote_dir: &str,
    remote_path: &str,
    body: &str,
    tag: &str,
) -> Result<()> {
    // 1. Ensure the .claude/ dir exists on the remote.
    let mkdir = shelbi_ssh::run(
        &Host::Ssh {
            host: ssh_host.to_string(),
        },
        ["mkdir", "-p", remote_dir],
    )
    .map_err(Error::Io)?;
    if !mkdir.status.success() {
        return Err(Error::Command {
            cmd: format!("ssh {ssh_host} mkdir -p {remote_dir}"),
            status: mkdir.status.to_string(),
            stderr: String::from_utf8_lossy(&mkdir.stderr).into_owned(),
        });
    }

    // 2. Stage the body in a local tempfile, then scp it. The tempfile
    //    is in $TMPDIR so the local FS handles cleanup if we crash
    //    before unlinking it.
    let tmp_path = std::env::temp_dir().join(format!(
        "shelbi-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    ));
    std::fs::write(&tmp_path, body).map_err(Error::Io)?;

    // The local `tmp_path` is a real argv element to the local scp binary and
    // needs no escaping; the remote `remote_path` half does — see
    // [`scp_remote_target`].
    let dest = scp_remote_target(ssh_host, remote_path);
    let out = scp(ssh_host, &tmp_path, &dest);
    let _ = std::fs::remove_file(&tmp_path);
    let out = out?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("scp {} {dest}", tmp_path.display()),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Build the initial prompt: the task body + the loop-closing instructions
/// that tell the workspace how to rebase onto current `base_branch` (the task
/// workflow's resolved `git.base_branch`, see [`resolve_handoff_base_branch`])
/// and then mark itself done.
///
/// The handoff is a file marker, not a pane title or a `shelbi` CLI call.
/// The workspace writes its task id into `<worktree>/.shelbi/shelbi-ready`
/// (see [`workspace_ready_marker`]); the hub poller picks it up and moves the
/// task to the review column. This survives Claude's own OSC pane-title
/// writes and the Stop hook, both of which used to clobber a `shelbi:review`
/// title before the poller could read it, and it needs no `shelbi` binary on
/// the workspace host.
///
/// The rebase step lives in the prompt (not in poll-side promotion code) so
/// the workspace re-runs its checks against the rebased base before signalling
/// review — a hub-side rebase happens after handoff, when there's no agent
/// around to fix conflicts or re-run tests.
/// Resolve the base branch the dispatch/resume handoff should tell the worker
/// to rebase onto: the task workflow's resolved `git.base_branch` (with
/// `{{var}}` placeholders substituted from the task's frontmatter) when the
/// workflow declares one, else the project's effective [`Project::base_branch`].
///
/// This mirrors the merge-side `resolve_task_base_branch` in [`crate::actions`]:
/// a `subtask` workflow whose `base_branch` is `rewrite/rust-core` must hand the
/// worker `git rebase origin/rewrite/rust-core`, never `origin/main`, so the
/// branch it produces merges cleanly into the line it was cut from (and passes
/// the hub's wrong-base merge guard). Hardcoding `main` in the prompt was the
/// bug: agents that followed it literally produced wrong-base branches.
///
/// Deliberately tolerant: the handoff text is advisory, so a failure to load
/// the task or resolve the workflow git block (missing file, bad YAML, an
/// unresolved `{{var}}`) falls back to the project base rather than aborting the
/// dispatch. The authoritative wrong-base guard lives on the merge path.
fn resolve_handoff_base_branch(project: &Project, task_id: &str) -> String {
    resolve_workflow_base_branch(project, task_id)
        .unwrap_or_else(|| project.base_branch().to_string())
}

/// The workflow-declared base branch for `task_id`, or `None` when the task /
/// workflow can't be loaded, the workflow has no `git.base_branch`, or a
/// placeholder in it can't be resolved from the task's params.
fn resolve_workflow_base_branch(project: &Project, task_id: &str) -> Option<String> {
    let task_file = shelbi_state::issue_store_for_project(project)
        .ok()?
        .get(task_id)
        .ok()
        .flatten()?;
    let workflow = shelbi_state::load_task_workflow(&project.name, project, &task_file.task).ok()?;
    workflow
        .resolve_git(&task_file.task.string_params())
        .ok()?
        .and_then(|git| git.base_branch)
}

#[allow(clippy::too_many_arguments)]
/// Which completion contract a dispatch's prompt carries — the "how do I
/// signal I'm done" section appended after the task body.
///
/// Owned (not borrowed) so the classifier can build a [`HandoffPlan::Gate`]
/// from a loaded workflow and hand it to [`compose_prompt`] by reference,
/// without the workflow having to outlive the call.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HandoffPlan {
    /// The default developer flow: rebase onto the base branch, then write the
    /// ready marker to hand off forward. The overwhelming common case.
    Developer,
    /// A worker on a workflow that produces no branch
    /// ([`shelbi_core::Workflow::produces_no_branch`]): a written result in
    /// `.shelbi/result.md`, then the ready marker, with no commit or rebase
    /// asked of it.
    NoBranch {
        /// The workflow says `produces: result`, so a handoff without a result
        /// or with changes is refused. `false` when it only reads as one,
        /// whose commits are still pushed.
        declared: bool,
        /// The issue lives in a tracker, where the result is posted as a
        /// comment. `false` keeps it on the hub.
        tracked: bool,
    },
    /// A custom agent-owned active **gate** (e.g. `adversarial-review`) sitting
    /// between the developer's active status and the human handoff status. It
    /// *reviews* the branch — it never rebases or resumes development — and
    /// records its verdict with the transition marker: a pass advances to the
    /// human handoff status, a rejection bounces back to the developer's active
    /// status. Both targets are derived from the status's declared outgoing
    /// transitions (see [`shelbi_core::Workflow::gate_pass_status`] /
    /// [`shelbi_core::Workflow::gate_reject_status`]).
    Gate {
        /// Status id a pass advances to (a handoff status, e.g. `review`).
        pass_id: String,
        /// Human-facing name of the pass target, for the prompt prose.
        pass_name: String,
        /// Status id a rejection bounces back to (the developer's active
        /// status, e.g. `in-progress`).
        reject_id: String,
        /// Human-facing name of the reject target, for the prompt prose.
        reject_name: String,
    },
    /// A project with No Git (`git.host: none`): there is no branch, commit or
    /// rebase to ask for, and the ready marker alone hands off.
    NoGit {
        /// The project's folder.
        folder: String,
        /// The agent works in the folder (the folder workspace), rather than
        /// in a scratch directory of its own.
        in_folder: bool,
        /// The workspace's own directory, where its messages are kept, when
        /// the agent works in the folder instead.
        messages_in: Option<String>,
        /// The workflow says `produces: result`: a result is required, and
        /// the folder stays as it is. Otherwise the issue changes the folder,
        /// and a result is asked for but not required.
        result: bool,
        /// The issue lives in a tracker, where a result is posted.
        tracked: bool,
    },
    /// No forward handoff: a `review`-tagged human-serve slot (the serve recipe
    /// is appended by the caller), or a gate we couldn't resolve targets for.
    /// The prompt is the task body plus the message-polling contract only.
    Serve,
}

/// [`HandoffPlan::NoGit`] for `workspace` of a project with No Git.
fn no_git_plan(
    project: &Project,
    workspace: &WorkspaceSpec,
    workflow: Option<&shelbi_core::Workflow>,
    tf: Option<&shelbi_state::IssueFile>,
) -> HandoffPlan {
    let machine = project.machine(&workspace.machine);
    let in_folder = project.folder_workspace().is_some_and(|f| f.name == workspace.name);
    HandoffPlan::NoGit {
        folder: machine.map(|m| m.work_dir.to_string_lossy().into_owned()).unwrap_or_default(),
        in_folder,
        messages_in: machine
            .filter(|_| in_folder)
            .map(|m| workspace_worktree(m, workspace).to_string_lossy().into_owned()),
        result: workflow.is_some_and(|w| w.produces == Some(shelbi_core::Produces::Result)),
        tracked: tf.is_some_and(|tf| !tf.home.is_local()),
    }
}

/// Classify the completion contract for a dispatch onto `workspace` for
/// `task_id`.
///
/// - A `review`-tagged slot serves the branch for a human — no handoff
///   ([`HandoffPlan::Serve`]); its serve recipe is appended by the caller.
/// - Otherwise the task's **current status** decides: an agent-owned active
///   *gate* (e.g. `adversarial-review` — see
///   [`shelbi_core::Workflow::is_agent_active_gate`]) gets the review-gate
///   contract ([`HandoffPlan::Gate`]); everything else — and any failure to
///   load the task or its workflow — gets the default developer handoff
///   ([`HandoffPlan::Developer`]), so the common path is byte-identical and
///   degradations are safe. The one exception is a workflow that produces no
///   branch, whose worker gets [`HandoffPlan::NoBranch`].
/// - A project with No Git gets [`HandoffPlan::NoGit`] outside a gate, even
///   when its task or workflow can't be read.
fn classify_handoff(project: &Project, workspace: &WorkspaceSpec, task_id: &str) -> HandoffPlan {
    if project.effective_tags(workspace).contains("review") {
        return HandoffPlan::Serve;
    }
    // Load the task + its workflow to read the status the card is sitting in.
    // Any read failure degrades to the developer contract (the historical
    // behavior for every non-review dispatch), so a transient store hiccup
    // never blocks or mis-shapes a normal dev handoff. With No Git there is
    // no developer contract to fall back on: it degrades to an issue that
    // changes files.
    let tf = shelbi_state::issue_store_for_project(project)
        .ok()
        .and_then(|store| store.get(task_id).ok().flatten());
    let workflow = tf
        .as_ref()
        .and_then(|tf| shelbi_state::load_task_workflow(&project.name, project, &tf.task).ok());
    if project.no_git() {
        let at_gate = tf
            .as_ref()
            .zip(workflow.as_ref())
            .is_some_and(|(tf, w)| w.is_agent_active_gate(tf.task.column.as_str()));
        if !at_gate {
            return no_git_plan(project, workspace, workflow.as_ref(), tf.as_ref());
        }
    }
    let (Some(tf), Some(workflow)) = (tf, workflow) else {
        return HandoffPlan::Developer;
    };
    let current = tf.task.column.as_str();
    if !workflow.is_agent_active_gate(current) {
        return if workflow.produces_no_branch() {
            HandoffPlan::NoBranch {
                declared: workflow.produces == Some(shelbi_core::Produces::Result),
                tracked: !tf.home.is_local(),
            }
        } else {
            HandoffPlan::Developer
        };
    }
    match (
        workflow.gate_pass_status(current),
        workflow.gate_reject_status(current),
    ) {
        (Some(pass), Some(reject)) => HandoffPlan::Gate {
            pass_id: pass.id.clone(),
            pass_name: pass.name.clone(),
            reject_id: reject.id.clone(),
            reject_name: reject.name.clone(),
        },
        // A recognized gate we can't resolve a forward/back target for is a
        // misconfigured workflow. Fall back to a no-handoff prompt (body +
        // polling) rather than inject the developer's rebase + ready-marker
        // contract onto a reviewer — never mislabel a gate as a developer.
        _ => HandoffPlan::Serve,
    }
}

/// `name` in the same folder as `path`, a path on the worker's machine,
/// written with the separator `path` already uses. `Path::join` would add the
/// hub's separator, so a Windows hub would hand a macOS or Linux worker
/// `/work/.shelbi\result.md`. `None` when `path` has no folder.
fn sibling_on_worker(path: &str, name: &str) -> Option<String> {
    let cut = path.rfind(['/', '\\'])?;
    Some(format!("{}{name}", &path[..=cut]))
}

#[allow(clippy::too_many_arguments)]
fn compose_prompt(
    task_id: &str,
    branch: &str,
    body: &str,
    marker: &Path,
    base_branch: &str,
    project: &str,
    polls_messages: bool,
    handoff: &HandoffPlan,
) -> String {
    let trimmed = body.trim();
    let body_section = if trimmed.is_empty() {
        format!("# Task {task_id}\n")
    } else {
        trimmed.to_string()
    };
    let id_esc = shelbi_agent::shell_escape(task_id);
    let polling_section = match handoff {
        _ if !polls_messages => String::new(),
        HandoffPlan::NoGit { messages_in: Some(dir), .. } => {
            message_polling_section_in(task_id, project, &id_esc, Some(dir))
        }
        _ => message_polling_section(task_id, project, &id_esc),
    };
    // A `review`-tagged serve slot (or an unresolvable gate) gets no forward
    // handoff — the Review agent installs/builds/boots the branch and
    // explicitly does NOT rebase or open a PR. Handing it the developer's
    // rebase-then-write-the-ready-marker handoff is the churn bug this guards:
    // on an already-handed-off task the agent dutifully re-writes the marker,
    // which bounces the card `review -> in_progress -> review` and re-triggers
    // the stranded-review-slot resume, looping. So it gets the task body (what
    // it's reviewing) plus its message-polling contract, and nothing else — the
    // serve recipe is appended by the caller.
    if matches!(handoff, HandoffPlan::Serve) {
        return format!("{body_section}{polling_section}");
    }
    // An agent-owned active gate (e.g. `adversarial-review`) is a *reviewer*,
    // not a developer: it inspects the finished branch and records a pass /
    // reject verdict via the transition marker. It must NOT be told to rebase
    // or run the developer's build loop — doing so is the exact confusion task
    // #1311 fixes (the gate started resuming implementation work). Both edges
    // go through the transition marker, which the poller honors from any status
    // (`maybe_apply_transition`); the forward ready-marker handoff only fires
    // from `in-progress`, so it is the wrong signal for a gate.
    if let HandoffPlan::Gate {
        pass_id,
        pass_name,
        reject_id,
        reject_name,
    } = handoff
    {
        return compose_gate_prompt(
            task_id,
            branch,
            &body_section,
            marker,
            &id_esc,
            pass_id,
            pass_name,
            reject_id,
            reject_name,
            &polling_section,
        );
    }
    let marker_esc = shelbi_agent::shell_escape(&marker.to_string_lossy());
    // The marker lives under the worktree's `.shelbi/` scratch dir, which is
    // created lazily (not guaranteed present on a fresh dev dispatch), so the
    // write `mkdir -p`s its parent first — harmless when it already exists.
    let marker_dir_esc = marker
        .parent()
        .map(|d| shelbi_agent::shell_escape(&d.to_string_lossy()))
        .unwrap_or_else(|| shelbi_agent::shell_escape("."));
    // Write to a sibling temp file and `mv` it into place so the poller
    // never `cat`s a half-written marker (a torn body would fail
    // `validate_task_id` in `read_ready_marker` and stall the handoff).
    // `mv` within one directory is an atomic rename.
    let marker_tmp = {
        let mut s = marker.as_os_str().to_owned();
        s.push(".tmp");
        PathBuf::from(s)
    };
    let marker_tmp_esc = shelbi_agent::shell_escape(&marker_tmp.to_string_lossy());
    let marker_line = format!(
        "mkdir -p {marker_dir_esc} && printf '%s\\n' {id_esc} > {marker_tmp_esc} && mv {marker_tmp_esc} {marker_esc}"
    );
    if let HandoffPlan::NoGit { folder, in_folder, result, tracked, .. } = handoff {
        let result_path = sibling_on_worker(&marker.to_string_lossy(), "result.md")
            .unwrap_or_else(|| shelbi_core::RESULT_WORKTREE_PATH.to_string());
        return compose_no_git_prompt(&NoGitPrompt {
            task_id,
            body: &body_section,
            folder,
            in_folder: *in_folder,
            result: *result,
            tracked: *tracked,
            result_path: &result_path,
            marker_line: &marker_line,
            polling: &polling_section,
        });
    }
    if let HandoffPlan::NoBranch { declared, tracked } = *handoff {
        let result_path = sibling_on_worker(&marker.to_string_lossy(), "result.md")
            .unwrap_or_else(|| shelbi_core::RESULT_WORKTREE_PATH.to_string());
        let scope = if declared {
            format!(
                "Its workflow hands off a written result, not changes: don't change the \
                 project's files and don't commit. No branch was cut: your worktree is \
                 `{branch}` checked out detached, so you can read the code and run tools. \
                 A handoff without a result, or \
                 with changed files or commits, is refused (nothing is deleted)."
            )
        } else {
            format!(
                "Its workflow produces no branch: no edge pushes, opens a PR, or merges, \
                 so the handoff needs no commits and no rebase. Your worktree sits on \
                 `{branch}` only so you have a checkout. If you do commit something there, \
                 it is still pushed at handoff."
            )
        };
        let visibility = if tracked {
            "The hub also posts your result as a comment on the issue in its tracker, \
             where everyone who can see the issue can read it, so leave out secrets, \
             credentials and anything private."
        } else {
            "Your result stays on this Shelbi hub and isn't posted anywhere."
        };
        return format!(
            "{body_section}\n\n\
             ---\n\
             You are working on task `{task_id}`. {scope}\n\
             \n\
             When the deliverable is finished, do these two things in order:\n\
             \n\
             1. Write your result to `{result_path}`. Its first line is the summary a \
             reviewer sees on the board; the rest is Markdown. Optional frontmatter says \
             how it went and links to what you made:\n\
             \n\
             ---\n\
             outcome: succeeded   # succeeded | failed | partial\n\
             links:\n  \
               - https://example.com/deploys/812\n  \
               - docs:Plans/auth.md\n\
             ---\n\
             <one-line summary>\n\
             \n\
             <details>\n\
             \n\
             Say plainly when it failed or only partly worked. Long writing belongs in \
             the project's docs; link to it from the result. {visibility}\n\
             \n\
             2. Signal that it's ready for handoff by writing the task id to the ready \
             marker file:\n\
             \n\
             mkdir -p {marker_dir_esc} && printf '%s\\n' {id_esc} > {marker_tmp_esc} && mv {marker_tmp_esc} {marker_esc}\n\
             \n\
             The hub reads and saves your result and moves your task on its next \
             poll. Write the marker once; you can keep working in this pane and talk \
             to the user afterward without affecting the handoff.{polling_section}"
        );
    }
    format!(
        "{body_section}\n\n\
         ---\n\
         You are working on task `{task_id}` on branch `{branch}`. When \
         the work is complete and committed, do these two things in order:\n\
         \n\
         1. Rebase your branch onto current `{base_branch}` so the review \
         sees a clean diff against an up-to-date base — a stale base produces \
         test failures that have nothing to do with your change and inflates \
         the diff with commits already on `{base_branch}`:\n\
         \n\
         git fetch origin {base_branch} && git rebase origin/{base_branch}\n\
         \n\
         If the rebase produces conflicts, resolve them, run `git rebase \
         --continue`, and re-run any affected tests before moving on. Do NOT \
         write the marker until the rebase is complete and your work still \
         passes against the rebased base.\n\
         \n\
         2. Signal that it's ready for handoff by writing the task id to the \
         ready marker file:\n\
         \n\
         mkdir -p {marker_dir_esc} && printf '%s\\n' {id_esc} > {marker_tmp_esc} && mv {marker_tmp_esc} {marker_esc}\n\
         \n\
         The hub watches for this file and moves your task to the review \
         column on its next poll. Write the marker once; you can keep \
         working in this pane and talk to the user afterward without \
         affecting the handoff.{polling_section}"
    )
}

/// What [`compose_no_git_prompt`] needs.
struct NoGitPrompt<'a> {
    task_id: &'a str,
    body: &'a str,
    folder: &'a str,
    in_folder: bool,
    result: bool,
    tracked: bool,
    result_path: &'a str,
    marker_line: &'a str,
    polling: &'a str,
}

/// The completion section for an issue of a project with No Git
/// ([`HandoffPlan::NoGit`]): nothing to commit or rebase. An issue that
/// changes files works live in the folder and is asked for a result; one
/// whose workflow hands off a result must write one and leave the folder as
/// it is.
fn compose_no_git_prompt(p: &NoGitPrompt<'_>) -> String {
    let NoGitPrompt { task_id, body, folder, result_path, marker_line, polling, .. } = *p;
    let place = if p.in_folder {
        format!("You are working directly in the project's folder, `{folder}`.")
    } else {
        format!(
            "You are working in a scratch directory of your own; the project's folder is \
             `{folder}`, and you can read it from there. Nothing you leave in the scratch \
             directory is part of your handoff."
        )
    };
    let scope = if p.result {
        "Its workflow hands off a written result, not changes: read the folder, but don't change \
         anything in it. A handoff without a result is refused."
    } else {
        "Your changes are live in the folder as you make them. There is nothing to commit, branch \
         or rebase, and nothing can undo a change for you, so change only what the task needs."
    };
    let visibility = if p.tracked {
        "The hub also posts your result as a comment on the issue in its tracker, where everyone \
         who can see the issue can read it, so leave out secrets, credentials and anything private."
    } else {
        "Your result stays on this Shelbi hub and isn't posted anywhere."
    };
    let result_step = if p.result {
        format!(
            "1. Write your result to `{result_path}`. Its first line is the summary a reviewer \
             sees on the board; the rest is Markdown. Optional frontmatter says how it went and \
             links to what you made:\n\
             \n\
             ---\n\
             outcome: succeeded   # succeeded | failed | partial\n\
             links:\n  \
               - docs:Plans/auth.md\n\
             ---\n\
             <one-line summary>\n\
             \n\
             <details>\n\
             \n\
             Say plainly when it failed or only partly worked. {visibility}"
        )
    } else {
        format!(
            "1. Write a short result to `{result_path}`: its first line is the summary a reviewer \
             sees on the board, then say what you changed and anything they should check. It's \
             asked for, not required. {visibility}"
        )
    };
    let after = if p.result {
        "The hub reads and saves your result and moves your task on its next poll."
    } else {
        "The hub lists what changed in the folder for the reviewer and moves your task on its \
         next poll."
    };
    format!(
        "{body}\n\n\
         ---\n\
         You are working on task `{task_id}`. This project has no Git. {place} {scope}\n\
         \n\
         When the work is finished, do these two things in order:\n\
         \n\
         {result_step}\n\
         \n\
         2. Signal that it's ready for handoff by writing the task id to the ready marker file:\n\
         \n\
         {marker_line}\n\
         \n\
         {after} Write the marker once; you can keep working in this pane and talk to the user \
         afterward without affecting the handoff.{polling}"
    )
}

/// The completion section for an agent-owned active **gate** (e.g.
/// `adversarial-review`) — see [`HandoffPlan::Gate`]. The gate records a pass /
/// reject verdict with the **transition marker**
/// (`<worktree>/.shelbi/shelbi-transition`, derived here as the ready marker's
/// sibling): a pass advances to the configured next status, a rejection returns
/// to the configured previous status.
///
/// This section is deliberately **runner-neutral and role-agnostic**: it does
/// NOT define what to inspect or the bar the work must clear — the selected
/// agent's instructions (inlined ahead of this by [`render_startup_prompt`])
/// own the inspection scope and completion criteria (task #1315). It keeps only
/// the safety language every gate shares (inspect, never modify/rebase/resume)
/// and the dynamic pass/reject transition commands, and it never assumes what
/// either adjacent status represents beyond its configured name.
///
/// Both markers are written torn-write-safe (sibling `.tmp` + atomic `mv`),
/// exactly as the developer's ready-marker handoff is.
#[allow(clippy::too_many_arguments)]
fn compose_gate_prompt(
    task_id: &str,
    branch: &str,
    body_section: &str,
    marker: &Path,
    id_esc: &str,
    pass_id: &str,
    pass_name: &str,
    reject_id: &str,
    reject_name: &str,
    polling_section: &str,
) -> String {
    // The transition marker is the ready marker's sibling under `.shelbi/`.
    let trans = marker.with_file_name("shelbi-transition");
    let trans_esc = shelbi_agent::shell_escape(&trans.to_string_lossy());
    // `.shelbi/` is created lazily, so each write `mkdir -p`s the marker's
    // parent first (harmless when it already exists).
    let trans_dir_esc = trans
        .parent()
        .map(|d| shelbi_agent::shell_escape(&d.to_string_lossy()))
        .unwrap_or_else(|| shelbi_agent::shell_escape("."));
    let trans_tmp = {
        let mut s = trans.as_os_str().to_owned();
        s.push(".tmp");
        PathBuf::from(s)
    };
    let trans_tmp_esc = shelbi_agent::shell_escape(&trans_tmp.to_string_lossy());
    let pass_esc = shelbi_agent::shell_escape(pass_id);
    let reject_esc = shelbi_agent::shell_escape(reject_id);
    format!(
        "{body_section}\n\n\
         ---\n\
         You are running as a review gate for task `{task_id}` on branch \
         `{branch}`. The branch is already checked out in this worktree with a \
         completed change on it. Follow your agent instructions for what to \
         inspect and the bar the work must clear — this section covers only the \
         safety rules every gate shares and how to record your verdict.\n\
         \n\
         Safety: a gate inspects existing work. Do NOT modify code, rebase the \
         branch, resume implementation, or enter a build/test loop as if the \
         task were yours.\n\
         \n\
         When your review is complete, record your verdict by writing the \
         transition marker exactly once — do ONE of:\n\
         \n\
         1. **Pass** — advance the task to `{pass_name}`:\n\
         \n\
         mkdir -p {trans_dir_esc} && printf '%s\\n%s\\n' {id_esc} {pass_esc} > {trans_tmp_esc} && mv {trans_tmp_esc} {trans_esc}\n\
         \n\
         2. **Reject** — send the task back to `{reject_name}`:\n\
         \n\
         mkdir -p {trans_dir_esc} && printf '%s\\n%s\\n' {id_esc} {reject_esc} > {trans_tmp_esc} && mv {trans_tmp_esc} {trans_esc}\n\
         \n\
         The hub watches for this file and moves your task on its next poll. \
         Write exactly one marker, once — do not write both, and do not write a \
         ready marker.{polling_section}"
    )
}

/// For a dispatch onto a review-tagged workspace, resolve `(port, recipe)`:
///
/// - **port** — the deterministic dev-server port pinned into the pane env
///   (`SpawnArgs.port` → `PORT`). It's the workspace's explicit slot, matching
///   the review interface's `review_url` derivation. An unset slot yields
///   `None`.
/// - **recipe** — the workflow's `review:` serve recipe, `$SLOT`/`$PORT`
///   resolved against `port`, rendered as a prompt section (see
///   [`render_review_recipe_section`]). `None` when the workflow declares no
///   `review:` block (a diff-only review).
///
/// Returns `(None, None, None)` for a non-review dispatch — dev workspaces get
/// no `PORT`, no recipe, and no pgid file. A failure to load the task/workflow
/// degrades to no recipe rather than blocking the dispatch (the agent then
/// falls back to a diff-only review per its charter).
///
/// The third element is the pgid-file path injected as `SHELBI_REVIEW_PGID_FILE`
/// into the pane; it is `Some` only for a **local** review slot, which is also
/// when the serve line is rendered wrapped in `shelbi __review-serve` (see
/// [`render_review_recipe_section`]). Remote review slots get the historical
/// unwrapped recipe and no tracking (the workspace host has no shelbi binary),
/// which is fine — review is hub-local in practice.
fn review_dispatch_extras(
    project: &Project,
    workspace: &WorkspaceSpec,
    task_id: &str,
    host: &Host,
) -> (Option<u16>, Option<String>, Option<String>) {
    if !project.effective_tags(workspace).contains("review") {
        return (None, None, None);
    }
    let port = workspace.slot.and_then(|s| u16::try_from(s).ok());
    // Track + reap the server only on a local review slot, where both the
    // wrapper (shelbi on PATH) and the hub-side pgid file resolve on the same
    // machine the server runs on.
    let pgid_file = matches!(host, Host::Local)
        .then(|| shelbi_state::review_serve_pgid_path(&project.name, &workspace.name).ok())
        .flatten()
        .map(|p| p.to_string_lossy().into_owned());
    let section = review_recipe_section(project, task_id, port, pgid_file.is_some());
    (port, section, pgid_file)
}

/// Load the task's workflow, resolve its `review:` recipe against `port`, and
/// render it as a prompt section — or `None` when there's no recipe (diff-only)
/// or the task/workflow can't be loaded. `wrap_serve` renders the serve line
/// through the `shelbi __review-serve` lifecycle wrapper (local slots only).
fn review_recipe_section(
    project: &Project,
    task_id: &str,
    port: Option<u16>,
    wrap_serve: bool,
) -> Option<String> {
    let tf = shelbi_state::issue_store_for_project(project)
        .ok()?
        .get(task_id)
        .ok()
        .flatten()?;
    let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task).ok()?;
    let recipe = workflow.resolved_review_recipe(port)?;
    Some(render_review_recipe_section(&recipe, wrap_serve))
}

/// Render a resolved review recipe as a prompt section the Review agent runs
/// verbatim. The `## Review recipe` heading is the anchor the Review charter
/// keys off to tell "bring this branch up" apart from a no-recipe review.
///
/// When `wrap_serve` is set the serve line is rendered through the
/// `shelbi __review-serve` wrapper, which starts the server in its own session
/// and records its pgid so teardown can reap the whole tree. The project's
/// `review:` recipe is unchanged on disk — the wrapper is applied only here, at
/// render time, so the recipe stays project-customizable.
fn render_review_recipe_section(r: &shelbi_core::ResolvedReviewRecipe, wrap_serve: bool) -> String {
    use std::fmt::Write as _;
    let mut s = String::from(
        "\n\n---\n## Review recipe\n\n\
         The workflow declares how to bring this branch up for review. Run it \
         verbatim — do NOT auto-detect a framework or a port; the review slot's \
         port is already substituted below.\n\n",
    );
    if let Some(wd) = &r.workdir {
        let _ = writeln!(
            s,
            "- Working directory (relative to the worktree root): `{wd}`"
        );
    }
    if let Some(setup) = &r.setup {
        let _ = writeln!(s, "- Setup (run once, must exit 0 before serving): `{setup}`");
    }
    if wrap_serve {
        // The wrapper owns the launch topology (new session + pgid record) so
        // teardown can clean the server up; the inner command is the recipe's
        // own serve line, unchanged. Keep it exactly as written.
        let _ = writeln!(
            s,
            "- Serve: `shelbi __review-serve -- {}` \
             (this runs your serve command through Shelbi's wrapper so the \
             server is reaped on teardown — run it exactly as written, do not \
             strip the `shelbi __review-serve --` prefix)",
            r.serve
        );
    } else {
        let _ = writeln!(s, "- Serve: `{}`", r.serve);
    }
    if let Some(ready) = &r.ready {
        let _ = writeln!(s, "- Ready probe (poll until it exits 0): `{ready}`");
    }
    if let Some(url) = &r.url {
        let _ = writeln!(s, "- Reviewable URL: {url}");
    }
    if r.port.is_none() {
        s.push_str(
            "\n**This review workspace has no assigned slot**, so the `$SLOT` / \
             `$PORT` placeholders above are unresolved. Do NOT guess a port — \
             stop and report this misconfiguration instead of serving.\n",
        );
    }
    s.push_str(
        "\nRun the setup command first (it must exit 0), then start the serve \
         command as a managed background server, poll the ready probe until it \
         succeeds, and hand the reviewable URL to the human. If setup or the \
         serve fails, stop and report the failure — do not patch the project.\n",
    );
    s
}

/// Build the prompt sent into a **resumed** pane (`shelbi task resume`). It's
/// [`compose_prompt`]'s output — the task body plus the identical rebase +
/// review-marker handoff — with a short resume banner prepended so the worker
/// knows it's being picked back up rather than freshly dispatched.
///
/// The banner's wording depends on `conversation_resumed`:
///
/// - `true` (a claude runner launched on a conversation it had): the pane already
///   holds the prior conversation, so the banner just tells the worker it was
///   resumed and to continue where it left off. Its own committed + uncommitted
///   work is still in the worktree.
/// - `false` (any other runner, launched cold): the conversation is gone, so
///   the banner points the worker at the work already in its worktree —
///   commits and uncommitted changes preserved — and tells it to read that to
///   re-establish context before continuing.
///
/// Reusing `compose_prompt` for the body + handoff keeps the resume path from
/// drifting from the dev-start path on the load-bearing bits (the atomic marker
/// write, the rebase-before-marker ordering, the message-polling section for
/// runners Shelbi cannot wire with hooks).
#[allow(clippy::too_many_arguments)]
fn compose_resume_prompt(
    task_id: &str,
    branch: &str,
    body: &str,
    marker: &Path,
    base_branch: &str,
    project: &str,
    polls_messages: bool,
    conversation_resumed: bool,
    handoff: &HandoffPlan,
) -> String {
    // A `produces: result` issue has no branch; its checkout is the base,
    // detached.
    let on = if matches!(handoff, HandoffPlan::NoBranch { declared: true, .. }) {
        format!("no branch, `{branch}` detached")
    } else {
        format!("branch `{branch}`")
    };
    // With No Git there are no commits to look back on: what was done is in
    // the folder.
    let banner = if let HandoffPlan::NoGit { in_folder, .. } = handoff {
        let kept = if *in_folder { "the project's folder" } else { "the folder and your scratch directory" };
        let look = if conversation_resumed {
            "the conversation above is your own prior work on it. Pick up where you left off and \
             finish the task; the original instructions follow for reference."
        } else {
            "look at what's already there to re-establish context, then continue and finish the \
             task. The original instructions follow."
        };
        format!(
            "**Resumed.** You are being resumed on task `{task_id}`. What you changed before is \
             still in {kept}: {look}\n\n"
        )
    } else if conversation_resumed {
        format!(
            "**Resumed.** You are being resumed on task `{task_id}` ({on}) \
             — the conversation above is your own prior work on it. \
             Your commits and any uncommitted changes are still in this worktree, \
             exactly where you left them. Pick up where you left off and finish \
             the task; the original instructions follow for reference.\n\n"
        )
    } else {
        format!(
            "**Resumed.** You are being resumed on task `{task_id}` ({on}). \
             Your earlier work on this task — commits and any \
             uncommitted changes — is preserved in this worktree. Start by \
             reviewing what's already there (`git log`, `git status`, `git diff`) \
             to re-establish context, then continue and finish the task. The \
             original instructions follow.\n\n"
        )
    };
    let base = compose_prompt(
        task_id,
        branch,
        body,
        marker,
        base_branch,
        project,
        polls_messages,
        handoff,
    );
    format!("{banner}{base}")
}

/// The pull-style message-delivery paragraph appended to the prompt for
/// runners without a hook surface (aider, custom CLIs, …). Claude and Codex
/// receive hub messages through hooks and never see this section.
///
/// Codex drives every step — file reads, edits, and commands — through its
/// `shell` tool, so "after every shell command" is the concrete, guaranteed
/// cadence the task plan asks for: any non-trivial work runs at least one
/// shell command in a short window, where "between significant steps" would
/// be vague enough to skip.
///
/// The cursor file holds the 1-indexed number of the *next* unread line. It
/// starts at 1 (read from the top), and after each poll advances to
/// `<line count> + 1` so the following `tail -n +$CURSOR` begins past the
/// last line already read — re-reading is what an off-by-one here would
/// cause, so the `+ 1` is load-bearing. Cold-start (no log yet) noise is
/// kept off the pane two ways: the `cat`/`tail` reads let those tools
/// swallow their own open error via `2>/dev/null`, while the `wc` count
/// is fronted by an `[ -f ]` test — `wc -l < missing` fails at the
/// shell's stdin redirect, *before* `2>/dev/null` can apply, so a bare
/// redirect there would print a `No such file` diagnostic every poll
/// until the hub's first write.
fn message_polling_section(task_id: &str, project: &str, id_esc: &str) -> String {
    message_polling_section_in(task_id, project, id_esc, None)
}

/// [`message_polling_section`] for a log kept in `dir` (the folder
/// workspace's own directory) rather than in the worktree the agent works in.
fn message_polling_section_in(task_id: &str, project: &str, id_esc: &str, dir: Option<&str>) -> String {
    let (shown, at) = match dir {
        None => (
            format!("`.shelbi/messages/{task_id}.log` (relative to this worktree)"),
            ".shelbi/messages/".to_string(),
        ),
        Some(dir) => {
            let messages = format!("{}/.shelbi/messages/", dir.trim_end_matches(['/', '\\']));
            (format!("`{messages}{task_id}.log`"), shelbi_agent::shell_escape(&messages))
        }
    };
    format!(
        "\n\n\
         ---\n\
         Your message log is at {shown}. The orchestrator appends directives there while you \
         work, and you must pull them yourself. **After every shell command \
         you run**, check the log for new lines:\n\
         \n\
         CURSOR=$(cat {at}{id_esc}.cursor 2>/dev/null || echo 1)\n\
         tail -n +\"$CURSOR\" {at}{id_esc}.log 2>/dev/null\n\
         echo $(($([ -f {at}{id_esc}.log ] && wc -l < {at}{id_esc}.log || echo 0) + 1)) > {at}{id_esc}.cursor\n\
         \n\
         Act on any new messages before continuing your current work. Each \
         line is one JSON message with a `msg_id`; for every new message, ack \
         it so the orchestrator knows it landed:\n\
         \n\
         echo '{{\"verb\":\"message-ack\",\"project\":\"{project}\",\"task_id\":\"{task_id}\",\"msg_id\":\"<msg-id>\"}}' | nc -U \"$SHELBI_HUB_SOCK\""
    )
}

/// Resolve the ref a brand-new task branch should be cut from.
///
/// The machine's local `default_branch` ref can be arbitrarily stale: on a
/// remote workspace clone nothing advances it between dispatches (merges
/// land on GitHub via `gh pr merge`, and no fetch ran here), so cutting from
/// it silently bases the task on day-old code — reviews analyze superseded
/// sources, fixes edit files reworked upstream, and `zen probe` diffs
/// explode because the branch root predates the current default. See
/// task `dispatch-stale-base-branch-cut` for the observed fallout.
///
/// So: when the repo has an `origin` remote, fetch the default branch and
/// cut from the freshly-updated remote-tracking ref (`origin/<default>`).
/// A repo with no `origin` (local-only project, test fixture) falls back to
/// the local ref — with no remote there is no fresher truth to fetch.
///
/// A failing fetch when `origin` exists is a HARD error, not a silent
/// fallback — same principle as the `fetch_probe_base` silent-fallback
/// finding (Shelbi ContextStore
/// docs/planning:reviews/adversarial-2026-07/orchestrator-zen.md F7): the caller must abort the dispatch
/// (task stays put, event emitted) rather than cut from a possibly-stale
/// ref.
fn resolve_fresh_cut_base(host: &Host, repo: &str, default_branch: &str) -> Result<String> {
    let has_origin = shelbi_ssh::run(
        host,
        ["git", "-C", repo, "config", "--get", "remote.origin.url"],
    )
    .map_err(Error::Io)?
    .status
    .success();
    if !has_origin {
        return Ok(default_branch.to_string());
    }
    // Resilient: a `fetch` that hits a flaky managed ControlMaster drops+reopens
    // the master and, if that doesn't take, retries on a fresh non-multiplexed
    // connection rather than failing the whole dispatch on a transient mux loss.
    let fetch =
        shelbi_ssh::run_resilient(host, ["git", "-C", repo, "fetch", "origin", default_branch])
            .map_err(Error::Io)?;
    if !fetch.status.success() {
        return Err(Error::Other(format!(
            "refusing to cut a task branch from a possibly-stale `{default_branch}`: \
             `git fetch origin {default_branch}` failed in {repo}: {}",
            // `describe_failure` folds in the exit code AND a non-blank stderr:
            // a broken/absent ssh ControlMaster fails this fetch with `exit 255`
            // and empty stderr, which used to surface as a bare, actionless
            // message. See `shelbi_ssh::annotated_stderr`.
            shelbi_ssh::describe_failure(host, &fetch),
        )));
    }
    Ok(format!("origin/{default_branch}"))
}

/// Run a `git worktree add` (`argv`) with transport-loss recovery for the
/// managed ssh ControlMaster. A `worktree add` that checks out a large repo can
/// run for many seconds; if the master drops mid-checkout the add fails with
/// `exit 255`, and a bare retry would then hit `fatal: '<wt>' already exists`
/// because the partial checkout is still on disk. So on a mux/transport failure
/// (see [`shelbi_ssh::classify_mux_failure`]) the partial worktree is removed —
/// over a fresh non-multiplexed connection, since the managed transport is
/// exactly what just failed — before the add is retried. `repo`/`wt_str` locate
/// the partial checkout to clean. Local hosts pass straight through.
pub fn worktree_add_with_recovery(
    host: &Host,
    repo: &str,
    wt_str: &str,
    argv: &[String],
) -> std::io::Result<std::process::Output> {
    shelbi_ssh::run_resilient_with_cleanup(host, argv, || {
        // Best-effort: deregister then delete the partial checkout so the
        // retry's `worktree add` starts from a clean path.
        let _ = shelbi_ssh::run_no_multiplex(
            host,
            ["git", "-C", repo, "worktree", "remove", "--force", wt_str],
        );
        if let Some(dir) = workspace_dir_under(repo, wt_str) {
            crate::folder::remove_shelbi_dir_no_multiplex(host, &dir);
        }
    })
}

/// `wt_str` as a workspace directory of the machine whose `work_dir` is
/// `repo`, the only kind of path the worktree repairs delete. `None` (with a
/// warning) for anything else, the project's folder among them.
fn workspace_dir_under(repo: &str, wt_str: &str) -> Option<shelbi_core::pool::ShelbiDir> {
    let dir = shelbi_core::pool::ShelbiDir::under(Path::new(repo), Path::new(wt_str));
    if dir.is_none() {
        tracing::warn!(path = wt_str, work_dir = repo, "not deleting a directory outside the workspaces' `.shelbi/wt/`");
    }
    dir
}

/// Ensure the worktree exists and is checked out on `branch`. Creates the
/// worktree off the project's default branch if absent, creates the branch
/// off the default if it doesn't exist yet (fetching `origin/<default>`
/// first so the cut base is current — see [`resolve_fresh_cut_base`]), and
/// bails if the worktree has uncommitted changes (otherwise switching
/// branches would lose work).
fn sync_worktree(
    project: &Project,
    host: &Host,
    machine: &Machine,
    worktree: &std::path::Path,
    branch: &str,
    default_branch: &str,
) -> Result<()> {
    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = worktree.to_string_lossy().into_owned();

    let worktree_exists = prune_and_heal_worktree_dir(host, &repo, &wt_str)?;

    let branch_exists =
        shelbi_ssh::run(host, ["git", "-C", &repo, "rev-parse", "--verify", branch])
            .map_err(Error::Io)?
            .status
            .success();

    // Every `!branch_exists` path below cuts a fresh branch, so resolve
    // (and fetch) the base up front — and abort the whole sync if the
    // fetch fails, before any worktree/branch state is touched.
    let cut_base = if branch_exists {
        None
    } else {
        Some(resolve_fresh_cut_base(host, &repo, default_branch)?)
    };

    if !worktree_exists {
        // Fresh worktree off the requested branch (or off the default if
        // the branch is also new).
        let mut argv: Vec<String> = vec![
            "git".into(),
            "-C".into(),
            repo.clone(),
            "worktree".into(),
            "add".into(),
        ];
        if let Some(base) = &cut_base {
            // `--no-track`: the base is usually `origin/<default>`, and a
            // task branch must not adopt it as upstream — `git push` /
            // `git status` on the workspace should never point at the
            // default branch.
            argv.push("--no-track".into());
            argv.push("-b".into());
            argv.push(branch.into());
            argv.push(wt_str.clone());
            argv.push(base.clone());
        } else {
            argv.push(wt_str.clone());
            argv.push(branch.into());
        }
        let out = worktree_add_with_recovery(host, &repo, &wt_str, &argv).map_err(Error::Io)?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: argv.join(" "),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        return Ok(());
    }

    // Already exists — make sure it's clean and on the right branch. Judge
    // untracked entries by the ignore rules of the tree being checked out
    // (and the default branch's), not just the branch the worktree is on.
    let target = cut_base.as_deref().unwrap_or(branch);
    require_clean_worktree(host, &wt_str, &[target, default_branch])?;

    let current = shelbi_ssh::run_capture(
        host,
        ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    if current.trim() == branch {
        return Ok(());
    }

    // F14: the task's branch may still be checked out in *another*
    // workspace's worktree on this machine (e.g. the task was re-dispatched
    // to a different workspace). Git refuses to check out a branch that's
    // live in another worktree, so `git checkout <branch>` below would die
    // with `fatal: '<branch>' is already checked out`. Detach the branch
    // from any other worktree first. Safe here because we only reach this
    // point when *this* worktree's HEAD is already off `branch`, so the
    // release never touches it.
    if branch_exists {
        release_branch_from_workspace_worktrees(host, project, machine, branch)?;
    }

    // Switch (and create the branch off the freshly-resolved base if it
    // doesn't exist).
    let mut argv: Vec<String> = vec!["git".into(), "-C".into(), wt_str.clone(), "checkout".into()];
    if let Some(base) = &cut_base {
        argv.push("--no-track".into());
        argv.push("-b".into());
        argv.push(branch.into());
        argv.push(base.clone());
    } else {
        argv.push(branch.into());
    }
    let out = shelbi_ssh::run(host, &argv).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: argv.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Prune stale worktree bookkeeping and heal a present-but-invalid worktree
/// dir, returning whether a valid worktree already exists at `wt_str`.
///
/// Shelbi ContextStore
/// docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F5:
/// a dispatch killed after the worktree *dir* was created but before its
/// `.git` gitlink was written leaves `<wt>` present-but-invalid. Every later
/// `git worktree add <wt>` then aborts with "already exists" and wedges the
/// workspace forever. Prune stale bookkeeping first, then — if the dir is
/// present without a valid `.git` — force-remove any lingering registration
/// and delete the dir so the caller's `add` starts from a clean slate. Both
/// cleanups are best-effort: a `remove` that finds nothing registered is a
/// harmless non-zero exit.
fn prune_and_heal_worktree_dir(host: &Host, repo: &str, wt_str: &str) -> Result<bool> {
    let _ = shelbi_ssh::run(host, ["git", "-C", repo, "worktree", "prune"]);

    let has_git = shelbi_ssh::run(host, ["test", "-d", &format!("{wt_str}/.git")])
        .map_err(Error::Io)?
        .status
        .success()
        || shelbi_ssh::run(host, ["test", "-f", &format!("{wt_str}/.git")])
            .map_err(Error::Io)?
            .status
            .success();

    if !has_git {
        let dir_present = shelbi_ssh::run(host, ["test", "-d", wt_str])
            .map_err(Error::Io)?
            .status
            .success();
        if dir_present {
            let _ = shelbi_ssh::run(
                host,
                ["git", "-C", repo, "worktree", "remove", "--force", wt_str],
            );
            if let Some(dir) = workspace_dir_under(repo, wt_str) {
                crate::folder::remove_shelbi_dir(host, &dir);
            }
        }
    }
    Ok(has_git)
}

/// Bail when an existing worktree holds uncommitted user work, so switching
/// it to another task never silently loses changes. Ignores shelbi's own
/// footprint: `.claude/` deploy files (settings.json, agent-instructions.md,
/// skills/, the review marker) we rewrite on every dispatch, and `.shelbi/`
/// runtime scratch (`.shelbi/messages/` inter-agent mail). Without the
/// carve-out a repo that commits `.claude/` would be permanently "dirty" after
/// the first dispatch, and an idle worktree whose only untracked entry is our
/// own scratch would be wrongly rejected as "uncommitted user work". Mirrors
/// `rebase_workspace_branch_onto_default`.
///
/// `ignore_refs` are the refs whose ignore rules also apply to untracked
/// entries: the ref the worktree is about to check out and the project's
/// default branch. A worktree that last ran a task on a branch without a
/// `.gitignore` (the orphan `docs/planning` branch) still holds build output
/// from earlier tasks (`target/`, `site/node_modules/`). Its own branch
/// doesn't ignore those, so `git status` lists them as `??`, but the branch
/// we're switching to does, and git treats ignored files as expendable on
/// checkout. Those entries are not user work. Tracked edits, and untracked
/// files no listed ref ignores, still block. Nothing is deleted either way.
fn require_clean_worktree(host: &Host, wt_str: &str, ignore_refs: &[&str]) -> Result<()> {
    let dirty =
        shelbi_ssh::run_capture(host, ["git", "-C", wt_str, "status", "--porcelain", "-z"])?;
    let mut user_dirty: Vec<String> = user_dirty_porcelain_lines(&dirty)
        .into_iter()
        .map(str::to_string)
        .collect();
    if user_dirty.iter().any(|r| r.starts_with("?? ")) && !ignore_refs.is_empty() {
        let excludes = ref_exclude_patterns(host, wt_str, ignore_refs);
        if !excludes.is_empty() {
            let untracked = untracked_not_ignored(host, wt_str, &excludes)?;
            user_dirty.retain(|r| !r.starts_with("?? "));
            user_dirty.extend(untracked.into_iter().map(|p| format!("?? {p}")));
        }
    }
    if !user_dirty.is_empty() {
        return Err(Error::Other(format!(
            "workspace worktree at {wt_str} has uncommitted changes — \
             commit, stash, or discard before assigning a new task:\n{}",
            user_dirty.join("\n")
        )));
    }
    Ok(())
}

/// Every `.gitignore` committed on each of `refs`, rewritten as root-relative
/// patterns for `git ls-files --exclude` (see [`root_relative_ignore_patterns`]).
/// Best-effort: a ref that doesn't resolve contributes nothing, which leaves
/// the caller's check as strict as it was without it.
fn ref_exclude_patterns(host: &Host, wt_str: &str, refs: &[&str]) -> Vec<String> {
    let mut patterns = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        if refs[..i].contains(r) {
            continue;
        }
        let Ok(tree) = shelbi_ssh::run_capture(
            host,
            ["git", "-C", wt_str, "ls-tree", "-r", "--name-only", "-z", r],
        ) else {
            continue;
        };
        let mut files: Vec<&str> = tree
            .split('\0')
            .filter(|p| *p == ".gitignore" || p.ends_with("/.gitignore"))
            .collect();
        // Shallower files first: git lets a deeper `.gitignore` override a
        // shallower one, and among `--exclude` patterns the last match wins.
        files.sort_by_key(|p| p.matches('/').count());
        for file in files {
            let Ok(body) =
                shelbi_ssh::run_capture(host, ["git", "-C", wt_str, "show", &format!("{r}:{file}")])
            else {
                continue;
            };
            let dir = file.strip_suffix(".gitignore").unwrap_or("");
            patterns.extend(root_relative_ignore_patterns(dir, &body));
        }
    }
    patterns
}

/// Rewrite the body of the `.gitignore` in `dir` (`""` for the root, else
/// `"site/"`) as patterns relative to the repo root, with gitignore(5)
/// semantics intact: a pattern with a leading or middle `/` is anchored to
/// `dir`; one without matches at any depth below it (`dir/**/<pattern>`).
/// Negation and a trailing `/` (directories only) carry over.
fn root_relative_ignore_patterns(dir: &str, body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        // Trailing spaces are ignored unless escaped with a backslash, which
        // keeps the one space it escapes.
        let trimmed = line.trim_end_matches(' ');
        let line = if trimmed.ends_with('\\') && trimmed.len() < line.len() {
            &line[..trimmed.len() + 1]
        } else {
            trimmed
        };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if dir.is_empty() {
            out.push(line.to_string());
            continue;
        }
        let (neg, pat) = match line.strip_prefix('!') {
            Some(rest) => ("!", rest),
            None => ("", line),
        };
        let anchored = pat.trim_end_matches('/').contains('/');
        let rewritten = if anchored {
            format!("{neg}{dir}{}", pat.strip_prefix('/').unwrap_or(pat))
        } else {
            format!("{neg}{dir}**/{pat}")
        };
        out.push(rewritten);
    }
    out
}

/// Untracked entries in the worktree that neither its own ignore rules nor
/// `excludes` ignore, collapsed to the directory the way `git status` shows
/// them, minus shelbi's own scratch paths.
fn untracked_not_ignored(host: &Host, wt_str: &str, excludes: &[String]) -> Result<Vec<String>> {
    let mut argv: Vec<String> = [
        "git",
        "-C",
        wt_str,
        "ls-files",
        "--others",
        "--directory",
        "--no-empty-directory",
        "--exclude-standard",
        "-z",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    argv.extend(excludes.iter().map(|p| format!("--exclude={p}")));
    let out = shelbi_ssh::run_capture(host, &argv)?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty() && !is_shelbi_scratch_path(p))
        .map(str::to_string)
        .collect())
}

/// The review-slot counterpart of [`sync_worktree`]: put the worktree on the
/// task branch's tip as a **detached HEAD** and return the commit it serves.
///
/// A review slot only serves the branch; it never commits, so it doesn't need
/// to hold the branch ref. Holding it is actively harmful: git refuses to
/// check a branch out in two worktrees, so a plain `git checkout <branch>`
/// dies with `fatal: '<branch>' is already used by worktree at ...` whenever
/// the branch is live anywhere else in the repository — the hub checkout the
/// user switched onto to build and install, or a worker's worktree. Detaching
/// side-steps that entirely, and leaves the branch free for the merge /
/// branch-delete primitives that run after review.
///
/// The served commit is the branch's current **remote** tip: `origin/<branch>`
/// after a fetch, since the handoff pushes the branch before it reaches review
/// and a worker on another machine only updates origin. When there is no
/// origin, the fetch fails, or the branch isn't on origin, the local branch
/// tip is served instead (the pre-detach behavior, which never fetched). A
/// branch that exists nowhere yet serves the freshly-fetched base, matching
/// the old path that cut the branch off it.
///
/// Like [`sync_worktree`], bails on a worktree holding uncommitted user work.
fn sync_review_worktree(
    host: &Host,
    machine: &Machine,
    worktree: &std::path::Path,
    branch: &str,
    default_branch: &str,
) -> Result<String> {
    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = worktree.to_string_lossy().into_owned();

    let worktree_exists = prune_and_heal_worktree_dir(host, &repo, &wt_str)?;
    let target = resolve_review_checkout_target(host, &repo, branch, default_branch)?;
    checkout_detached(host, &repo, &wt_str, worktree_exists, &target, default_branch)
}

/// The commit `worktree` is on when it holds uncommitted user work, else
/// `None` (a clean worktree, or one that isn't there).
fn commit_under_user_work(host: &Host, worktree: &std::path::Path) -> Option<String> {
    let wt_str = worktree.to_string_lossy();
    let status = shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "status", "--porcelain", "-z"]).ok()?;
    if user_dirty_porcelain_lines(&status).is_empty() {
        return None;
    }
    let head = shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "rev-parse", "HEAD"]).ok()?;
    Some(head.trim().to_string())
}

/// The no-branch counterpart of [`sync_worktree`], for an issue whose workflow
/// hands off a result (`produces: result`): put the worktree on the freshly
/// fetched tip of `base` as a **detached HEAD** and return the commit.
///
/// Nothing is cut, so accepting the issue leaves no branch to clean up, and a
/// commit the worker makes anyway sits on no branch, where the result handoff
/// sees and refuses it. The base is fetched first
/// ([`resolve_fresh_cut_base`]), so the worker reads the current code, and a
/// failed fetch aborts the dispatch rather than serve a stale base.
///
/// Like [`sync_worktree`], bails on a worktree holding uncommitted user work.
fn sync_detached_worktree(
    host: &Host,
    machine: &Machine,
    worktree: &std::path::Path,
    base: &str,
) -> Result<String> {
    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = worktree.to_string_lossy().into_owned();

    let worktree_exists = prune_and_heal_worktree_dir(host, &repo, &wt_str)?;
    let target = resolve_fresh_cut_base(host, &repo, base)?;
    checkout_detached(host, &repo, &wt_str, worktree_exists, &target, base)
}

/// Check `target` out detached in the worktree at `wt_str`, adding the
/// worktree when it doesn't exist yet, and return the commit. An existing
/// worktree holding uncommitted user work is refused first
/// ([`require_clean_worktree`], judged by `target`'s and `default_branch`'s
/// ignore rules).
fn checkout_detached(
    host: &Host,
    repo: &str,
    wt_str: &str,
    worktree_exists: bool,
    target: &str,
    default_branch: &str,
) -> Result<String> {
    if worktree_exists {
        require_clean_worktree(host, wt_str, &[target, default_branch])?;
    }

    let sha = shelbi_ssh::run_capture(
        host,
        ["git", "-C", repo, "rev-parse", "--verify", &format!("{target}^{{commit}}")],
    )?
    .trim()
    .to_string();

    let (argv, out) = if worktree_exists {
        let argv: Vec<String> = vec![
            "git".into(),
            "-C".into(),
            wt_str.into(),
            "checkout".into(),
            "--detach".into(),
            sha.clone(),
        ];
        let out = shelbi_ssh::run(host, &argv);
        (argv, out)
    } else {
        let argv: Vec<String> = vec![
            "git".into(),
            "-C".into(),
            repo.into(),
            "worktree".into(),
            "add".into(),
            "--detach".into(),
            wt_str.into(),
            sha.clone(),
        ];
        let out = worktree_add_with_recovery(host, repo, wt_str, &argv);
        (argv, out)
    };
    let out = out.map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: argv.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(sha)
}

/// The ref a review slot should serve for `branch` — see
/// [`sync_review_worktree`] for the precedence and why.
fn resolve_review_checkout_target(
    host: &Host,
    repo: &str,
    branch: &str,
    default_branch: &str,
) -> Result<String> {
    let has_origin = shelbi_ssh::run(
        host,
        ["git", "-C", repo, "config", "--get", "remote.origin.url"],
    )
    .map_err(Error::Io)?
    .status
    .success();
    if has_origin {
        // An explicit refspec so the remote-tracking ref updates even on a
        // clone with a narrowed `remote.origin.fetch`. Resilient for the same
        // flaky-ControlMaster reason as `resolve_fresh_cut_base`.
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        let fetch = shelbi_ssh::run_resilient(host, ["git", "-C", repo, "fetch", "origin", &refspec])
            .map_err(Error::Io)?;
        if fetch.status.success() {
            return Ok(format!("refs/remotes/origin/{branch}"));
        }
    }
    let local = format!("refs/heads/{branch}");
    let local_exists = shelbi_ssh::run(
        host,
        ["git", "-C", repo, "rev-parse", "--verify", "--quiet", &local],
    )
    .map_err(Error::Io)?
    .status
    .success();
    if local_exists {
        return Ok(local);
    }
    resolve_fresh_cut_base(host, repo, default_branch)
}

/// Assert the worktree's HEAD is at `sha` — the review-slot form of
/// [`verify_worktree_on_branch`]. A review slot is deliberately detached (see
/// [`sync_review_worktree`]), so it is checked by commit rather than by branch
/// name.
pub(crate) fn verify_worktree_at_commit(
    host: &Host,
    worktree: &std::path::Path,
    sha: &str,
) -> Result<()> {
    let wt_str = worktree.to_string_lossy().into_owned();
    let head = shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "rev-parse", "HEAD"])?;
    let head = head.trim();
    if head != sha {
        return Err(Error::Other(format!(
            "refusing to start: worktree at {wt_str} has HEAD at `{head}` \
             but the load checked out `{sha}` — start it again after \
             checking the worktree",
        )));
    }
    Ok(())
}

/// Assert the worktree's HEAD is attached to `branch` — the dispatch
/// path's branch-discipline check
/// (bug-worker-commit-landed-on-hub-main-checkout). Runs after
/// [`sync_worktree`], which should already guarantee it, so any failure
/// here means the sync raced another actor or healed into the wrong
/// state; the caller aborts the dispatch before an agent can commit on
/// the wrong ref. A detached HEAD reports as `HEAD` and fails the check
/// too — an agent must never start detached.
pub(crate) fn verify_worktree_on_branch(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
) -> Result<()> {
    let wt_str = worktree.to_string_lossy().into_owned();
    let head = shelbi_ssh::run_capture(
        host,
        ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    let head = head.trim();
    if head != branch {
        return Err(Error::Other(format!(
            "refusing to dispatch: worktree at {wt_str} has HEAD on `{head}` \
             but the task expects branch `{branch}` — re-run `shelbi task \
             start` after checking the worktree, or fix the checkout manually",
        )));
    }
    Ok(())
}

/// Prepare a workspace's worktree for a **resume** ([`resume_workspace_on_task`])
/// — the preserve-in-flight-work counterpart to [`sync_worktree`].
///
/// The whole point of resume is that the worker's in-flight state survives, so
/// this deliberately does the opposite of `sync_worktree` in two places:
///
/// - It **never bails on a dirty worktree** and **never resets or
///   re-checks-out the branch**. When the worktree already exists (the common
///   case — the tmux session was killed but the worktree is intact), it is left
///   exactly as the worker left it: same branch, same commits, same uncommitted
///   changes. We don't even verify which branch is checked out — forcing it
///   back onto `branch` could stash/lose work, and a resume trusts the tree.
/// - It only touches git when the worktree is **missing entirely** (e.g. a
///   prior teardown removed it, or a dispatch died mid-`worktree add`). Then it
///   recreates the worktree checked out on the task's existing `branch`; if the
///   branch somehow doesn't exist either, it cuts one off a fresh base (same
///   [`resolve_fresh_cut_base`] the dev path uses) so the recreate still
///   succeeds rather than wedging the resume.
///
/// The stale-`.git`-gitlink healing (Shelbi ContextStore
/// docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F5) is shared with `sync_worktree`: a dir
/// present without a valid `.git` is force-removed and recreated so a later
/// `worktree add` doesn't abort with "already exists".
fn sync_worktree_for_resume(
    host: &Host,
    machine: &Machine,
    worktree: &std::path::Path,
    checkout: &crate::branch::Checkout,
    default_branch: &str,
) -> Result<()> {
    // No Git: no git to run, only the workspace's own directory to make again.
    if let crate::branch::Checkout::NoGit = checkout {
        let dir = shelbi_core::pool::ShelbiDir::within(machine, worktree).ok_or_else(|| {
            Error::Other(format!("{} isn't a workspace directory of machine `{}`", worktree.display(), machine.name))
        })?;
        return crate::folder::ensure_scratch(host, &dir);
    }
    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = worktree.to_string_lossy().into_owned();

    // Prune stale bookkeeping, then heal a present-but-invalid worktree dir
    // (Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F5) exactly as `sync_worktree` does. Best-effort.
    let _ = shelbi_ssh::run(host, ["git", "-C", &repo, "worktree", "prune"]);

    let has_git = shelbi_ssh::run(host, ["test", "-d", &format!("{wt_str}/.git")])
        .map_err(Error::Io)?
        .status
        .success()
        || shelbi_ssh::run(host, ["test", "-f", &format!("{wt_str}/.git")])
            .map_err(Error::Io)?
            .status
            .success();

    if has_git {
        // Worktree is intact — preserve it verbatim. This is the whole
        // contract of resume: don't touch the branch, the commits, or the
        // uncommitted changes. The one repair we must make is reattaching a
        // DETACHED HEAD the post-handoff detach left behind (see
        // `reattach_detached_resume_head`): a worker relaunched on a detached
        // worktree commits on a detached HEAD, and the handoff's `push_branch`
        // (which pushes the branch ref) misses those commits
        // (bug-resume-leaves-detached-worktree). A branchless issue is
        // detached by design, so there is nothing to reattach.
        return match checkout {
            crate::branch::Checkout::Branch(branch) => reattach_detached_resume_head(host, &wt_str, branch),
            crate::branch::Checkout::Detached { .. } | crate::branch::Checkout::NoGit => Ok(()),
        };
    }

    // No valid worktree. If a dir is lingering (created but never got its
    // `.git`), force-remove it so the `worktree add` below starts clean.
    let dir_present = shelbi_ssh::run(host, ["test", "-d", &wt_str])
        .map_err(Error::Io)?
        .status
        .success();
    if dir_present {
        let _ = shelbi_ssh::run(
            host,
            ["git", "-C", &repo, "worktree", "remove", "--force", &wt_str],
        );
        if let Some(dir) = workspace_dir_under(&repo, &wt_str) {
            crate::folder::remove_shelbi_dir(host, &dir);
        }
    }

    // A branchless issue gets its detached checkout of the fresh base back.
    let branch = match checkout {
        crate::branch::Checkout::Branch(branch) => branch.as_str(),
        crate::branch::Checkout::Detached { base } => {
            sync_detached_worktree(host, machine, worktree, base)?;
            return Ok(());
        }
        crate::branch::Checkout::NoGit => unreachable!("returned above"),
    };

    // Recreate the worktree on the task's existing branch. A resume always
    // follows a task that was already in progress, so the branch should exist;
    // fall back to cutting a fresh one off a current base if it somehow
    // doesn't, rather than failing the recreate.
    let branch_exists =
        shelbi_ssh::run(host, ["git", "-C", &repo, "rev-parse", "--verify", branch])
            .map_err(Error::Io)?
            .status
            .success();

    let mut argv: Vec<String> = vec![
        "git".into(),
        "-C".into(),
        repo.clone(),
        "worktree".into(),
        "add".into(),
    ];
    if branch_exists {
        argv.push(wt_str.clone());
        argv.push(branch.into());
    } else {
        let base = resolve_fresh_cut_base(host, &repo, default_branch)?;
        argv.push("--no-track".into());
        argv.push("-b".into());
        argv.push(branch.into());
        argv.push(wt_str.clone());
        argv.push(base);
    }
    let out = worktree_add_with_recovery(host, &repo, &wt_str, &argv).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: argv.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Reattach a resumed worktree's HEAD to its task `branch` when the
/// post-handoff detach left it parked at the branch tip
/// (bug-resume-leaves-detached-worktree).
///
/// At handoff [`detach_workspace_worktree`] runs `git checkout --detach`, which
/// parks HEAD at the branch tip commit with the branch ref released but the
/// working tree byte-for-byte unchanged. [`sync_worktree_for_resume`] otherwise
/// leaves an intact worktree verbatim, so a resume relaunched on that detached
/// worktree would have the worker commit on a detached HEAD; the handoff's
/// `push_branch` pushes the *branch* ref and silently misses those commits.
/// Reattaching HEAD to `branch` here restores the pre-handoff state without
/// touching the tree.
///
/// This is the resume counterpart of the dev-start path's `git checkout
/// <branch>` in [`sync_worktree`] — it reattaches only when it can do so
/// losslessly, and it holds the three resume guard rails:
///
/// - An **attached** HEAD (on the task branch or any other) is left verbatim —
///   resume trusts the tree and must never force a checkout that could lose
///   work. This is the common no-op case.
/// - A detached HEAD that has **diverged** from the branch tip means something
///   already committed on the detached HEAD; reattaching with a plain
///   `git checkout <branch>` would abandon those commits. Refuse instead, with a
///   message naming both commits so the operator can reconcile by hand.
/// - If the branch ref is somehow absent there is nothing to reattach to, so
///   the detached HEAD is left as-is (the recreate path handles a *missing*
///   worktree, not this one).
fn reattach_detached_resume_head(host: &Host, wt_str: &str, branch: &str) -> Result<()> {
    // A detached HEAD reports the literal `HEAD`; anything else is a branch
    // name and is preserved untouched.
    let head_ref = shelbi_ssh::run_capture(
        host,
        ["git", "-C", wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    if head_ref.trim() != "HEAD" {
        return Ok(());
    }

    // Detached. Without the branch ref there's nothing to reattach to — leave
    // the worktree as-is rather than guess.
    let branch_exists = shelbi_ssh::run(
        host,
        ["git", "-C", wt_str, "rev-parse", "--verify", "--quiet", branch],
    )
    .map_err(Error::Io)?
    .status
    .success();
    if !branch_exists {
        return Ok(());
    }

    // Reattach only when HEAD sits exactly at the branch tip — the byte-for-byte
    // state the detach left. Any difference means work landed on the detached
    // HEAD (or the branch moved underneath it); refuse rather than silently
    // discard it with a plain checkout.
    let head_sha = shelbi_ssh::run_capture(host, ["git", "-C", wt_str, "rev-parse", "HEAD"])?
        .trim()
        .to_string();
    let branch_sha = shelbi_ssh::run_capture(host, ["git", "-C", wt_str, "rev-parse", branch])?
        .trim()
        .to_string();
    if head_sha != branch_sha {
        return Err(Error::Other(format!(
            "refusing to resume: worktree at {wt_str} has a detached HEAD at {head_sha} but \
             task branch `{branch}` is at {branch_sha} — the detached HEAD has diverged from the \
             branch, so reattaching would abandon commits made on it. Reconcile by hand (inspect \
             the worktree, then `git -C {wt_str} checkout {branch}` or merge/branch the detached \
             work) before resuming."
        )));
    }

    let out = shelbi_ssh::run(host, ["git", "-C", wt_str, "checkout", branch]).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt_str} checkout {branch}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Ensure `workspace`'s worktree exists and is checked out on `branch`,
/// creating it (off `default_branch` if the branch is somehow absent) when
/// it's missing — WITHOUT disturbing an existing worktree's in-flight state.
///
/// This is the pane wrapper's safety net against launching the agent in
/// `$HOME` (bug-review-workspace-open-creates-missing-worktree): when a task
/// is assigned to a workspace whose worktree hasn't been created yet — e.g. a
/// review workspace picking up a task that's already in Review — the wrapper
/// calls this before `cd`-ing so the agent starts in the worktree rather than
/// the `cd`-with-no-arg home fallback. It delegates to
/// [`sync_worktree_for_resume`] rather than [`sync_worktree`] so it can't
/// drift from the resume path and, like resume, never resets or bails on an
/// existing worktree — the only case it acts on is a fully-missing one.
pub fn ensure_workspace_worktree(
    project_name: &str,
    machine: &Machine,
    workspace: &WorkspaceSpec,
    branch: &str,
    default_branch: &str,
) -> Result<()> {
    let host = machine.host();
    let worktree = workspace_worktree(machine, workspace);
    // This recovery path sometimes runs without an outer workspace lock. It
    // therefore takes the Git lock directly; callers that do hold a workspace
    // lock already follow the required workspace -> Git ordering.
    let _git_worktree_lock = shelbi_state::lock_git_worktrees(project_name)?;
    let checkout = crate::branch::Checkout::Branch(branch.to_string());
    sync_worktree_for_resume(&host, machine, &worktree, &checkout, default_branch)
}

/// Materialize an *idle* workspace worktree for `shelbi workspace add` — the
/// resting state a slot sits in between tasks, before any task branch exists.
///
/// Unlike the dispatch/resume paths, there is no task branch yet, so the
/// worktree is created with a **detached HEAD** at a fresh base
/// (`resolve_fresh_cut_base(default_branch)` — `origin/<default>` when a remote
/// exists, else the local default). A detached checkout is deliberate: the
/// project's default branch is already checked out in the main working tree and
/// git refuses to check the same branch out twice, and a resting slot must not
/// hold the default branch anyway. The first dispatch onto the slot switches it
/// onto the task branch via [`sync_worktree`] (a detached HEAD reads as not-on-
/// branch, so it checks out the task branch cleanly).
///
/// Idempotent: an already-materialized worktree (valid `.git`) is left as-is.
/// Shares the stale-`.git`-gitlink healing with the other worktree paths.
pub fn materialize_idle_worktree(
    project_name: &str,
    machine: &Machine,
    workspace: &WorkspaceSpec,
    default_branch: &str,
) -> Result<()> {
    let host = machine.host();
    let worktree = workspace_worktree(machine, workspace);
    let _git_worktree_lock = shelbi_state::lock_git_worktrees(project_name)?;

    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = worktree.to_string_lossy().into_owned();

    // Prune stale bookkeeping, then heal a present-but-invalid worktree dir
    // (created but never got its `.git`) exactly as the sync paths do.
    let _ = shelbi_ssh::run(&host, ["git", "-C", &repo, "worktree", "prune"]);

    let has_git = shelbi_ssh::run(&host, ["test", "-d", &format!("{wt_str}/.git")])
        .map_err(Error::Io)?
        .status
        .success()
        || shelbi_ssh::run(&host, ["test", "-f", &format!("{wt_str}/.git")])
            .map_err(Error::Io)?
            .status
            .success();
    if has_git {
        // Already materialized — leave it exactly as it is.
        return Ok(());
    }

    let dir_present = shelbi_ssh::run(&host, ["test", "-d", &wt_str])
        .map_err(Error::Io)?
        .status
        .success();
    if dir_present {
        let _ = shelbi_ssh::run(
            &host,
            ["git", "-C", &repo, "worktree", "remove", "--force", &wt_str],
        );
        crate::folder::remove_shelbi_dir(&host, &shelbi_core::pool::ShelbiDir::of(machine, workspace));
    }

    // A repository with no commits fails both steps below with git's own
    // words for a missing ref: say what's missing instead.
    let no_commits = || {
        crate::lifecycle::has_no_commits(&host, &repo).then(|| {
            Error::Other(format!("{} Commit your files, then try again.", crate::lifecycle::NO_COMMITS))
        })
    };
    let base = resolve_fresh_cut_base(&host, &repo, default_branch).map_err(|e| no_commits().unwrap_or(e))?;
    let argv: Vec<String> = [
        "git", "-C", &repo, "worktree", "add", "--detach", &wt_str, &base,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let out = worktree_add_with_recovery(&host, &repo, &wt_str, &argv).map_err(Error::Io)?;
    if !out.status.success() {
        if let Some(why) = no_commits() {
            return Err(why);
        }
        return Err(Error::Command {
            cmd: argv.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Tear down a workspace's worktree for `shelbi workspace rm` —
/// `git worktree remove --force` followed by a best-effort `rm -rf` so a
/// lingering dir (e.g. a present-but-invalid one git won't remove) is cleared
/// too. Idempotent: a workspace whose worktree was never materialized (nothing
/// registered, no dir) is a no-op success. Callers kill the pane first.
pub fn remove_workspace_worktree(
    project: &Project,
    machine: &Machine,
    workspace: &WorkspaceSpec,
) -> Result<()> {
    let host = machine.host();
    let dir = shelbi_core::pool::ShelbiDir::of(machine, workspace);
    let _git_worktree_lock = shelbi_state::lock_git_worktrees(&project.name)?;

    let repo = machine.work_dir.to_string_lossy().into_owned();
    let wt_str = dir.path().to_string_lossy().into_owned();

    // With no Git there is only a directory, and for the folder workspace
    // what Shelbi added to the folder, which comes back out. The folder itself
    // stays. Git run from the folder would prune the worktrees of a repository
    // around it.
    if project.no_git() {
        return crate::folder::remove_workspace(project, machine, workspace);
    }

    // Best-effort git deregistration — a `remove` that finds nothing
    // registered is a harmless non-zero exit — then force-delete the dir so no
    // stale tree is left behind, and prune the (now dangling) bookkeeping.
    let _ = shelbi_ssh::run(
        &host,
        ["git", "-C", &repo, "worktree", "remove", "--force", &wt_str],
    );
    crate::folder::remove_shelbi_dir(&host, &dir);
    let _ = shelbi_ssh::run(&host, ["git", "-C", &repo, "worktree", "prune"]);
    // What Shelbi added to the folder while the project had no Git, if it did,
    // comes out with the workspace too.
    crate::folder::clear_folder(project, machine, workspace)
}

/// If a workspace worktree on this machine is currently on `branch`, switch
/// it to a detached HEAD so the branch ref is free for another worktree to
/// claim. Bails on a dirty workspace worktree (we'd silently lose work).
///
/// [`sync_worktree`] uses this on the dispatch path (Shelbi ContextStore
/// docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F14): re-dispatching a
/// task whose branch is live in another workspace's worktree would otherwise
/// die on `fatal: '<branch>' is already checked out`. It's safe to call from
/// there because the dispatch only reaches its checkout when the *target*
/// worktree's HEAD is already off `branch`, so this never detaches the
/// worktree it's about to check the branch back out into.
pub(crate) fn release_branch_from_workspace_worktrees(
    host: &Host,
    project: &Project,
    machine: &Machine,
    branch: &str,
) -> Result<()> {
    for workspace in &project.workspaces {
        if workspace.machine != machine.name {
            continue;
        }
        let wt: PathBuf = workspace_worktree(machine, workspace);
        let wt_str = wt.to_string_lossy().into_owned();
        // Skip workspaces without an actual worktree yet.
        let exists = shelbi_ssh::run(host, ["test", "-e", &format!("{wt_str}/.git")])
            .map_err(Error::Io)?
            .status
            .success();
        if !exists {
            continue;
        }
        let head = shelbi_ssh::run_capture(
            host,
            ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
        )?;
        if head.trim() != branch {
            continue;
        }
        // Ignore shelbi's own footprint (`.claude/` deploy files, `.shelbi/`
        // runtime scratch) the same way the sibling clean-worktree checks do —
        // a repo that commits `.claude/` leaves that untracked footprint here
        // after every dispatch, and refusing to release the branch over it
        // wedges a bounced review task's re-dispatch. Mirrors `sync_worktree`
        // and `rebase_workspace_branch_onto_default`.
        let dirty =
            shelbi_ssh::run_capture(host, ["git", "-C", &wt_str, "status", "--porcelain", "-z"])?;
        let user_dirty = user_dirty_porcelain_lines(&dirty);
        if !user_dirty.is_empty() {
            return Err(Error::Other(format!(
                "workspace `{}`'s worktree is on `{branch}` with uncommitted \
                 changes — commit, stash, or discard first:\n{}",
                workspace.name,
                user_dirty.join("\n")
            )));
        }
        // Detach HEAD on the workspace's worktree — frees the branch ref so
        // another worktree can claim it. We avoid switching to a named branch
        // here because the natural choice (`default_branch`) is typically
        // checked out elsewhere, and git refuses to double-claim a branch
        // across worktrees. sync_worktree will re-attach to the right branch
        // the next time the workspace gets a task.
        let out = shelbi_ssh::run(host, ["git", "-C", &wt_str, "checkout", "--detach"])
            .map_err(Error::Io)?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: format!("git -C {wt_str} checkout --detach"),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }
    Ok(())
}

/// Outcome of [`detach_workspace_worktree`], reported so the caller can emit a
/// single traceable `events.log` line either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetachOutcome {
    /// HEAD was pointed at the current commit with the branch ref released.
    /// `from_branch` is the branch the worktree held before (or `None` if it
    /// was already detached — the detach is idempotent).
    Detached { from_branch: Option<String> },
    /// The worktree isn't present on disk (never created, or already torn
    /// down) — there's no branch to free, so this is a benign no-op.
    NoWorktree,
    /// The detach was deliberately NOT performed because the worktree still
    /// holds work that isn't safe to free on a non-marker handoff — it has
    /// uncommitted user changes, or its branch is ahead of `origin/<branch>`.
    /// `reason` is a short token for the log (`uncommitted-changes(N)` /
    /// `unpushed-commits`). Only [`detach_workspace_worktree_if_handoff_safe`]
    /// returns this; the unconditional [`detach_workspace_worktree`] never does.
    Skipped { reason: String },
    /// The detach couldn't be performed (probe or `git checkout --detach`
    /// errored). `reason` is a short snippet for the log; the caller keeps the
    /// handoff standing regardless.
    Failed { reason: String },
}

/// Point a workspace worktree's HEAD at its current commit in *detached* state,
/// releasing the branch ref so no worktree holds it. This is the root-cause fix
/// for the post-handoff "branch is already checked out at `<worktree>`" family
/// of failures: git refuses to check out or delete a branch that's live in
/// another worktree, so a finished worker sitting on its task branch blocks the
/// review checkout and the merge / `delete_branch` primitives that come next.
///
/// Detaching *in place* (no target commit) leaves the working tree byte-for-byte
/// unchanged — it only rewrites `HEAD` from `ref: refs/heads/<branch>` to the
/// raw commit sha. The branch ref and every commit on it survive untouched; the
/// branch simply becomes free for another worktree to claim or for a delete to
/// remove. We deliberately do NOT `git checkout <default_branch>` (a named
/// checkout): the default branch is normally live in the hub's own clone, and
/// git won't let two worktrees hold the same branch.
///
/// Idempotent: a worktree whose HEAD is already detached re-detaches cleanly and
/// reports `from_branch: None`. Best-effort by contract — every failure surfaces
/// as [`DetachOutcome::Failed`]/[`DetachOutcome::NoWorktree`] rather than a
/// panic, so a caller on the handoff path can log it and move on without rolling
/// the handoff back.
///
/// A subsequent dispatch onto this workspace re-attaches the worktree to the new
/// task branch via [`sync_worktree`] / [`release_branch_from_workspace_worktrees`],
/// so leaving the idle worktree detached is safe and expected.
pub fn detach_workspace_worktree(host: &Host, worktree: &Path) -> DetachOutcome {
    let wt_str = worktree.to_string_lossy().into_owned();

    // Nothing to free if the worktree was never materialized. Each step is
    // bounded by `POLLER_GIT_DEADLINE` (via `run_git_bounded` /
    // `run_capture_with_deadline`): detach runs on the poller thread *and* in
    // the Zen probe test setup, so an unbounded `test`/`git` child here could
    // freeze a poll loop or hang a probe test on a loaded machine.
    match run_git_bounded(host, ["test", "-e", &format!("{wt_str}/.git")]) {
        Ok(o) if o.status.success() => {}
        Ok(_) => return DetachOutcome::NoWorktree,
        Err(e) => {
            return DetachOutcome::Failed {
                reason: format!("worktree_probe_failed:{e}"),
            }
        }
    }

    // Record the branch we're releasing, for the event. An already-detached
    // HEAD reports the literal `HEAD`, which we normalize to `None`.
    let from_branch = shelbi_ssh::run_capture_with_deadline(
        host,
        ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
        POLLER_GIT_DEADLINE,
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|b| !b.is_empty() && b != "HEAD");

    let out = match run_git_bounded(host, ["git", "-C", &wt_str, "checkout", "--detach"]) {
        Ok(o) => o,
        Err(e) => {
            return DetachOutcome::Failed {
                reason: format!("checkout_detach_spawn_failed:{e}"),
            }
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reason = stderr
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("checkout_detach_failed")
            .to_string();
        return DetachOutcome::Failed { reason };
    }
    DetachOutcome::Detached { from_branch }
}

/// Undo [`detach_workspace_worktree`] after a ready handoff that didn't land:
/// put the worker's worktree back on `branch` so the worker it hands the task
/// back to finds the branch it was working on. Only a detached HEAD is
/// touched; a worktree already on a branch (the worker got there first) is
/// left alone. Best-effort: `false` means the worktree is still detached (or
/// missing), and the worker has to `git checkout` the branch itself.
pub fn reattach_workspace_worktree(host: &Host, worktree: &Path, branch: &str) -> bool {
    let wt_str = worktree.to_string_lossy().into_owned();
    let head = shelbi_ssh::run_capture_with_deadline(
        host,
        ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
        POLLER_GIT_DEADLINE,
    )
    .map(|s| s.trim().to_string());
    match head {
        Ok(h) if h == "HEAD" => {}
        Ok(h) => return h == branch,
        Err(_) => return false,
    }
    matches!(
        run_git_bounded(host, ["git", "-C", &wt_str, "checkout", "-q", branch, "--"]),
        Ok(o) if o.status.success()
    )
}

/// Guarded [`detach_workspace_worktree`] for the **non-marker** active→handoff
/// paths — an orchestrator heartbeat recovery, a hand `shelbi issue move`, or a
/// board drag — that promote a card without the worker's ready marker.
///
/// The ready-marker handoff detaches unconditionally, and safely: it only runs
/// after the worker signalled "done" and the poller rebased + pushed, so the
/// worktree is always clean and `origin/<branch>` already carries the tip.
/// A non-marker handoff has neither guarantee — it can fire while the worker
/// was interrupted mid-task, its worktree holding uncommitted edits or commits
/// it never pushed. Detaching *in place* still loses no work (see
/// [`detach_workspace_worktree`]), but freeing the branch invites the next
/// dispatch's [`sync_worktree`] reset and the review edge's `delete_branch` to
/// run against a tip that only exists locally. So we detach ONLY when:
///
/// 1. the worktree is clean of *user-authored* changes (shelbi's own `.shelbi/`
///    / `.claude/` footprint never counts — see [`user_dirty_porcelain_lines`]),
///    and
/// 2. its branch is not ahead of `origin/<branch>` — every commit is already
///    published, which is the state the review checkout and the Zen probe read.
///
/// A worktree that fails either guard is left exactly as it is and reported as
/// [`DetachOutcome::Skipped`] with a short reason, so the branch stays held and
/// the board history records *why* no detach happened. An already-detached HEAD
/// has no branch to publish-check and falls straight through to the idempotent
/// detach. Best-effort like its sibling: every git failure surfaces as
/// [`DetachOutcome::Failed`] rather than a panic.
pub fn detach_workspace_worktree_if_handoff_safe(host: &Host, worktree: &Path) -> DetachOutcome {
    let wt_str = worktree.to_string_lossy().into_owned();

    // Nothing to free if the worktree was never materialized. Bounded like the
    // rest of this path (see [`detach_workspace_worktree`]'s note).
    match run_git_bounded(host, ["test", "-e", &format!("{wt_str}/.git")]) {
        Ok(o) if o.status.success() => {}
        Ok(_) => return DetachOutcome::NoWorktree,
        Err(e) => {
            return DetachOutcome::Failed {
                reason: format!("worktree_probe_failed:{e}"),
            }
        }
    }

    // Guard 1 — never free a branch out from under uncommitted *user* work.
    // `-z` is load-bearing so odd paths don't mis-parse and so shelbi's own
    // scratch is carved out cleanly (the same read `rebase`/`sync` rely on).
    match run_git_bounded(host, ["git", "-C", &wt_str, "status", "--porcelain", "-z"]) {
        Ok(o) if o.status.success() => {
            let porcelain = String::from_utf8_lossy(&o.stdout);
            let dirty = user_dirty_porcelain_lines(&porcelain);
            if !dirty.is_empty() {
                return DetachOutcome::Skipped {
                    reason: format!("uncommitted-changes({})", dirty.len()),
                };
            }
        }
        Ok(o) => {
            return DetachOutcome::Failed {
                reason: format!("status_failed:{}", String::from_utf8_lossy(&o.stderr).trim()),
            }
        }
        Err(e) => {
            return DetachOutcome::Failed {
                reason: format!("status_spawn_failed:{e}"),
            }
        }
    }

    // Guard 2 — never free a branch whose tip isn't on origin yet. On a branch,
    // require `origin/<branch>` to resolve AND `origin/<branch>..HEAD` to be
    // empty (nothing ahead / never pushed both skip). An already-detached HEAD
    // normalizes to `None` and skips the check — it has no branch to publish.
    let branch = shelbi_ssh::run_capture_with_deadline(
        host,
        ["git", "-C", &wt_str, "rev-parse", "--abbrev-ref", "HEAD"],
        POLLER_GIT_DEADLINE,
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|b| !b.is_empty() && b != "HEAD");

    if let Some(branch) = &branch {
        let ahead = run_git_bounded(
            host,
            [
                "git",
                "-C",
                &wt_str,
                "rev-list",
                "--count",
                &format!("origin/{branch}..HEAD"),
            ],
        );
        // Published-and-current == the command succeeded (so `origin/<branch>`
        // exists) and reported zero commits ahead. A missing remote branch
        // (never pushed) errors here, which reads as "not published" — skip.
        let published_and_current = matches!(
            &ahead,
            Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "0"
        );
        if !published_and_current {
            return DetachOutcome::Skipped {
                reason: "unpushed-commits".to_string(),
            };
        }
    }

    detach_workspace_worktree(host, worktree)
}

/// Release the assigned workspace's worktree from the task branch after a
/// **non-marker** active→handoff move (an orchestrator heartbeat recovery, a
/// hand `shelbi issue move`, or a board drag) — the same release the
/// ready-marker handoff performs via `detach_workspace_worktree_after_handoff`,
/// but routed through the guarded
/// [`detach_workspace_worktree_if_handoff_safe`] so an interrupted worker's
/// uncommitted or unpushed work is never freed out from under it.
///
/// Best-effort and self-logging by contract: the move already landed and is the
/// source of truth, so every outcome is only recorded to `events.log`
/// (`worktree-detach … status=ok|skipped|failed`) and nothing is propagated.
/// A task with no assigned workspace, or one naming a workspace/machine the
/// project no longer declares, is a quiet no-op — there's no worktree holding
/// the branch.
pub fn detach_assigned_worktree_on_handoff(project: &Project, task: &Issue) {
    let Some(ws_name) = task.assigned_to.as_deref() else {
        return; // No assigned workspace — nothing holds the branch.
    };
    let Some(spec) = project.workspace(ws_name) else {
        tracing::debug!(task = %task.id, workspace = %ws_name, "handoff detach: workspace not declared in project config");
        return;
    };
    let Some(machine) = project.machine(&spec.machine) else {
        tracing::debug!(task = %task.id, workspace = %ws_name, machine = %spec.machine, "handoff detach: workspace names an unknown machine");
        return;
    };
    // With No Git there is no branch to free, and git run in the workspace's
    // directory would answer for a repository around it.
    if project.no_git() {
        return;
    }
    let host = machine.host();
    let worktree = workspace_worktree(machine, spec);

    match detach_workspace_worktree_if_handoff_safe(&host, &worktree) {
        DetachOutcome::Detached { from_branch } => {
            let branch = from_branch.as_deref().unwrap_or("(already-detached)");
            if let Err(e) =
                shelbi_state::append_worktree_detach_event(&task.id, ws_name, branch, true, "")
            {
                tracing::warn!(task = %task.id, workspace = %ws_name, error = %e, "append_worktree_detach_event failed");
            }
            tracing::info!(
                task = %task.id,
                workspace = %ws_name,
                branch = %branch,
                "detached worker worktree on non-marker handoff; branch free for review checkout / probe",
            );
        }
        DetachOutcome::Skipped { reason } => {
            // Leave the worktree attached (in-flight work), but record why so a
            // later `shelbi zen probe` refusal traces back to this skip rather
            // than looking silent.
            let branch =
                worktree_current_branch(&host, &worktree).unwrap_or_else(|| "?".to_string());
            if let Err(e) = shelbi_state::append_worktree_detach_skipped_event(
                &task.id, ws_name, &branch, &reason,
            ) {
                tracing::warn!(task = %task.id, workspace = %ws_name, error = %e, "append_worktree_detach_skipped_event failed");
            }
            tracing::info!(
                task = %task.id,
                workspace = %ws_name,
                reason = %reason,
                "left worker worktree attached on non-marker handoff (uncommitted or unpushed work)",
            );
        }
        DetachOutcome::NoWorktree => {
            tracing::debug!(task = %task.id, workspace = %ws_name, "no worktree to detach on non-marker handoff");
        }
        DetachOutcome::Failed { reason } => {
            if let Err(e) =
                shelbi_state::append_worktree_detach_event(&task.id, ws_name, "?", false, &reason)
            {
                tracing::warn!(task = %task.id, workspace = %ws_name, error = %e, "append_worktree_detach_event failed");
            }
            tracing::warn!(
                task = %task.id,
                workspace = %ws_name,
                reason = %reason,
                "non-marker handoff worktree detach failed; task branch may still be held",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new conversation Shelbi doesn't name.
    const NEW: SessionPlan = SessionPlan::Fresh { id: None };

    use shelbi_core::{AgentRunnerSpec, MachineKind, OrchestratorSpec, ResolvedReviewRecipe};
    use std::collections::BTreeMap;

    fn run_git_here(repo: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[test]
    fn worktree_current_branch_reads_head_and_tolerates_a_missing_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_here(&repo, &["init", "-q", "-b", "main"]);
        run_git_here(&repo, &["config", "user.email", "t@example.com"]);
        run_git_here(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("f"), "x\n").unwrap();
        run_git_here(&repo, &["add", "f"]);
        run_git_here(&repo, &["commit", "-q", "-m", "init"]);

        assert_eq!(
            worktree_current_branch(&Host::Local, &repo).as_deref(),
            Some("main"),
        );

        // A missing directory is "unknown", not an error.
        assert_eq!(
            worktree_current_branch(&Host::Local, &tmp.path().join("nope")),
            None,
        );

        // A detached HEAD has no branch to name.
        let head = {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_git_here(&repo, &["checkout", "-q", &head]);
        assert_eq!(worktree_current_branch(&Host::Local, &repo), None);
    }

    #[test]
    fn review_recipe_section_renders_resolved_commands_under_the_anchor() {
        let recipe = ResolvedReviewRecipe {
            workdir: Some("site".into()),
            setup: Some("npm install --no-audit --no-fund".into()),
            serve: "npm run dev -- -p 4310".into(),
            ready: Some("curl -sf http://localhost:4310".into()),
            url: Some("http://localhost:4310".into()),
            port: Some(4310),
        };
        let section = render_review_recipe_section(&recipe, false);
        // The charter keys off this exact heading to tell "bring up" from no-recipe.
        assert!(section.contains("## Review recipe"), "{section}");
        assert!(section.contains("`site`"), "{section}");
        assert!(section.contains("npm run dev -- -p 4310"), "{section}");
        assert!(section.contains("curl -sf http://localhost:4310"), "{section}");
        assert!(section.contains("http://localhost:4310"), "{section}");
        // Port resolved → no misconfiguration warning.
        assert!(!section.contains("no assigned slot"), "{section}");
        // Unwrapped (remote / dev) renders the bare serve command.
        assert!(
            !section.contains("shelbi __review-serve"),
            "unwrapped recipe must not carry the wrapper: {section}"
        );
    }

    #[test]
    fn review_recipe_section_wraps_the_serve_line_for_a_local_slot() {
        // A local review slot renders the serve line through the lifecycle
        // wrapper so teardown can reap the whole server tree. The wrapped line
        // carries the recipe's own serve command verbatim as the inner cmd.
        let recipe = ResolvedReviewRecipe {
            workdir: Some("site".into()),
            setup: Some("npm install --no-audit --no-fund".into()),
            serve: "npm run dev -- -p 4310".into(),
            ready: Some("curl -sf http://localhost:4310".into()),
            url: Some("http://localhost:4310".into()),
            port: Some(4310),
        };
        let section = render_review_recipe_section(&recipe, true);
        assert!(
            section.contains("shelbi __review-serve -- npm run dev -- -p 4310"),
            "{section}"
        );
        // The inner serve command is preserved unchanged; setup/ready/url are
        // never wrapped.
        assert!(section.contains("curl -sf http://localhost:4310"), "{section}");
        assert!(
            section.contains("npm install --no-audit --no-fund"),
            "{section}"
        );
        assert!(
            !section.contains("shelbi __review-serve -- npm install"),
            "setup must not be wrapped: {section}"
        );
    }

    #[test]
    fn review_recipe_section_warns_loudly_when_the_slot_port_is_missing() {
        // A declared recipe but no slot: placeholders stay literal and the
        // agent is told to stop and report rather than guess a port.
        let recipe = ResolvedReviewRecipe {
            workdir: None,
            setup: None,
            serve: "npm run dev -- -p $SLOT".into(),
            ready: None,
            url: None,
            port: None,
        };
        let section = render_review_recipe_section(&recipe, false);
        assert!(section.contains("no assigned slot"), "{section}");
        assert!(section.contains("Do NOT guess a port"), "{section}");
    }

    /// The poller probes every review slot each tick (twice when the probe can't
    /// confirm serving) and the sidebar probes on every refresh. On a GitHub
    /// board each probe used to be a live conditional `get` of the review task,
    /// a steady stream of GETs for an issue that hadn't changed. The probe only
    /// needs the card's workflow, so an id the published index carries must be
    /// served from it with no `gh` call; only an id the index lacks falls back.
    #[test]
    fn review_probes_read_the_task_from_the_board_index_not_gh() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("probe-index");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut project = fixture_project();
        project.name = format!("probe-index-{}", std::process::id());
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();

        let now = chrono::Utc::now();
        let task = shelbi_core::Issue {
            id: "t-rev".into(),
            title: "t-rev".into(),
            column: shelbi_core::Column::review(),
            priority: 0,
            assigned_to: None,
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
        };
        let mut idx = shelbi_state::BoardIndex::fresh(vec![shelbi_state::IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index(&project.name, &idx).unwrap();

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rec = std::sync::Arc::clone(&calls);
        shelbi_state::set_test_gh_runner(move |_args: &[&str]| {
            rec.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(String::new())
        });

        for _ in 0..20 {
            assert!(load_task_for_probe(&project, "t-rev").is_some());
            let _ = review_workflow_has_health_check(&project, "t-rev");
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "an indexed review task is probed with no gh call"
        );

        // An id the open index doesn't carry still takes the live read.
        let _ = load_task_for_probe(&project, "t-not-indexed");
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "an id missing from the index falls back to a live get"
        );

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn fixture_project() -> Project {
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
            name: "myapp".into(),
            label: None,
            display_name: None,
            repo: "git@example:repo.git".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![
                Machine {
                    name: "hub".into(),
                    kind: MachineKind::Local,
                    work_dir: "/tmp/myapp".into(),
                    host: None,
                    tags: Vec::new(),
                    forward: None,
                },
                Machine {
                    name: "m2".into(),
                    kind: MachineKind::Ssh,
                    work_dir: "/work/myapp".into(),
                    host: Some("m2.local".into()),
                    tags: Vec::new(),
                    forward: None,
                },
            ],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![
                WorkspaceSpec {
                    name: "alice".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
                WorkspaceSpec {
                    name: "bob".into(),
                    machine: "m2".into(),
                    tags: Vec::new(),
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

    /// Write an `agent.yaml` under `<SHELBI_HOME>/projects/<project>/agents/<name>/`.
    fn write_agent_manifest(home: &Path, project: &str, agent: &str, yaml: &str) {
        let dir = home.join(format!("projects/{project}/agents/{agent}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.yaml"), yaml).unwrap();
    }

    /// End-to-end resolution through `resolve_workspace_launch`: a Claude agent
    /// manifest declaring a model + effort, resolved against a project that
    /// carries a top-level `runners.claude` fleet entry, reaches the launched
    /// command as `--model` / `--effort` flags via the adapter. The `read-only`
    /// request clamps to the project's `auto` ceiling (→ claude `plan`).
    #[test]
    fn resolve_workspace_launch_injects_model_effort_and_clamps_perms() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("resolve-launch-claude");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        write_agent_manifest(
            &home,
            "myapp",
            "review",
            "name: review\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-opus-4-8\n    reasoning_effort: high\npermissions_mode: read-only\n",
        );

        // Project ships a top-level claude fleet entry (the concrete launcher).
        let mut project = fixture_project();
        project.runners.insert(
            shelbi_core::RunnerKind::Claude,
            shelbi_core::ProjectRunnerConfig {
                spec: AgentRunnerSpec {
                    command: "claude".into(),
                    flags: vec![],
                    prompt_injection: None,
                    dialog_signatures: vec![],
                    integration: None,
                },
                model: None,
                reasoning_effort: None,
            },
        );

        let resolved =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("review"), None).unwrap();
        assert_eq!(resolved.runner.command, "claude");
        assert_eq!(
            resolved.runner.flags,
            vec!["--model", "claude-opus-4-8", "--effort", "high"]
        );
        // `read-only` request ≤ `auto` ceiling → honored, mapped to claude
        // `default` (its no-edit intent is enforced by a deny block, not plan).
        assert_eq!(resolved.permission_mode.as_deref(), Some("default"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Two agents in the same project resolve to different (runner, model)
    /// pairs — the milestone's differentiation acceptance. `review` runs Claude
    /// on Opus; `developer` runs Codex on gpt-5 (with its own effort), because
    /// the project pins developer onto the codex kind.
    #[test]
    fn resolve_workspace_launch_differentiates_two_agents() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("resolve-launch-two");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        write_agent_manifest(
            &home,
            "myapp",
            "review",
            "name: review\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-opus-4-8\n",
        );
        write_agent_manifest(
            &home,
            "myapp",
            "developer",
            "name: developer\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-sonnet-5\n  codex:\n    model: gpt-5\n    reasoning_effort: high\n",
        );

        let mut project = fixture_project();
        // Fleet: both kinds available as concrete launchers.
        for (kind, cmd) in [
            (shelbi_core::RunnerKind::Claude, "claude"),
            (shelbi_core::RunnerKind::Codex, "codex"),
        ] {
            project.runners.insert(
                kind,
                shelbi_core::ProjectRunnerConfig {
                    spec: AgentRunnerSpec {
                        command: cmd.into(),
                        flags: vec![],
                        prompt_injection: None,
                        dialog_signatures: vec![],
                        integration: None,
                    },
                    model: None,
                    reasoning_effort: None,
                },
            );
        }
        // Project pins developer onto codex (authoritative over the manifest's
        // claude preference); review keeps its manifest's claude default.
        project.agents.insert(
            "developer".into(),
            shelbi_core::ProjectAgentConfig {
                runner: Some(shelbi_core::RunnerKind::Codex),
            },
        );

        let review =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("review"), None).unwrap();
        let developer =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("developer"), None).unwrap();

        assert_eq!(review.runner.command, "claude");
        assert_eq!(review.runner.flags, vec!["--model", "claude-opus-4-8"]);

        assert_eq!(developer.runner.command, "codex");
        assert_eq!(
            developer.runner.flags,
            vec!["--model", "gpt-5", "-c", "model_reasoning_effort=\"high\""]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end: a per-task `launch:` override sits at the top of both chains.
    /// The project pins `review` onto codex/gpt-5 and the manifest recommends
    /// claude, but a task override forcing claude + opus + high effort wins all
    /// the way through to the launched `--model`/`--effort` flags — while a
    /// `None` override on the same setup resolves to the project's codex pin
    /// unchanged (the override tier is purely additive when absent).
    #[test]
    fn resolve_workspace_launch_task_override_wins_top_of_chain() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("resolve-launch-task-override");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        write_agent_manifest(
            &home,
            "myapp",
            "review",
            "name: review\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-sonnet-5\n",
        );

        let mut project = fixture_project();
        // Fleet: both kinds available as concrete launchers.
        for (kind, cmd) in [
            (shelbi_core::RunnerKind::Claude, "claude"),
            (shelbi_core::RunnerKind::Codex, "codex"),
        ] {
            project.runners.insert(
                kind,
                shelbi_core::ProjectRunnerConfig {
                    spec: AgentRunnerSpec {
                        command: cmd.into(),
                        flags: vec![],
                        prompt_injection: None,
                        dialog_signatures: vec![],
                        integration: None,
                    },
                    model: Some(if kind == shelbi_core::RunnerKind::Codex {
                        "gpt-5".into()
                    } else {
                        "claude-sonnet-5".into()
                    }),
                    reasoning_effort: None,
                },
            );
        }
        // Project pins review onto codex.
        project.agents.insert(
            "review".into(),
            shelbi_core::ProjectAgentConfig {
                runner: Some(shelbi_core::RunnerKind::Codex),
            },
        );

        // No override → the project's codex pin resolves (baseline behavior).
        let plain =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("review"), None).unwrap();
        assert_eq!(plain.runner.command, "codex");

        // Issue override forces claude + opus + high effort — top of the chain.
        let over = shelbi_core::IssueLaunchConfig {
            runner: Some(shelbi_core::RunnerKind::Claude),
            model: Some("claude-opus-4-8".into()),
            effort: Some(shelbi_core::ReasoningEffort::High),
            permission_mode: None,
        };
        let resolved =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("review"), Some(&over))
                .unwrap();
        assert_eq!(resolved.runner.command, "claude");
        assert_eq!(
            resolved.runner.flags,
            vec!["--model", "claude-opus-4-8", "--effort", "high"]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// No manifest, no project override → pure back-compat: the concrete
    /// launcher comes from the legacy `agent_runners` bridge
    /// ([`shelbi_core::Project::runner_for_kind`]) for the built-in Claude
    /// default kind, and the project-wide permission mode applies untouched.
    #[test]
    fn resolve_workspace_launch_falls_back_to_legacy_agent_runner() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("resolve-launch-fallback");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let project = fixture_project();
        // Agent name with no agent.yaml on disk and no project override.
        let resolved =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("developer"), None).unwrap();
        assert_eq!(resolved.runner.command, "claude");
        assert!(resolved.runner.flags.is_empty());
        assert_eq!(resolved.permission_mode.as_deref(), Some("auto"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end model-in-flags back-compat (the milestone's acceptance): a
    /// project whose only runner declaration is a legacy `agent_runners` entry
    /// that bakes `--model` into `flags` keeps working, and a resolved manifest
    /// model takes precedence over the baked one via the adapter.
    #[test]
    fn resolve_workspace_launch_model_in_flags_back_compat() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("resolve-launch-legacy-flags");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Legacy shape: no top-level `runners:` fleet; the model is baked into
        // the `agent_runners.claude` flags the old way.
        let mut project = fixture_project();
        project
            .agent_runners
            .get_mut("claude")
            .unwrap()
            .flags = vec!["--model".into(), "legacy-baked-model".into()];

        // No manifest, no override → the baked `--model` flags pass through
        // unchanged. A project still on model-in-flags keeps working.
        let plain =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("developer"), None).unwrap();
        assert_eq!(plain.runner.command, "claude");
        assert_eq!(plain.runner.flags, vec!["--model", "legacy-baked-model"]);

        // A manifest that resolves a model wins: the stale baked pair is
        // stripped and the resolved model is what reaches the launch line.
        write_agent_manifest(
            &home,
            "myapp",
            "review",
            "name: review\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-opus-4-8\n",
        );
        let resolved =
            resolve_workspace_launch(&project, &project.workspaces[0], Some("review"), None).unwrap();
        assert_eq!(resolved.runner.command, "claude");
        assert_eq!(
            resolved.runner.flags,
            vec!["--model", "claude-opus-4-8"],
            "resolved manifest model must take precedence over the baked --model"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn local_workspace_lives_in_project_session_window() {
        let p = fixture_project();
        let addr = workspace_target(&p, &p.workspaces[0]).unwrap();
        assert_eq!(addr.session_name(), "shelbi-myapp");
        assert_eq!(addr.slot_role(), Some("alice"));
    }

    #[test]
    fn remote_workspace_gets_its_own_session() {
        let p = fixture_project();
        let addr = workspace_target(&p, &p.workspaces[1]).unwrap();
        assert_eq!(addr.session_name(), "shelbi-w-bob");
        assert_eq!(addr.slot_role(), Some("agent"));
    }

    // The `slot_window_ids_from_list` parser and its three cases moved to
    // `crate::session_backend` (as `parse_slot_list` + `slot_ids_named`)
    // when enumerate moved behind the `SessionBackend` seam; the assertions are
    // unchanged there.

    #[test]
    fn worktree_path_under_machine_workdir() {
        let p = fixture_project();
        let wt = workspace_worktree(&p.machines[0], &p.workspaces[0]);
        assert_eq!(wt, PathBuf::from("/tmp/myapp/.shelbi/wt/alice"));
    }

    #[test]
    fn prompt_includes_task_id_branch_and_ready_marker_instruction() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(prompt.contains("Fix the Safari SSO bug."));
        assert!(prompt.contains("fix-login"));
        assert!(prompt.contains("shelbi/fix-login"));
        // Hands off via the file marker, not the old pane-title / CLI path.
        assert!(prompt.contains(".shelbi/shelbi-ready"));
        assert!(prompt.contains("printf"));
        assert!(!prompt.contains("shelbi task move"));
        assert!(prompt.contains("\n---\n"));
        // A hook-capable runner (claude) gets no polling instructions.
        assert!(!prompt.contains(".shelbi/messages/"));
        assert!(!prompt.contains("message-ack"));
    }

    #[test]
    fn prompt_falls_back_to_task_id_heading_when_body_empty() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "   ",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(prompt.contains("# Task fix-login"));
        assert!(prompt.contains(".shelbi/shelbi-ready"));
    }

    #[test]
    fn a_no_branch_worker_is_asked_for_the_marker_and_no_rebase() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "write-plan",
            "shelbi/write-plan",
            "Write the plan.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::NoBranch { declared: false, tracked: false },
        );
        assert!(prompt.contains("Write the plan."));
        assert!(prompt.contains("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready"));
        assert!(prompt.contains("needs no commits"));
        assert!(!prompt.contains("git rebase"), "{prompt}");
    }

    #[test]
    fn a_result_worker_is_asked_for_a_result_and_told_who_reads_it() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = |declared, tracked| {
            compose_prompt(
                "deploy",
                "shelbi/deploy",
                "Deploy it.",
                &marker,
                "main",
                "myapp",
                false,
                &HandoffPlan::NoBranch { declared, tracked },
            )
        };
        let declared = prompt(true, true);
        assert!(declared.contains("`/work/myapp/.shelbi/wt/alice/.shelbi/result.md`"), "{declared}");
        assert!(declared.contains("outcome: succeeded   # succeeded | failed | partial"), "{declared}");
        assert!(declared.contains("don't commit"), "{declared}");
        assert!(declared.contains("is refused (nothing is deleted)"), "{declared}");
        assert!(declared.contains("everyone who can see the issue"), "{declared}");
        // The result comes before the marker.
        assert!(declared.find("result.md").unwrap() < declared.find("shelbi-ready").unwrap());

        let local = prompt(false, false);
        assert!(local.contains("result.md"), "{local}");
        assert!(local.contains("it is still pushed at handoff"), "{local}");
        assert!(local.contains("stays on this Shelbi hub"), "{local}");
        assert!(!local.contains("everyone who can see"), "{local}");
        assert!(!local.contains("git rebase"), "{local}");
    }

    #[test]
    fn a_worker_path_keeps_the_separator_it_was_written_with() {
        let unix = "/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready";
        assert_eq!(
            sibling_on_worker(unix, "result.md").as_deref(),
            Some("/work/myapp/.shelbi/wt/alice/.shelbi/result.md")
        );
        let windows = r"C:\work\myapp\.shelbi\wt\alice\.shelbi\shelbi-ready";
        assert_eq!(
            sibling_on_worker(windows, "result.md").as_deref(),
            Some(r"C:\work\myapp\.shelbi\wt\alice\.shelbi\result.md")
        );
        assert_eq!(sibling_on_worker("shelbi-ready", "result.md"), None);
    }

    #[test]
    fn classify_handoff_gives_only_a_no_branch_workflow_the_no_branch_plan() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("no-branch-plan");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let project = fixture_project();
        let wf_dir = shelbi_state::workflows_dir("myapp").unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        shelbi_state::save_project_statuses("myapp", &shelbi_core::default_project_statuses())
            .unwrap();
        shelbi_state::materialize_default_agents("myapp").unwrap();
        for (name, head, edge) in [
            ("plan", "", "{ from: in-progress, to: review }"),
            ("app", "", "{ from: in-progress, to: review, actions: [push_branch, open_pr] }"),
            ("said-result", "produces: result\n", "{ from: in-progress, to: review }"),
            ("said-changes", "produces: changes\n", "{ from: in-progress, to: review }"),
        ] {
            std::fs::write(
                wf_dir.join(format!("{name}.yaml")),
                format!(
                    "name: {name}\n{head}statuses:\n  \
                     - {{ id: in-progress, owner: agent, agent: developer }}\n  \
                     - {{ id: review,      owner: user }}\n\
                     transitions:\n  - {edge}\n"
                ),
            )
            .unwrap();
            let task = shelbi_core::Issue {
                id: name.into(),
                title: name.into(),
                column: shelbi_core::Column::in_progress(),
                priority: 0,
                assigned_to: Some("alice".into()),
                workflow: Some(name.into()),
                branch: Some(format!("shelbi/{name}")),
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                params: BTreeMap::new(),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            };
            shelbi_state::save_task("myapp", &task, "").unwrap();
        }

        let alice = project.workspace("alice").unwrap();
        let plan = classify_handoff(&project, alice, "plan");
        let app = classify_handoff(&project, alice, "app");
        let said_result = classify_handoff(&project, alice, "said-result");
        let said_changes = classify_handoff(&project, alice, "said-changes");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(plan, HandoffPlan::NoBranch { declared: false, tracked: false });
        assert_eq!(app, HandoffPlan::Developer);
        assert_eq!(said_result, HandoffPlan::NoBranch { declared: true, tracked: false });
        assert_eq!(said_changes, HandoffPlan::Developer, "the key overrides the transitions");
    }

    #[test]
    fn polling_runner_prompt_includes_message_log_instructions() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            true,
            &HandoffPlan::Developer,
        );
        // Still hands off the same way, and still rebases first.
        assert!(prompt.contains(".shelbi/shelbi-ready"));
        assert!(prompt.contains("git rebase origin/main"));
        // Concrete poll cadence + the per-task log/cursor paths.
        assert!(prompt.contains("After every shell command"));
        assert!(prompt.contains(".shelbi/messages/fix-login.log"));
        assert!(prompt.contains(".shelbi/messages/fix-login.cursor"));
        // Cursor advances past the last-read line (the +1 that avoids a
        // re-delivery off-by-one).
        assert!(prompt.contains("wc -l < .shelbi/messages/fix-login.log"));
        // The `wc` count is fronted by an `[ -f ]` test: `wc -l < missing`
        // fails at the shell's stdin redirect before `2>/dev/null` applies,
        // so a bare redirect would print a `No such file` diagnostic every
        // poll until the hub's first write.
        assert!(prompt.contains(
            "$([ -f .shelbi/messages/fix-login.log ] && wc -l < .shelbi/messages/fix-login.log || echo 0)"
        ));
        assert!(prompt.contains(") + 1)) > .shelbi/messages/fix-login.cursor"));
        assert!(prompt.contains("tail -n +\"$CURSOR\" .shelbi/messages/fix-login.log"));
        // Ack carries the project + task id and goes to the hub socket.
        assert!(prompt.contains("\"verb\":\"message-ack\""));
        assert!(prompt.contains("\"project\":\"myapp\""));
        assert!(prompt.contains("\"task_id\":\"fix-login\""));
        assert!(prompt.contains("nc -U \"$SHELBI_HUB_SOCK\""));
    }

    #[test]
    fn prompt_instructs_workspace_to_rebase_onto_default_branch_before_marker() {
        // The whole point of this rebase step is to keep the review's base
        // fresh — otherwise tests fail against a stale `default_branch` and
        // the diff_size includes commits that are already on main. Pin the
        // ordering (rebase → marker) and the exact command so a future
        // prompt rewording can't quietly drop the rebase or invert the
        // sequence.
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(
            prompt.contains("git fetch origin main && git rebase origin/main"),
            "missing rebase command in prompt: {prompt}"
        );
        let rebase_at = prompt
            .find("git rebase origin/main")
            .expect("rebase command must appear in prompt");
        let marker_at = prompt
            .find("printf '%s\\n'")
            .expect("marker printf must appear in prompt");
        assert!(
            rebase_at < marker_at,
            "rebase must be instructed BEFORE the marker write; prompt: {prompt}"
        );
    }

    #[test]
    fn review_prompt_omits_the_developer_rebase_and_ready_marker_handoff() {
        // A review dispatch (`include_handoff = false`) serves the branch for
        // inspection; it must NOT carry the developer's rebase + ready-marker
        // handoff. Handing a review slot the marker instructions on an
        // already-handed-off task is the churn loop: the agent re-writes the
        // marker, bouncing the card back to review and re-triggering the
        // stranded-review-slot resume. The task body still rides along (it's
        // what's being reviewed).
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/review-1/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            true, // polls: keep the message-delivery contract for the reviewer
            &HandoffPlan::Serve, // review slots never produce a handoff marker
        );
        assert!(
            prompt.contains("Fix the Safari SSO bug."),
            "review prompt must keep the task body: {prompt}"
        );
        assert!(
            !prompt.contains("shelbi-ready"),
            "review prompt must not mention the ready marker: {prompt}"
        );
        assert!(
            !prompt.contains("git rebase"),
            "review prompt must not instruct a rebase: {prompt}"
        );
        assert!(
            !prompt.contains("printf '%s\\n'"),
            "review prompt must not instruct a marker write: {prompt}"
        );
        // The reviewer still pulls orchestrator messages.
        assert!(
            prompt.contains(".shelbi/messages/fix-login.log"),
            "review prompt should keep the message-polling contract: {prompt}"
        );
    }

    #[test]
    fn gate_prompt_reviews_and_records_a_verdict_without_developer_wording() {
        // A custom agent-owned active gate (e.g. `adversarial-review`) reviews
        // the finished branch and records a pass/reject verdict via the
        // transition marker. It must NOT be handed the developer's rebase +
        // ready-marker handoff — that is exactly what made a gate agent resume
        // implementation work (#1311).
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/adv-1/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Gate {
                pass_id: "review".into(),
                pass_name: "Review".into(),
                reject_id: "in-progress".into(),
                reject_name: "In Progress".into(),
            },
        );
        // The task body (the change under review) still rides along.
        assert!(prompt.contains("Fix the Safari SSO bug."), "prompt: {prompt}");
        // Framed as a reviewer, never a developer.
        assert!(prompt.contains("review gate"), "prompt: {prompt}");
        assert!(
            !prompt.contains("developer") && !prompt.contains("developer-agent"),
            "gate prompt must not carry developer-role wording: {prompt}"
        );
        // No rebase and no developer ready-marker handoff.
        assert!(
            !prompt.contains("git rebase") && !prompt.contains("git fetch origin"),
            "gate must not be told to rebase: {prompt}"
        );
        assert!(
            !prompt.contains("shelbi-ready"),
            "gate must not write the developer ready marker: {prompt}"
        );
        // Both verdicts go through the transition marker (the ready marker's
        // `.shelbi/` sibling), targeting the derived pass/reject status ids.
        // Windows joins the marker's file name on with `\`.
        assert!(
            prompt.replace('\\', "/").contains("/work/myapp/.shelbi/wt/adv-1/.shelbi/shelbi-transition"),
            "gate must write the transition marker: {prompt}"
        );
        assert!(
            prompt.contains("printf '%s\\n%s\\n' fix-login review >"),
            "pass must transition to the handoff status id: {prompt}"
        );
        assert!(
            prompt.contains("printf '%s\\n%s\\n' fix-login in-progress >"),
            "reject must transition back to the active status id: {prompt}"
        );
    }

    #[test]
    fn consecutive_gate_prompts_pass_forward_and_reject_backward() {
        // End-to-end for the consecutive-gate topology: resolve each gate's
        // pass/reject targets from the declared workflow (the same helpers
        // `classify_handoff` calls), build the gate plan, and assert the
        // generated Pass/Reject transition commands the worker receives.
        //   in-progress -> adversarial-review -> review-app -> review
        let yaml = r#"
name: default
statuses:
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial }
  - { id: review-app,         name: ReviewApp,         category: active,  owner: agent, agent: review-app }
  - { id: review,             name: Review,            category: handoff, owner: user }
transitions:
  - { from: in-progress,        to: adversarial-review, actions: [] }
  - { from: adversarial-review, to: review-app,         actions: [push_branch, open_pr] }
  - { from: adversarial-review, to: in-progress,        actions: [] }
  - { from: review-app,         to: review,             actions: [] }
  - { from: review-app,         to: in-progress,        actions: [] }
"#;
        let wf = shelbi_core::Workflow::from_yaml_str(yaml).unwrap();
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/adv-1/.shelbi/shelbi-ready");

        // Build the gate plan exactly as `classify_handoff` does, from the
        // resolved statuses, for whichever gate the task is sitting in.
        let plan_for = |current: &str| {
            let pass = wf.gate_pass_status(current).expect("pass target");
            let reject = wf.gate_reject_status(current).expect("reject target");
            HandoffPlan::Gate {
                pass_id: pass.id.clone(),
                pass_name: pass.name.clone(),
                reject_id: reject.id.clone(),
                reject_name: reject.name.clone(),
            }
        };

        // First gate: Pass advances to the downstream `review-app` gate, Reject
        // bounces back to `in-progress` — NOT the old bug's Pass -> review /
        // Reject -> review-app.
        let adv = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &plan_for("adversarial-review"),
        );
        assert!(
            adv.contains("printf '%s\\n%s\\n' fix-login review-app >"),
            "adversarial-review Pass must advance to the downstream gate: {adv}"
        );
        assert!(
            adv.contains("printf '%s\\n%s\\n' fix-login in-progress >"),
            "adversarial-review Reject must bounce to the developer: {adv}"
        );
        assert!(
            !adv.contains("fix-login review >"),
            "adversarial-review must not pass straight to the human handoff: {adv}"
        );

        // Second gate: Pass advances to the human `review` handoff, Reject still
        // bounces to `in-progress`.
        let app = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &plan_for("review-app"),
        );
        assert!(
            app.contains("printf '%s\\n%s\\n' fix-login review >"),
            "review-app Pass must advance to the human handoff: {app}"
        );
        assert!(
            app.contains("printf '%s\\n%s\\n' fix-login in-progress >"),
            "review-app Reject must bounce to the developer: {app}"
        );
    }

    #[test]
    fn gate_launch_inlines_agent_charter_ahead_of_role_neutral_gate_wording() {
        // Acceptance criteria for #1315 (and #1311): a gate launch inlines the
        // SELECTED agent's charter, marked authoritative, ahead of the generated
        // gate context. The gate context itself delegates the inspection scope
        // and completion bar to that charter — carrying only runner-neutral
        // safety language and the dynamic pass/reject transitions, with no
        // developer-role wording. Exercise the full prompt a worker would
        // receive: composed agent instructions + the gate body (`compose_prompt`).
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/adv-1/.shelbi/shelbi-ready");
        let body = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Gate {
                pass_id: "review".into(),
                pass_name: "Review".into(),
                reject_id: "in-progress".into(),
                reject_name: "In Progress".into(),
            },
        );
        // The custom gate agent's charter defines a specialized validation that
        // a generic source review would skip — it must reach the worker inline.
        let charter = "# adversarial-review\nRun the external prerequisite \
                       validation before passing.\n";
        let full = render_startup_prompt(Some(charter), Some("adversarial-review"), &body);
        // The charter is inlined, named for the gate agent, and marked
        // authoritative — never a "developer-agent" label.
        assert!(
            full.contains("`adversarial-review` agent"),
            "startup prompt must name the gate agent: {full}"
        );
        assert!(
            full.contains("Run the external prerequisite validation"),
            "the gate agent's charter must be inlined: {full}"
        );
        assert!(
            full.contains("authoritative"),
            "the inlined charter must be marked authoritative: {full}"
        );
        assert!(
            !full.contains("developer-agent") && !full.contains("developer"),
            "no developer-role wording anywhere in a gate launch: {full}"
        );
        // The charter appears BEFORE the generated gate context.
        let charter_at = full.find("Run the external prerequisite validation").unwrap();
        let gate_at = full.find("running as a review gate").unwrap();
        assert!(
            charter_at < gate_at,
            "agent charter must precede the gate context: {full}"
        );
        // And no developer completion contract leaked through.
        assert!(
            !full.contains("git rebase") && !full.contains("shelbi-ready"),
            "no developer handoff in a gate launch: {full}"
        );
    }

    #[test]
    fn prompt_uses_projects_default_branch_for_rebase_target() {
        // Not every project's main branch is named `main` — verify the
        // command picks up `default_branch` rather than hard-coding it.
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "trunk",
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(
            prompt.contains("git fetch origin trunk && git rebase origin/trunk"),
            "rebase must target the project's default_branch: {prompt}"
        );
        assert!(
            !prompt.contains("origin/main"),
            "stale `main` reference leaked into prompt: {prompt}"
        );
    }

    #[test]
    fn handoff_base_follows_the_workflow_git_base_branch() {
        // The rebase step the dispatch hands the worker must name the task
        // workflow's resolved `git.base_branch`, not the repo default branch.
        // For a subtask whose base is `rewrite/rust-core` (main predates the
        // integration line), the worker must rebase onto origin/rewrite/rust-core
        // or it produces a wrong-base branch the merge guard rightly refuses.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("handoff-workflow-base");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // `load_task_workflow` reads these off SHELBI_HOME; once a workflow file
        // exists the loader also requires statuses.yaml.
        shelbi_state::materialize_default_agents("myapp").unwrap();
        shelbi_state::save_project_statuses("myapp", &shelbi_core::default_project_statuses())
            .unwrap();
        let wf_path = shelbi_state::workflow_path("myapp", "sub").unwrap();
        std::fs::create_dir_all(wf_path.parent().unwrap()).unwrap();
        std::fs::write(
            &wf_path,
            "name: sub\n\
             git:\n  \
               base_branch: rewrite/rust-core\n  \
               merge_strategy: squash\n\
             statuses:\n  \
               - { id: in-progress, owner: agent, agent: developer }\n  \
               - { id: done,        owner: user }\n\
             transitions:\n  \
               - { from: in-progress, to: done, actions: [merge] }\n",
        )
        .unwrap();

        let task = shelbi_core::Issue {
            id: "rust-ui-app-name".into(),
            title: "rust-ui-app-name".into(),
            column: shelbi_core::Column::in_progress(),
            priority: 0,
            assigned_to: None,
            workflow: Some("sub".into()),
            branch: Some("shelbi/rust-ui-app-name".into()),
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: BTreeMap::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        shelbi_state::save_task("myapp", &task, "").unwrap();

        let project = fixture_project();
        let base = resolve_handoff_base_branch(&project, "rust-ui-app-name");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(
            base, "rewrite/rust-core",
            "handoff base must follow the workflow git.base_branch, not the repo default"
        );

        // And the composed prompt threads it into the actual rebase command.
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "rust-ui-app-name",
            "shelbi/rust-ui-app-name",
            "Rename the app.",
            &marker,
            &base,
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(
            prompt.contains(
                "git fetch origin rewrite/rust-core && git rebase origin/rewrite/rust-core"
            ),
            "rebase step must target the workflow base: {prompt}"
        );
        assert!(
            !prompt.contains("origin/main"),
            "stale `main` reference leaked into prompt: {prompt}"
        );
    }

    #[test]
    fn handoff_base_falls_back_to_project_base_when_task_unresolvable() {
        // The handoff text is advisory: a task the resolver can't load (missing
        // file / no SHELBI_HOME state) must degrade to the project's effective
        // base branch rather than abort the dispatch. This is also the
        // default-workflow path — a `main`-based project keeps rebasing onto main.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("handoff-fallback");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let project = fixture_project(); // default_branch: main, no git.base_branch
        let base = resolve_handoff_base_branch(&project, "no-such-task");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(
            base,
            project.base_branch(),
            "an unresolvable task must fall back to the project base branch"
        );
        assert_eq!(base, "main", "fixture project base is `main`");
    }

    #[test]
    fn a_session_switched_without_a_handoff_is_told_to_look_at_its_files_first() {
        use shelbi_state::session_runner::WorkspaceHandoff;
        let branch = crate::branch::Checkout::Branch("shelbi/fix-login".into());
        let text = session_handoff_section(&WorkspaceHandoff::Missing, &branch, "origin/main");
        assert!(text.contains("## No handoff from your previous session"), "{text}");
        for command in ["`git status`", "`git diff`", "`git log origin/main..HEAD`"] {
            assert!(text.contains(command), "{command} in {text}");
        }
        let folder = session_handoff_section(&WorkspaceHandoff::Missing, &crate::branch::Checkout::NoGit, "main");
        assert!(folder.contains("No handoff") && !folder.contains("git"), "{folder}");
        let written = session_handoff_section(&WorkspaceHandoff::Written("Half done.\n".into()), &branch, "main");
        let file = shelbi_state::session_runner::ConversationFile { path: "/wt/p.md".into(), runner: RunnerKind::Codex };
        let saved = WorkspaceHandoff::Conversation(file);
        assert!(session_handoff_section(&saved, &branch, "main").contains("`/wt/p.md`"));
        assert!(written.contains("## Handoff from your previous session") && written.contains("Half done."), "{written}");
    }

    #[test]
    fn resume_prompt_carries_banner_body_and_handoff() {
        // The resume prompt must (a) announce a resume, (b) keep the task body,
        // and (c) keep the identical rebase + review-marker handoff so the
        // resume path can't drift from the dev-start path on the load-bearing
        // bits.
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_resume_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix the Safari SSO bug.",
            &marker,
            "main",
            "myapp",
            false,
            true,
            &HandoffPlan::Developer,
        );
        assert!(
            prompt.contains("Resumed."),
            "missing resume banner: {prompt}"
        );
        assert!(
            prompt.contains("Fix the Safari SSO bug."),
            "body dropped: {prompt}"
        );
        assert!(
            prompt.contains("git fetch origin main && git rebase origin/main"),
            "handoff rebase missing: {prompt}"
        );
        assert!(
            prompt.contains(".shelbi/shelbi-ready"),
            "marker missing: {prompt}"
        );
        // The banner is a preamble — it precedes the body + handoff.
        let banner_at = prompt.find("Resumed.").unwrap();
        let body_at = prompt.find("Fix the Safari SSO bug.").unwrap();
        assert!(
            banner_at < body_at,
            "banner must precede the body: {prompt}"
        );
    }

    #[test]
    fn resume_prompt_banner_wording_depends_on_conversation_resume() {
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        // conversation_resumed = true (claude --continue): point at the
        // conversation above.
        let resumed = compose_resume_prompt(
            "t", "shelbi/t", "body", &marker, "main", "myapp", false, true,
            &HandoffPlan::Developer,
        );
        assert!(
            resumed.contains("conversation above"),
            "claude-resume banner should reference the reloaded conversation: {resumed}"
        );
        // conversation_resumed = false (cold relaunch): point at the worktree.
        let cold = compose_resume_prompt(
            "t", "shelbi/t", "body", &marker, "main", "myapp", false, false,
            &HandoffPlan::Developer,
        );
        assert!(
            cold.contains("git log") && cold.contains("git status"),
            "cold-resume banner should tell the worker to inspect its worktree: {cold}"
        );
        assert!(
            !cold.contains("conversation above"),
            "cold resume has no prior conversation to reference: {cold}"
        );
    }

    #[test]
    fn resume_adds_continue_flag_only_for_claude() {
        // `shelbi task resume` builds the launch with resume=true. A claude
        // runner gains `--continue` so it reloads its prior conversation; a
        // non-claude runner has no such flag shelbi drives.
        let p = fixture_project();
        let claude = p.runner("claude").unwrap();
        let launch = workspace_launch_command(claude, p.workspace_permissions_mode.as_deref(), &SessionPlan::Legacy);
        assert!(
            launch.contains("--continue"),
            "claude resume must add --continue: {launch}"
        );

        let codex = AgentRunnerSpec {
            command: "codex".into(),
            flags: vec!["--print".into()],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let launch = workspace_launch_command(&codex, p.workspace_permissions_mode.as_deref(), &SessionPlan::Legacy);
        assert!(
            !launch.contains("--continue"),
            "non-claude runner must not get --continue: {launch}"
        );
        // Codex is a polling runner: no hook flags are injected. The installed
        // CLI rejects `-c core.hooksPath` under strict validation.
        assert!(
            !launch.contains("core.hooksPath") && !launch.contains("bypass-hook-trust"),
            "codex must not get any hook wiring flags: {launch}"
        );

        // A normal (non-resume) dispatch never adds --continue, even for claude.
        let launch = workspace_launch_command(claude, p.workspace_permissions_mode.as_deref(), &NEW);
        assert!(
            !launch.contains("--continue"),
            "non-resume must not add --continue: {launch}"
        );
    }

    /// A Claude worker's launch names its conversation, and a resume asks for
    /// that one back with the same flags. The restart note is pasted, so it isn't
    /// on the command line.
    #[test]
    fn a_claude_launch_names_its_conversation() {
        let claude = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let launch = |plan: SessionPlan| {
            workspace_launch_command_with_startup_prompt(&claude, Some("auto"), &plan, Some(WORKTREE_STARTUP_PROMPT_REL))
        };
        assert_eq!(
            launch(SessionPlan::Fresh { id: Some("7d2c".into()) }),
            "claude --permission-mode auto --session-id 7d2c \"$(cat .shelbi/startup-prompt.md)\"",
        );
        assert_eq!(
            launch(SessionPlan::Resume { id: "7d2c".into(), note: ResumeReason::Manual }),
            "claude --permission-mode auto --resume 7d2c",
        );
    }

    #[test]
    fn codex_launch_uses_initial_prompt_file_without_claude_flags() {
        let codex = AgentRunnerSpec {
            command: "codex".into(),
            flags: vec!["--model".into(), "gpt-5".into()],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let launch = workspace_launch_command_with_startup_prompt(
            &codex,
            Some("auto"),
            &SessionPlan::Legacy,
            Some(WORKTREE_STARTUP_PROMPT_REL),
        );
        assert_eq!(
            launch,
            format!("{} \"$(cat .shelbi/startup-prompt.md)\"", shelbi_agent::launch_command(&codex)),
        );
        assert!(
            !launch.contains("--permission-mode"),
            "codex must not receive claude permission flags: {launch}"
        );
        assert!(
            !launch.contains("--continue"),
            "codex must not receive claude resume flags: {launch}"
        );
        assert!(
            !launch.contains("--append-system-prompt"),
            "codex must not receive claude system-prompt flags: {launch}"
        );
    }

    #[test]
    fn claude_cold_launch_seeds_startup_prompt_without_appended_system_prompt() {
        // Task #1315: a worker's selected-agent instructions are inlined into
        // the startup prompt, so the launch no longer carries a duplicate
        // `--append-system-prompt` copy. The cold launch seeds only the startup
        // prompt file.
        let claude = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let launch = workspace_launch_command_with_startup_prompt(
            &claude,
            Some("auto"),
            &NEW,
            Some(WORKTREE_STARTUP_PROMPT_REL),
        );
        assert_eq!(
            launch,
            "claude --permission-mode auto \"$(cat .shelbi/startup-prompt.md)\"",
        );
        assert!(
            !launch.contains("--append-system-prompt"),
            "a worker launch must not carry a duplicate system-prompt copy: {launch}"
        );
    }

    #[test]
    fn claude_resume_uses_continue_without_launch_seed_prompt() {
        // On a claude resume the injection is Paste (no launch seed), and the
        // worker launch carries no `--append-system-prompt` — the composed
        // startup prompt is delivered by the paste path instead.
        let claude = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let launch = workspace_launch_command_with_startup_prompt(
            &claude,
            Some("auto"),
            &SessionPlan::Legacy,
            Some(WORKTREE_STARTUP_PROMPT_REL),
        );
        assert_eq!(launch, "claude --permission-mode auto --continue");
        assert!(
            !launch.contains("--append-system-prompt"),
            "a worker resume must not carry a duplicate system-prompt copy: {launch}"
        );
    }

    #[test]
    fn render_startup_prompt_inlines_authoritative_agent_instructions_first() {
        // Task #1315: every runner receives the selected agent's composed
        // instructions inlined at the top of the startup prompt, marked
        // authoritative, ahead of the generated task/workflow context — no
        // runner branch, no "read this file first" pointer.
        let rendered = render_startup_prompt(
            Some("# developer\nfix the bug\n"),
            Some("developer"),
            "Do the task.\n",
        );
        // Names the selected agent and frames the block as authoritative.
        assert!(
            rendered.contains("`developer` agent"),
            "startup prompt should name the selected agent: {rendered}"
        );
        assert!(
            rendered.contains("authoritative"),
            "the inlined instructions must be marked authoritative: {rendered}"
        );
        // The agent instructions appear BEFORE the generated task context.
        let instr_at = rendered
            .find("fix the bug")
            .expect("composed instructions must be inlined");
        let task_at = rendered
            .find("Do the task.")
            .expect("task context must follow");
        assert!(
            instr_at < task_at,
            "agent instructions must precede the task context: {rendered}"
        );
        // No leftover file pointer or hardcoded developer-agent label (#1311).
        assert!(
            !rendered.contains("Read `.claude/agent-instructions.md` first."),
            "instructions are inlined, not pointed at a file: {rendered}"
        );
        assert!(
            !rendered.contains("developer-agent"),
            "startup prompt must not hardcode the `developer-agent` label: {rendered}"
        );
        assert!(rendered.ends_with("Do the task.\n"));

        // With no agent selected the startup prompt is just the task context —
        // byte-identical to the historical no-agent path.
        let bare = render_startup_prompt(None, None, "Do the task.\n");
        assert_eq!(bare, "Do the task.\n");

        let tmp = agent_test_tmpdir("startup-prompt");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        deploy_startup_prompt(&Host::Local, &worktree, &rendered).unwrap();
        let dest = worktree.join(WORKTREE_STARTUP_PROMPT_REL);
        assert_eq!(std::fs::read_to_string(dest).unwrap(), rendered);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ready_marker_lives_under_gitignored_shelbi_dir() {
        let p = fixture_project();
        let marker = workspace_ready_marker(&p.machines[0], &p.workspaces[0]);
        assert_eq!(
            marker,
            PathBuf::from("/tmp/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready")
        );
    }

    #[test]
    fn a_marker_look_answers_for_what_it_looked_at_on_its_host_until_dropped() {
        let far = Host::Ssh { host: "far".into() };
        let looked = vec![PathBuf::from("/w/.shelbi/shelbi-ready"), PathBuf::from("/w/.claude/shelbi-ready")];
        let look = MarkerLook {
            host: far.clone(),
            looked: looked.clone(),
            present: [looked[1].clone()].into_iter().collect(),
        };
        assert!(look.says_absent(&far, &looked[0]));
        assert!(!look.says_absent(&far, &looked[1]), "one that's there is read");
        assert!(!look.says_absent(&far, Path::new("/w/.shelbi/shelbi-transition")), "and one it didn't look for");
        assert!(!look.says_absent(&Host::Ssh { host: "near".into() }, &looked[0]), "on its own host only");

        MARKER_LOOK.with(|l| *l.borrow_mut() = Some(look));
        // Missing on the far machine, without an ssh.
        assert!(read_ready_marker(&far, &looked[0]).unwrap().is_none());
        assert!(read_transition_marker(&far, &looked[0]).unwrap().is_none());
        drop(MarkerLookGuard(()));
        assert!(MARKER_LOOK.with(|l| l.borrow().is_none()), "the guard ends it");
        assert!(look_for_markers(&Host::Local, &looked).is_none(), "a local host reads off disk instead");
    }

    #[test]
    fn read_ready_marker_returns_valid_task_id_and_rejects_garbage() {
        // A local host reads the marker file off disk. A well-formed task id
        // round-trips (trimmed); an empty/absent marker is `None`; a body
        // that isn't a valid task id (torn write or hostile content) is an
        // `Err` so the poller leaves the marker in place instead of clearing
        // it on a parse failure.
        let dir = std::env::temp_dir().join(format!(
            "shelbi-review-marker-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("shelbi-ready");

        // Absent → None.
        assert!(read_ready_marker(&Host::Local, &marker).unwrap().is_none());

        // Valid id, with the trailing newline the worker writes → trimmed id.
        std::fs::write(&marker, "fix-state-runtime-hardening\n").unwrap();
        assert_eq!(
            read_ready_marker(&Host::Local, &marker).unwrap().as_deref(),
            Some("fix-state-runtime-hardening")
        );

        // Empty (or whitespace-only) → None, not an error.
        std::fs::write(&marker, "\n").unwrap();
        assert!(read_ready_marker(&Host::Local, &marker).unwrap().is_none());

        // A body carrying spaces (a torn write, or an injected value) is not
        // a valid task id → Err, so the caller doesn't clear it.
        std::fs::write(&marker, "fix login now").unwrap();
        assert!(read_ready_marker(&Host::Local, &marker).is_err());

        // A multi-line body (e.g. an OSC-injected second record) also fails
        // validation on the first line's stray content.
        std::fs::write(&marker, "evil id\nsecond line").unwrap();
        assert!(read_ready_marker(&Host::Local, &marker).is_err());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_review_loaded_marker_takes_leading_task_id_and_rejects_garbage() {
        // The review-loaded marker body is `<task-id> [url]`. A local review
        // slot reads it straight off disk: the leading token is the serving
        // task id (the URL, if any, is ignored here); absent/empty → None; a
        // leading token that isn't a valid task id → Err.
        let dir = std::env::temp_dir().join(format!(
            "shelbi-review-loaded-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("shelbi-review-loaded");

        // Absent → None.
        assert!(read_review_loaded_marker(&Host::Local, &marker)
            .unwrap()
            .is_none());

        // `<task-id> <url>` → the leading task id, URL dropped.
        std::fs::write(&marker, "fix-homepage-nav http://localhost:3000\n").unwrap();
        assert_eq!(
            read_review_loaded_marker(&Host::Local, &marker)
                .unwrap()
                .as_deref(),
            Some("fix-homepage-nav")
        );

        // Diff-only review: the id alone (no URL) still resolves.
        std::fs::write(&marker, "fix-homepage-nav\n").unwrap();
        assert_eq!(
            read_review_loaded_marker(&Host::Local, &marker)
                .unwrap()
                .as_deref(),
            Some("fix-homepage-nav")
        );

        // Empty / whitespace-only → None, not an error.
        std::fs::write(&marker, "   \n").unwrap();
        assert!(read_review_loaded_marker(&Host::Local, &marker)
            .unwrap()
            .is_none());

        // A leading token that isn't a valid task id (hostile / torn) → Err, so
        // the sidebar reads it as "not serving" rather than trusting it.
        std::fs::write(&marker, "../../etc http://x").unwrap();
        assert!(read_review_loaded_marker(&Host::Local, &marker).is_err());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_and_clear_review_loaded_marker_round_trip_locally() {
        // The poller-written marker must be byte-compatible with the agent's:
        // `<task-id>\n` (diff-only) or `<task-id> <url>\n`, and read back through
        // the same `read_review_loaded_marker` the sidebar uses.
        let dir = std::env::temp_dir().join(format!(
            "shelbi-write-review-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Marker lives under a `.shelbi` subdir that write_ must create.
        let marker = dir.join(".shelbi").join("shelbi-review-loaded");

        // With a URL.
        write_review_loaded_marker(
            &Host::Local,
            &marker,
            "fix-homepage-nav",
            Some("http://localhost:4310"),
        )
        .unwrap();
        assert_eq!(
            read_review_loaded_marker(&Host::Local, &marker)
                .unwrap()
                .as_deref(),
            Some("fix-homepage-nav")
        );
        let body = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(body, "fix-homepage-nav http://localhost:4310\n");
        // No leftover temp file from the atomic write.
        assert!(!marker.with_extension("tmp").exists());

        // Overwrite (slot reused) with a diff-only marker (no URL).
        write_review_loaded_marker(&Host::Local, &marker, "other-task", None).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "other-task\n");

        // Clear is idempotent.
        clear_review_loaded_marker(&Host::Local, &marker).unwrap();
        assert!(read_review_loaded_marker(&Host::Local, &marker)
            .unwrap()
            .is_none());
        clear_review_loaded_marker(&Host::Local, &marker).unwrap();

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn review_slot_serving_promotes_a_live_url_less_review() {
        // A review whose workflow declares no health-checkable server (no
        // `ready:` probe) has nothing to probe, so a live review-agent session
        // is itself the serving signal — it reads ✓ Ready for Review even with
        // no marker yet. This is the ContextStore-style review in the bug.
        assert!(
            review_slot_serving(false, false, true),
            "live + no health check + no marker → serving"
        );
        // Session not up yet (still starting) → not serving (shows Loading).
        assert!(
            !review_slot_serving(false, false, false),
            "no health check but session not live yet → loading"
        );
    }

    #[test]
    fn review_slot_serving_keeps_a_health_checked_review_loading_until_its_marker() {
        // A review that DOES declare a server with a `ready:` health check never
        // promotes on liveness alone: it keeps waiting for the server's health
        // check, which lands as the marker. So a live agent whose server isn't
        // up yet (no marker) still reads Loading.
        assert!(
            !review_slot_serving(false, true, true),
            "health-checked + live but no marker → still loading (server not up)"
        );
        // Once the probe passes the poller writes the marker — now serving.
        assert!(
            review_slot_serving(true, true, true),
            "marker present → serving regardless of health-check gating"
        );
    }

    #[test]
    fn workflow_declares_health_check_only_with_a_ready_probe() {
        let base = "\
name: wf
statuses:
  - { id: review, name: Review, category: handoff, owner: user }
";
        // A `review:` block with a `ready:` probe → there IS a server to poll.
        let with_probe = shelbi_core::Workflow::from_yaml_str(&format!(
            "{base}review:\n  serve: npm run dev -- -p $SLOT\n  ready: curl -sf http://localhost:$SLOT\n  url: http://localhost:$SLOT\n"
        ))
        .unwrap();
        assert!(workflow_declares_health_check(&with_probe));

        // A serve command with no `ready:` probe is not a health check — there
        // is nothing to poll, so a live agent is the serving signal.
        let serve_only = shelbi_core::Workflow::from_yaml_str(&format!(
            "{base}review:\n  serve: npm run dev -- -p $SLOT\n"
        ))
        .unwrap();
        assert!(!workflow_declares_health_check(&serve_only));

        // No `review:` block at all (a diff-only / URL-less review).
        let no_block = shelbi_core::Workflow::from_yaml_str(base).unwrap();
        assert!(!workflow_declares_health_check(&no_block));
    }

    #[test]
    fn review_slot_serving_honours_the_marker_for_every_review_shape() {
        // The durable marker is authoritative on its own: a diff-only review
        // whose agent wrote the marker reads serving even if we can't see a live
        // session this instant.
        assert!(review_slot_serving(true, false, false));
        assert!(review_slot_serving(true, true, false));
    }

    #[test]
    fn review_ready_probe_runs_in_the_worktree_with_slot_env() {
        // The probe runs `cd`-ed into the worktree with SLOT/PORT exported, so a
        // recipe probe that references them behaves like the agent's serve.
        let worktree = std::env::temp_dir().join(format!(
            "shelbi-review-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&worktree).unwrap();

        // A probe that exits 0 → serving.
        assert!(review_ready_probe_passes(
            &Host::Local,
            &worktree,
            None,
            4310,
            "t-1",
            "true"
        ));
        // A probe that exits non-zero → not serving.
        assert!(!review_ready_probe_passes(
            &Host::Local,
            &worktree,
            None,
            4310,
            "t-1",
            "false"
        ));
        // The probe sees SLOT/PORT and runs in the worktree: assert on a marker
        // file it writes there keyed off $PORT.
        assert!(review_ready_probe_passes(
            &Host::Local,
            &worktree,
            None,
            4310,
            "t-1",
            r#"test "$PORT" = 4310 && test "$SLOT" = 4310 && touch "port-$PORT.seen""#
        ));
        assert!(worktree.join("port-4310.seen").exists());

        std::fs::remove_dir_all(&worktree).ok();
    }

    #[test]
    fn workspace_review_loaded_marker_path_is_under_the_shelbi_dir() {
        let p = fixture_with_tagged_workspaces();
        let review = p.workspaces.iter().find(|w| w.name == "review-1").unwrap();
        assert_eq!(
            workspace_review_loaded_marker(&p.machines[0], review),
            PathBuf::from("/tmp/myapp/.shelbi/wt/review-1/.shelbi/shelbi-review-loaded")
        );
    }

    /// Build a project fixture with two `review`-tagged workspaces on `hub`
    /// (plus an untagged slot) so tag-routing paths have something to match.
    fn fixture_with_tagged_workspaces() -> Project {
        let mut p = fixture_project();
        p.workspaces = vec![
            WorkspaceSpec {
                name: "alpha".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            },
            WorkspaceSpec {
                name: "review-1".into(),
                machine: "hub".into(),
                tags: vec!["review".to_string()],
                slot: None,
            },
            WorkspaceSpec {
                name: "review-2".into(),
                machine: "hub".into(),
                tags: vec!["review".to_string()],
                slot: None,
            },
        ];
        p
    }

    #[test]
    fn transition_marker_lives_under_gitignored_shelbi_dir() {
        let p = fixture_with_tagged_workspaces();
        let r1 = p.workspaces.iter().find(|w| w.name == "review-1").unwrap();
        let marker = workspace_transition_marker(&p.machines[0], r1);
        assert_eq!(
            marker,
            PathBuf::from("/tmp/myapp/.shelbi/wt/review-1/.shelbi/shelbi-transition")
        );
    }

    #[test]
    fn all_sidecar_markers_live_under_the_shelbi_dir() {
        // The deferral / refusal / push-blocked sidecars share the ready
        // marker's `.shelbi/` home so none of them dirty the worktree.
        let p = fixture_project();
        let ws = &p.workspaces[0];
        let base = PathBuf::from("/tmp/myapp/.shelbi/wt/alice/.shelbi");
        assert_eq!(
            workspace_ready_deferred_marker(&p.machines[0], ws),
            base.join("shelbi-ready-deferred")
        );
        assert_eq!(
            workspace_transition_deferred_marker(&p.machines[0], ws),
            base.join("shelbi-transition-deferred")
        );
        assert_eq!(
            workspace_ready_refused_marker(&p.machines[0], ws),
            base.join("shelbi-ready-refused")
        );
        assert_eq!(
            workspace_push_blocked_marker(&p.machines[0], ws),
            base.join("shelbi-push-blocked")
        );
    }

    #[test]
    fn legacy_marker_builders_point_at_the_pre_move_claude_dir() {
        // The transition fallback reads (and dispatch clears) the pre-move
        // `.claude/` location for workers dispatched before the markers moved.
        let p = fixture_project();
        let ws = &p.workspaces[0];
        assert_eq!(
            legacy_workspace_ready_marker(&p.machines[0], ws),
            PathBuf::from("/tmp/myapp/.shelbi/wt/alice/.claude/shelbi-ready")
        );
        assert_eq!(
            legacy_workspace_transition_marker(&p.machines[0], ws),
            PathBuf::from("/tmp/myapp/.shelbi/wt/alice/.claude/shelbi-transition")
        );
    }

    #[test]
    fn read_transition_marker_parses_task_and_target_and_rejects_garbage() {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-transition-marker-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("shelbi-transition");

        // Absent → None.
        assert!(read_transition_marker(&Host::Local, &marker)
            .unwrap()
            .is_none());

        // Two lines (task id + target status), with the trailing newline the
        // worker writes → both trimmed and returned.
        std::fs::write(&marker, "fix-login\nin-progress\n").unwrap();
        assert_eq!(
            read_transition_marker(&Host::Local, &marker).unwrap(),
            Some(TransitionRequest {
                task_id: "fix-login".into(),
                target: "in-progress".into(),
            })
        );

        // A verb target (`reject`) is a valid token here — resolution against
        // the workflow happens poll-side, not in the reader.
        std::fs::write(&marker, "fix-login\nreject\n").unwrap();
        assert_eq!(
            read_transition_marker(&Host::Local, &marker).unwrap(),
            Some(TransitionRequest {
                task_id: "fix-login".into(),
                target: "reject".into(),
            })
        );

        // Blank lines between / around the two records are skipped.
        std::fs::write(&marker, "\nfix-login\n\nin-progress\n\n").unwrap();
        assert_eq!(
            read_transition_marker(&Host::Local, &marker).unwrap(),
            Some(TransitionRequest {
                task_id: "fix-login".into(),
                target: "in-progress".into(),
            })
        );

        // Empty (or whitespace-only) → None, not an error.
        std::fs::write(&marker, "\n").unwrap();
        assert!(read_transition_marker(&Host::Local, &marker)
            .unwrap()
            .is_none());

        // A hostile / torn task id (spaces) fails validation → Err, so the
        // poller leaves the marker in place instead of clearing on a parse fail.
        std::fs::write(&marker, "fix login now\nin-progress\n").unwrap();
        assert!(read_transition_marker(&Host::Local, &marker).is_err());

        // A missing target line → Err (an incomplete request, left in place).
        std::fs::write(&marker, "fix-login\n").unwrap();
        assert!(read_transition_marker(&Host::Local, &marker).is_err());

        // A target with shell-ish / path-ish junk fails the token shape check.
        std::fs::write(&marker, "fix-login\n../etc/passwd\n").unwrap();
        assert!(read_transition_marker(&Host::Local, &marker).is_err());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prompt_writes_marker_atomically_via_tmp_and_mv() {
        // The worker must write the marker to a sibling temp file and `mv`
        // it into place — a rename within one directory is atomic, so the
        // poller never `cat`s a half-written body (which would fail
        // `validate_task_id` and stall the handoff).
        let marker = PathBuf::from("/work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready");
        let prompt = compose_prompt(
            "fix-login",
            "shelbi/fix-login",
            "Fix it.",
            &marker,
            "main",
            "myapp",
            false,
            &HandoffPlan::Developer,
        );
        assert!(
            prompt.contains(
                "printf '%s\\n' fix-login > \
                 /work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready.tmp && \
                 mv /work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready.tmp \
                 /work/myapp/.shelbi/wt/alice/.shelbi/shelbi-ready"
            ),
            "marker write is not atomic (tmp + mv): {prompt}"
        );
        // The `.shelbi/` scratch dir is created lazily, so the write `mkdir -p`s
        // the marker's parent first (it is not guaranteed to exist on a fresh
        // dev dispatch, unlike the old `.claude/` deploy footprint).
        assert!(
            prompt.contains("mkdir -p /work/myapp/.shelbi/wt/alice/.shelbi && printf"),
            "marker write must mkdir -p its .shelbi/ parent first: {prompt}"
        );
    }

    fn wiring_tmp_worktree(tag: &str) -> std::path::PathBuf {
        let tmp = std::env::temp_dir().join(format!(
            "shelbi-wire-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wt = tmp.join("wt");
        std::fs::create_dir_all(wt.join(".claude")).unwrap();
        wt
    }

    /// A minimal Shelbi hook block — the marker is the exclusive
    /// `.shelbi/hooks/` command substring, not byte-for-byte template identity.
    const TEST_SHELBI_BLOCK: &str = r#"{
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": ".shelbi/hooks/session-start.sh" } ] }
    ]
  }
}
"#;

    /// The shipped block anchors each hook path with `$CLAUDE_PROJECT_DIR/` so
    /// it resolves from any CWD. The marker then sits mid-string, not at the
    /// head — the classifiers must match it with `contains`, not `starts_with`.
    const TEST_SHELBI_BLOCK_ANCHORED: &str = r#"{
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh" } ] }
    ]
  }
}
"#;

    #[test]
    fn is_shelbi_only_settings_recognizes_own_block() {
        let v: serde_json::Value = serde_json::from_str(TEST_SHELBI_BLOCK).unwrap();
        assert!(is_shelbi_only_settings(&v));
        assert!(settings_contain_shelbi_hooks(&v));
    }

    #[test]
    fn anchor_shelbi_hook_paths_migrates_relative_and_is_idempotent() {
        // Relative Shelbi hook path → anchored.
        let relative = r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":".shelbi/hooks/pane-working.sh"}]}]}}"#;
        let anchored = anchor_shelbi_hook_paths(relative);
        assert!(anchored.contains("\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh\""));
        assert!(
            !anchored.contains("\".shelbi/hooks/"),
            "no relative Shelbi command should survive: {anchored}"
        );
        // Idempotent: a second pass never double-prefixes.
        assert_eq!(anchor_shelbi_hook_paths(&anchored), anchored);
        // A user-authored hook outside Shelbi's namespace is untouched.
        let user = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"./my-hook.sh"}]}]}}"#;
        assert_eq!(anchor_shelbi_hook_paths(user), user);
    }

    /// The shipped block wraps each anchored path in shell double-quotes
    /// (literal `\"` inside the JSON string) so a worktree path with a space
    /// survives `/bin/sh` word-splitting. The `.shelbi/hooks/` marker still
    /// sits mid-string, so the classifiers must keep recognizing it.
    const TEST_SHELBI_BLOCK_QUOTED: &str = r#"{
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh\"" } ] }
    ]
  }
}
"#;

    #[test]
    fn quote_shelbi_hook_commands_wraps_and_is_idempotent() {
        // Anchored-but-unquoted Shelbi command → shell-double-quoted.
        let anchored = r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh"}]}]}}"#;
        let quoted = quote_shelbi_hook_commands(anchored);
        assert!(
            quoted.contains(
                r#""command":"\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh\"""#
            ),
            "command must be wrapped in literal shell double-quotes: {quoted}"
        );
        // The result is still valid JSON, and the parsed command carries the
        // literal shell quotes (what `/bin/sh` needs to keep a spaced path whole).
        let v: serde_json::Value = serde_json::from_str(&quoted).unwrap();
        assert_eq!(
            v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh\"",
        );
        // Idempotent: a second pass never double-wraps.
        assert_eq!(quote_shelbi_hook_commands(&quoted), quoted);

        // Composes with anchoring: a legacy *relative* command is anchored then
        // quoted, matching the full deploy-time pipeline.
        let relative = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":".shelbi/hooks/stop.sh"}]}]}}"#;
        let healed = quote_shelbi_hook_commands(&anchor_shelbi_hook_paths(relative));
        assert!(
            healed.contains(r#""\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\"""#),
            "relative command must end up anchored and quoted: {healed}"
        );
        let _: serde_json::Value = serde_json::from_str(&healed).unwrap();

        // A user-authored hook outside Shelbi's namespace is untouched.
        let user = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"$CLAUDE_PROJECT_DIR/my-hook.sh"}]}]}}"#;
        assert_eq!(quote_shelbi_hook_commands(user), user);
    }

    #[test]
    fn classifiers_recognize_shell_quoted_command_form() {
        // Regression: the shipped command now wraps the anchored path in shell
        // double-quotes. Both classifiers must still recognize the block as
        // Shelbi-owned via the `.shelbi/hooks/` marker, or a relaunch would
        // fail case-2 refresh and re-merge, duplicating the block.
        let v: serde_json::Value =
            serde_json::from_str(TEST_SHELBI_BLOCK_QUOTED).unwrap();
        assert!(is_shelbi_only_settings(&v));
        assert!(settings_contain_shelbi_hooks(&v));
    }

    #[test]
    fn classifiers_recognize_cwd_anchored_command_form() {
        // Regression: the shipped command is now
        // `$CLAUDE_PROJECT_DIR/.shelbi/hooks/…`, where the Shelbi marker is not a
        // prefix. Both classifiers must still recognize it as Shelbi-owned, or a
        // relaunch would fail to refresh (case 2) and instead re-merge the block,
        // duplicating it.
        let v: serde_json::Value =
            serde_json::from_str(TEST_SHELBI_BLOCK_ANCHORED).unwrap();
        assert!(is_shelbi_only_settings(&v));
        assert!(settings_contain_shelbi_hooks(&v));
    }

    #[test]
    fn wire_settings_local_migrates_relative_hooks_to_anchored_form() {
        // A worktree deployed by an older shelbi has a Shelbi-only
        // settings.local.json with *relative* hook commands
        // (`.shelbi/hooks/…`), which break the moment the agent `cd`s out of the
        // worktree root. On the next launch, the relative file is still
        // classified as Shelbi-only (case 2) and refreshed in place to the
        // current CWD-anchored block.
        let wt = wiring_tmp_worktree("migrate");
        let path = wt.join(".claude/settings.local.json");
        std::fs::write(
            &path,
            r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":".shelbi/hooks/pane-working.sh"}]}]}}"#,
        )
        .unwrap();
        let res =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK_ANCHORED).unwrap();
        assert!(matches!(res, SettingsWireResult::Wired));
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, TEST_SHELBI_BLOCK_ANCHORED);
        assert!(
            written.contains("$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh"),
            "migrated file must carry the anchored command: {written}"
        );
        // Idempotent: re-wiring the now-anchored file is a clean refresh, not a
        // duplicating re-merge.
        let res2 =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK_ANCHORED).unwrap();
        assert!(matches!(res2, SettingsWireResult::Wired));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), TEST_SHELBI_BLOCK_ANCHORED);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn is_shelbi_only_settings_rejects_extra_keys_and_foreign_commands() {
        // Extra top-level key → not Shelbi-only.
        let with_perms: serde_json::Value = serde_json::from_str(
            r#"{"permissions":{"defaultMode":"auto"},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":".shelbi/hooks/session-start.sh"}]}]}}"#,
        )
        .unwrap();
        assert!(!is_shelbi_only_settings(&with_perms));
        // But Shelbi's block IS present (merged) → case 3 detection fires.
        assert!(settings_contain_shelbi_hooks(&with_perms));

        // A user hook that isn't Shelbi-owned → neither only nor present.
        let foreign: serde_json::Value = serde_json::from_str(
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"./my-hook.sh"}]}]}}"#,
        )
        .unwrap();
        assert!(!is_shelbi_only_settings(&foreign));
        assert!(!settings_contain_shelbi_hooks(&foreign));
    }

    #[test]
    fn merge_shelbi_hooks_into_rejects_unmergeable_shapes() {
        // `hooks` present but not an object → None.
        let bad_hooks: serde_json::Value =
            serde_json::from_str(r#"{"hooks":"nope"}"#).unwrap();
        assert!(merge_shelbi_hooks_into(&bad_hooks, TEST_SHELBI_BLOCK).is_none());
        // An event value that isn't an array → None.
        let bad_event: serde_json::Value =
            serde_json::from_str(r#"{"hooks":{"SessionStart":"nope"}}"#).unwrap();
        assert!(merge_shelbi_hooks_into(&bad_event, TEST_SHELBI_BLOCK).is_none());
        // Non-object root → None.
        let arr: serde_json::Value = serde_json::from_str("[]").unwrap();
        assert!(merge_shelbi_hooks_into(&arr, TEST_SHELBI_BLOCK).is_none());
        // Plain object with no hooks → Some (safe insert).
        let obj: serde_json::Value =
            serde_json::from_str(r#"{"permissions":{}}"#).unwrap();
        assert!(merge_shelbi_hooks_into(&obj, TEST_SHELBI_BLOCK).is_some());
    }

    #[test]
    fn wire_settings_local_writes_when_absent() {
        let wt = wiring_tmp_worktree("absent");
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::Wired));
        let written =
            std::fs::read_to_string(wt.join(".claude/settings.local.json")).unwrap();
        assert_eq!(written, TEST_SHELBI_BLOCK);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_refreshes_shelbi_only_without_duplicating() {
        let wt = wiring_tmp_worktree("refresh");
        let path = wt.join(".claude/settings.local.json");
        // Seed with an older Shelbi-only block (different formatting/content
        // but same `.shelbi/hooks/` marker).
        std::fs::write(
            &path,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":".shelbi/hooks/stop.sh"}]}]}}"#,
        )
        .unwrap();
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::Wired));
        // Refreshed in place to the current block — exactly once, no append.
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, TEST_SHELBI_BLOCK);
        assert_eq!(written.matches(".shelbi/hooks/session-start.sh").count(), 1);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_is_noop_when_user_file_already_has_healthy_block() {
        let wt = wiring_tmp_worktree("merged");
        let path = wt.join(".claude/settings.local.json");
        // User content that already carries Shelbi's block in the current,
        // CWD-safe (anchored + shell-quoted) form, plus a user hook. Nothing to
        // heal → a true no-op, left byte-for-byte untouched.
        let merged = r#"{"permissions":{"defaultMode":"auto"},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh\""}]},{"hooks":[{"type":"command","command":"./my-hook.sh"}]}]}}"#;
        std::fs::write(&path, merged).unwrap();
        let res =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK_QUOTED).unwrap();
        assert!(matches!(res, SettingsWireResult::Wired));
        // Left byte-for-byte untouched — the user's hook survives.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), merged);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_reheals_stale_block_preserving_user_keys() {
        // The narrower reported bug: a pre-anchoring workspace file that also
        // holds user keys never healed. It carries a user `permissions` block, a
        // user-authored hook, AND Shelbi's own hooks in the stale pre-#463 form —
        // relative paths with pre-rename `claude.*` script names. Case 2 can't
        // fire (not Shelbi-only) and the old case-3 no-op left it broken. It must
        // now re-heal: Shelbi's hooks become the current anchored + quoted form
        // while every user key and the user hook are preserved.
        let wt = wiring_tmp_worktree("reheal");
        let path = wt.join(".claude/settings.local.json");
        let stale = r#"{
  "permissions": { "allow": ["Bash(cargo check *)"] },
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": ".shelbi/hooks/claude.session-start" } ] }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": ".shelbi/hooks/claude.stop" } ] },
      { "hooks": [ { "type": "command", "command": "./my-user-hook.sh" } ] }
    ]
  }
}"#;
        std::fs::write(&path, stale).unwrap();
        let res =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK_QUOTED).unwrap();
        // A real write the caller should disclose.
        assert!(matches!(res, SettingsWireResult::SelfHealed));

        let written = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&written).unwrap();
        // User's permissions survived verbatim.
        assert_eq!(
            v["permissions"]["allow"][0].as_str(),
            Some("Bash(cargo check *)"),
            "user permissions must be preserved: {written}"
        );
        // The user's own hook survived.
        assert!(
            written.contains("./my-user-hook.sh"),
            "user hook must be preserved: {written}"
        );
        // Shelbi's hook is now anchored at the CURRENT script name and
        // shell-quoted (the inner quotes are JSON-escaped as `\"` in the file).
        assert!(
            written.contains("\\\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh\\\""),
            "shelbi hook must be anchored + quoted: {written}"
        );
        // No stale pre-rename `claude.*` command and no relative Shelbi command
        // survive the heal.
        assert!(
            !written.contains(".shelbi/hooks/claude."),
            "stale claude.* command must be gone: {written}"
        );
        assert!(
            !written.contains("\".shelbi/hooks/"),
            "no relative Shelbi command may survive: {written}"
        );
        // Detection agrees the file is now healthy — the basis for idempotency.
        assert!(!shelbi_hooks_need_reheal(&v));

        // Idempotent: a second wire is a clean case-3 no-op, no second write.
        let res2 =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK_QUOTED).unwrap();
        assert!(matches!(res2, SettingsWireResult::Wired));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            written,
            "re-wire must not change the healed file"
        );
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_self_heals_permissions_only_file() {
        // The exact reported failure: Claude Code (or a re-materialized
        // worktree) left a permissions-only settings.local.json with no hook
        // block. Launch must self-heal by merging Shelbi's hooks in while
        // preserving the user's permissions — not stall on a manual merge.
        let wt = wiring_tmp_worktree("permsonly");
        let path = wt.join(".claude/settings.local.json");
        let user = r#"{ "permissions": { "allow": ["Bash(cargo check *)"] } }"#;
        std::fs::write(&path, user).unwrap();
        // Production always renders the anchored + quoted block, so the merged
        // file is CWD-safe from the first write — and the re-wire below is a
        // genuine case-3 no-op (nothing stale to re-heal).
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "myws", TEST_SHELBI_BLOCK_QUOTED).unwrap();
        // Case 4: a real self-heal WRITE — distinct from a no-op wiring so the
        // caller can disclose it.
        assert!(matches!(res, SettingsWireResult::SelfHealed));
        let written = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&written).unwrap();
        // User's permissions survived verbatim.
        assert_eq!(
            v["permissions"]["allow"][0].as_str(),
            Some("Bash(cargo check *)")
        );
        // Shelbi's hook block is now present.
        assert!(settings_contain_shelbi_hooks(&v));
        assert_eq!(written.matches(".shelbi/hooks/session-start.sh").count(), 1);

        // Idempotent: a second wire is a no-op (case 3), no duplicate hook and
        // — critically — no second self-heal disclosure.
        let res2 =
            wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "myws", TEST_SHELBI_BLOCK_QUOTED).unwrap();
        assert!(matches!(res2, SettingsWireResult::Wired));
        let written2 = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written2, written, "re-wire must not change the file");
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_self_heals_preserving_user_hooks() {
        // A user with their own (non-Shelbi) hook plus permissions. The
        // self-heal appends Shelbi's group so BOTH hooks run — the user's hook
        // is preserved, not replaced.
        let wt = wiring_tmp_worktree("userhooks");
        let path = wt.join(".claude/settings.local.json");
        let user = r#"{"permissions":{"defaultMode":"plan"},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"./my-hook.sh"}]}]}}"#;
        std::fs::write(&path, user).unwrap();
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "myws", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::SelfHealed));
        let written = std::fs::read_to_string(&path).unwrap();
        // Both the user's hook and Shelbi's hook are present under SessionStart.
        assert!(written.contains("./my-hook.sh"), "user hook lost: {written}");
        assert!(
            written.contains(".shelbi/hooks/session-start.sh"),
            "shelbi hook not merged: {written}"
        );
        let v: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(v["permissions"]["defaultMode"].as_str(), Some("plan"));
        assert!(settings_contain_shelbi_hooks(&v));
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_reports_merge_for_unparseable_content() {
        let wt = wiring_tmp_worktree("garbage");
        let path = wt.join(".claude/settings.local.json");
        let garbage = "{ this is not valid json";
        std::fs::write(&path, garbage).unwrap();
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "myws", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::MergeRequired { .. }));
        // Unparseable content is never touched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), garbage);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_reports_merge_for_non_object_root() {
        // A JSON array (or any non-object root) is a shape we won't guess at —
        // fall back to the orchestrator merge request rather than mangle it.
        let wt = wiring_tmp_worktree("nonobject");
        let path = wt.join(".claude/settings.local.json");
        let user = r#"["not", "an", "object"]"#;
        std::fs::write(&path, user).unwrap();
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "myws", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::MergeRequired { .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), user);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_removes_legacy_shelbi_only_settings_json() {
        // A worktree carrying a stale, Shelbi-owned settings.json (from an
        // older shelbi) plus no settings.local.json. Not a git repo, so the
        // settings.json reads as untracked → the legacy cleanup removes it so
        // Claude doesn't run the hooks twice.
        let wt = wiring_tmp_worktree("legacy");
        let legacy = wt.join(".claude/settings.json");
        std::fs::write(&legacy, TEST_SHELBI_BLOCK).unwrap();
        let res = wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK).unwrap();
        assert!(matches!(res, SettingsWireResult::Wired));
        assert!(
            !legacy.exists(),
            "legacy Shelbi-only settings.json should be removed to avoid duplicate hooks"
        );
        assert!(wt.join(".claude/settings.local.json").is_file());
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn wire_settings_local_keeps_user_authored_settings_json() {
        // A user-authored settings.json (not Shelbi-only) is left in place —
        // Claude merges it with settings.local.json so both hook sets run.
        let wt = wiring_tmp_worktree("userjson");
        let user_json = wt.join(".claude/settings.json");
        let body = r#"{"permissions":{"defaultMode":"auto"}}"#;
        std::fs::write(&user_json, body).unwrap();
        wire_settings_local(&Host::Local, AgentDir::Checkout(&wt), "alpha", TEST_SHELBI_BLOCK).unwrap();
        assert_eq!(std::fs::read_to_string(&user_json).unwrap(), body);
        let _ = std::fs::remove_dir_all(wt.parent().unwrap());
    }

    #[test]
    fn parses_typical_claude_version_output() {
        assert_eq!(
            parse_claude_version("2.1.83 (Claude Code)\n"),
            Some((2, 1, 83))
        );
        assert_eq!(
            parse_claude_version("2.1.153 (Claude Code)"),
            Some((2, 1, 153))
        );
        assert_eq!(parse_claude_version("10.0.0\n"), Some((10, 0, 0)));
    }

    #[test]
    fn rejects_unparseable_version_output() {
        // Empty, garbage, missing patch — never block startup on a parse
        // failure; the caller falls back to a warning + proceed.
        assert_eq!(parse_claude_version(""), None);
        assert_eq!(parse_claude_version("not a version\n"), None);
        assert_eq!(parse_claude_version("2.1\n"), None);
        assert_eq!(parse_claude_version("2.x.83\n"), None);
    }

    #[test]
    fn auto_mode_min_orders_correctly() {
        // Tuple comparison is the whole point of the check — verify it
        // behaves the way the require_… code assumes.
        assert!((2, 1, 83) >= CLAUDE_AUTO_MODE_MIN);
        assert!((2, 1, 153) >= CLAUDE_AUTO_MODE_MIN);
        assert!((2, 2, 0) >= CLAUDE_AUTO_MODE_MIN);
        assert!((3, 0, 0) >= CLAUDE_AUTO_MODE_MIN);
        assert!((2, 1, 82) < CLAUDE_AUTO_MODE_MIN);
        assert!((2, 0, 100) < CLAUDE_AUTO_MODE_MIN);
        assert!((1, 9, 9) < CLAUDE_AUTO_MODE_MIN);
    }

    #[test]
    fn require_auto_mode_no_op_for_non_auto_modes() {
        // Skip the probe entirely if the user picked anything other than
        // `auto` — other modes don't depend on the classifier.
        let runner = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        for mode in ["acceptEdits", "bypassPermissions", "plan", "default"] {
            require_auto_mode_supported(&Host::Local, &runner, Some(mode)).unwrap();
        }
    }

    #[test]
    fn spawn_path_injects_permission_mode_for_claude() {
        // Mirror the relevant lines from start_workspace_on_task — the spawn
        // path must compose claude's launch line with --permission-mode so
        // the workspace doesn't depend on settings.json's defaultMode taking
        // effect (which has silently regressed in the past).
        let p = fixture_project(); // workspace_permissions_mode = "auto"
        let runner = p.runner("claude").unwrap().clone();
        let runner_with_mode =
            shelbi_agent::with_permission_mode(&runner, p.workspace_permissions_mode.as_deref());
        let launch = shelbi_agent::launch_command(&runner_with_mode);
        assert_eq!(launch, "claude --permission-mode auto");
    }

    #[test]
    fn spawn_path_passes_through_non_auto_modes() {
        let mut p = fixture_project();
        p.workspace_permissions_mode = Some("acceptEdits".into());
        let runner = p.runner("claude").unwrap().clone();
        let runner_with_mode =
            shelbi_agent::with_permission_mode(&runner, p.workspace_permissions_mode.as_deref());
        let launch = shelbi_agent::launch_command(&runner_with_mode);
        assert_eq!(launch, "claude --permission-mode acceptEdits");
    }

    #[test]
    fn spawn_path_omits_flag_for_default_mode() {
        // `default` is claude's own baseline; passing the flag is a no-op
        // that just clutters the command line.
        let mut p = fixture_project();
        p.workspace_permissions_mode = Some("default".into());
        let runner = p.runner("claude").unwrap().clone();
        let runner_with_mode =
            shelbi_agent::with_permission_mode(&runner, p.workspace_permissions_mode.as_deref());
        let launch = shelbi_agent::launch_command(&runner_with_mode);
        assert_eq!(launch, "claude");
    }

    #[test]
    fn spawn_path_doesnt_double_flag_when_yaml_already_has_permission_mode() {
        // Repro the real shelbi YAML: `agent_runners.claude.flags:
        // [--permission-mode, auto]` was kept as a pre-bd7a23f quick fix and
        // the spawn-path injection then produced `claude --permission-mode
        // auto --permission-mode auto`. The idempotency check in
        // with_permission_mode must collapse this back to one flag.
        let mut p = fixture_project();
        p.agent_runners.insert(
            "claude".into(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec!["--permission-mode".into(), "auto".into()],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let runner = p.runner("claude").unwrap().clone();
        let runner_with_mode =
            shelbi_agent::with_permission_mode(&runner, p.workspace_permissions_mode.as_deref());
        let launch = shelbi_agent::launch_command(&runner_with_mode);
        assert_eq!(launch, "claude --permission-mode auto");
    }

    #[test]
    fn spawn_path_launches_codex_without_claude_or_hook_flags() {
        // Codex doesn't understand --permission-mode; injecting it would crash
        // the runner on launch. It also gets no hook wiring — the installed CLI
        // rejects `-c core.hooksPath` under strict validation — so the launch
        // is just the runner's own line and flags.
        let mut p = fixture_project();
        p.agent_runners.insert(
            "codex".into(),
            AgentRunnerSpec {
                command: "codex".into(),
                flags: vec!["--print".into()],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let runner = p.runner("codex").unwrap().clone();
        let launch = workspace_launch_command(&runner, p.workspace_permissions_mode.as_deref(), &NEW);
        assert_eq!(launch, shelbi_agent::launch_command(&runner));
        assert!(launch.ends_with(" --print"), "{launch}");
        assert!(!launch.contains("--permission-mode"));
        assert!(!launch.contains("core.hooksPath"));
        assert!(!launch.contains("bypass-hook-trust"));
    }

    #[test]
    fn both_host_kinds_construct_the_same_launch_command() {
        let _home = crate::test_lock::isolated_home();
        // Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/cli-session-ux.md F12:
        // the local dispatch path (via the `shelbi open --as-pane`
        // wrapper) and the remote dispatch path (`deploy_and_spawn`'s SSH
        // branch) both build their launch through `workspace_launch_command`.
        // Feed each host's workspace/runner through it and assert the launch
        // string is byte-for-byte identical — one constructor, two hosts, no
        // drift.
        let p = fixture_project(); // permissions_mode = "auto"; both use claude
        // A workspace no longer selects a runner; both slots resolve to the
        // project's baseline (claude) runner.
        let local_runner = p.default_runner_spec().unwrap();
        let remote_runner = p.default_runner_spec().unwrap();

        // Both hosts produce the same shape: claude gets --permission-mode and,
        // since a worker's agent instructions are inlined into the startup
        // prompt (not the launch command), no --append-system-prompt on either.
        let local_launch =
            workspace_launch_command(local_runner, p.workspace_permissions_mode.as_deref(), &NEW);
        let remote_launch =
            workspace_launch_command(remote_runner, p.workspace_permissions_mode.as_deref(), &NEW);
        assert_eq!(local_launch, remote_launch);
        assert_eq!(local_launch, "claude --permission-mode auto");
        assert!(
            !local_launch.contains("--append-system-prompt"),
            "a worker launch must not carry a duplicate system-prompt copy: {local_launch}"
        );

        // The remote wrapper embeds exactly that shared launch, so the SSH
        // pane execs the same command the local wrapper would.
        let cd_launch = remote_cd_launch(
            &Host::Ssh {
                host: "testhost".into(),
            },
            None,
            &TEST_IDENTITY,
            Path::new("/work/myapp/.shelbi/wt/bob"),
            &remote_launch,
            None,
        );
        assert!(
            cd_launch.contains(&remote_launch),
            "remote cd-launch must carry the shared launch verbatim: {cd_launch}"
        );

        // A resume adds --continue and still carries no --append-system-prompt.
        let local_resume =
            workspace_launch_command(local_runner, p.workspace_permissions_mode.as_deref(), &SessionPlan::Legacy);
        let remote_resume =
            workspace_launch_command(remote_runner, p.workspace_permissions_mode.as_deref(), &SessionPlan::Legacy);
        assert_eq!(local_resume, remote_resume);
        assert_eq!(local_resume, "claude --permission-mode auto --continue");
    }

    #[test]
    fn require_auto_mode_skips_non_claude_runners() {
        // Auto mode is a claude setting; codex / other runners ignore the
        // `defaultMode` key, so probing their `--version` would be both
        // pointless and misleading.
        let runner = AgentRunnerSpec {
            command: "codex".into(),
            flags: vec!["--print".into()],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        require_auto_mode_supported(&Host::Local, &runner, Some("auto")).unwrap();
    }

    /// A command that runs a hook script `deploy_runner_hooks` just wrote, as
    /// `sh <script>`: the shell reads the script instead of exec'ing it.
    ///
    /// Exec'ing it (directly, or via `sh -c <script>`) races the parallel test
    /// threads on Linux. Another thread that forks while the deploy's write fd
    /// is open hands that fd to its child until the child execs, and exec(2) on
    /// a file with a writer open fails with ETXTBSY ("Text file busy"). The
    /// check is per inode, so nothing on the writing side short of a single-
    /// threaded writer closes the window; reading the script has no such check.
    /// `deploy_runner_hooks_writes_shelbi_owned_neutral_scripts_only` checks
    /// every hook is executable, so the runner's exec path keeps its coverage.
    fn hook_command(script: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
        let mut cmd = std::process::Command::new(shelbi_core::platform::posix_shell());
        cmd.arg(script);
        cmd
    }

    /// Run the deployed `pane-idle.sh` (the `Stop` hook) with `payload` on
    /// stdin, the way Claude Code invokes it, and return the title it writes.
    fn run_pane_idle(payload: &str) -> String {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!(
            "shelbi-pane-idle-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        deploy_runner_hooks(&Host::Local, &tmp).unwrap();
        let mut child = hook_command(tmp.join(".shelbi/hooks/pane-idle.sh"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn stop_hook_reports_background_when_a_background_task_is_in_flight() {
        // The 2026-11-03 false positive: the worker ended its turn waiting on a
        // backgrounded `cargo test`. Claude Code lists it in the Stop payload's
        // `background_tasks`, so the hook must not report idle.
        let payload = r#"{"session_id":"s","transcript_path":"/t.jsonl","cwd":"/wt","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"Committed. Waiting on the root cargo test --workspace run.","background_tasks":[{"id":"bq1","type":"shell","status":"running","description":"Root workspace tests","command":"cargo test --workspace 2>&1 | tail -40"}],"session_crons":[]}"#;
        assert_eq!(run_pane_idle(payload), "\x1b]2;shelbi:background\x07");
        let agent = r#"{"hook_event_name":"Stop","background_tasks":[{"id":"a1","type":"subagent","status":"running","description":"explore","agent_type":"Explore"}],"session_crons":[]}"#;
        assert_eq!(run_pane_idle(agent), "\x1b]2;shelbi:background\x07");
    }

    #[test]
    fn stop_hook_reports_idle_when_nothing_is_in_flight() {
        let payload = r#"{"session_id":"s","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"Done.","background_tasks":[],"session_crons":[]}"#;
        assert_eq!(run_pane_idle(payload), "\x1b]2;shelbi:idle\x07");
        // Claude's own housekeeping never resumes the agent's work.
        let housekeeping = r#"{"hook_event_name":"Stop","background_tasks":[{"id":"d1","type":"dream","status":"running","description":"consolidating"},{"id":"m1","type":"auto-mode scan","status":"running","description":"scan"}],"session_crons":[]}"#;
        assert_eq!(run_pane_idle(housekeeping), "\x1b]2;shelbi:idle\x07");
        // A `"type":"shell"` inside a string value is escaped JSON, not a task.
        let quoted = r#"{"hook_event_name":"Stop","last_assistant_message":"see {\"type\":\"shell\"}","background_tasks":[],"session_crons":[]}"#;
        assert_eq!(run_pane_idle(quoted), "\x1b]2;shelbi:idle\x07");
        // An older Claude Code with no `background_tasks`, or no payload at all.
        assert_eq!(run_pane_idle(r#"{"hook_event_name":"Stop"}"#), "\x1b]2;shelbi:idle\x07");
        assert_eq!(run_pane_idle(""), "\x1b]2;shelbi:idle\x07");
    }

    #[test]
    fn opencode_launch_seeds_the_prompt_through_its_prompt_flag() {
        let opencode = AgentRunnerSpec {
            command: "opencode".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        assert_eq!(
            workspace_launch_command_with_startup_prompt(
                &opencode,
                Some("auto"),
                &NEW,
                Some(WORKTREE_STARTUP_PROMPT_REL),
            ),
            concat!(
                "env ",
                r#"SHELBI_OPENCODE_USER_CONFIG="${SHELBI_OPENCODE_USER_CONFIG-${OPENCODE_CONFIG_CONTENT-}}" "#,
                r#"OPENCODE_CONFIG_CONTENT='{"agents":{"build":{"permissions":[{"action":"edit","effect":"allow","resource":"*"},{"action":"shell","effect":"ask","resource":"*"},{"action":"external_directory","effect":"ask","resource":"*"}]},"plan":{"permissions":[{"action":"edit","effect":"allow","resource":"*"},{"action":"shell","effect":"ask","resource":"*"},{"action":"external_directory","effect":"ask","resource":"*"}]}}}' "#,
                r#"OPENCODE_CLI_CONFIG_CONTENT='{"terminal":{"title":false},"highlights":false}' OPENCODE_DISABLE_AUTOUPDATE=1 "#,
                r#"opencode --standalone --prompt "$(cat .shelbi/startup-prompt.md)""#,
            ),
        );
        // A worker's dispatch reads its generated layer instead: the ceiling
        // is already in the file, so nothing of it rides the line.
        assert_eq!(
            workspace_launch_command_with_layer(
                &opencode,
                Some("auto"),
                &NEW,
                Some(WORKTREE_STARTUP_PROMPT_REL),
                Some(OPENCODE_CONFIG_REL),
            ),
            concat!(
                "env ",
                r#"SHELBI_OPENCODE_USER_CONFIG="${SHELBI_OPENCODE_USER_CONFIG-${OPENCODE_CONFIG_CONTENT-}}" "#,
                r#"OPENCODE_CONFIG_CONTENT="$(cat .shelbi/opencode/config.json)" "#,
                r#"OPENCODE_CLI_CONFIG_CONTENT='{"terminal":{"title":false},"highlights":false}' OPENCODE_DISABLE_AUTOUPDATE=1 "#,
                r#"opencode --standalone --prompt "$(cat .shelbi/startup-prompt.md)""#,
            ),
        );
        // The layer path is OpenCode's alone.
        let claude = AgentRunnerSpec { command: "claude".into(), ..opencode.clone() };
        assert_eq!(
            workspace_launch_command_with_layer(&claude, None, &NEW, None, Some(OPENCODE_CONFIG_REL)),
            "claude"
        );
        // A resume still seeds the prompt (the paste path is Claude's alone),
        // and never adds `--continue`: the dispatch names the session.
        assert_eq!(
            workspace_launch_command_with_startup_prompt(
                &opencode,
                None,
                &SessionPlan::Legacy,
                Some(WORKTREE_STARTUP_PROMPT_REL),
            ),
            concat!(
                "env ",
                r#"OPENCODE_CLI_CONFIG_CONTENT='{"terminal":{"title":false},"highlights":false}' OPENCODE_DISABLE_AUTOUPDATE=1 "#,
                r#"opencode --standalone --prompt "$(cat .shelbi/startup-prompt.md)""#,
            ),
        );
    }

    /// A dispatch launches OpenCode on `--session <deterministic id>`, never
    /// `--continue`, and records the id in the slot's `status.yaml`. A resume
    /// (pane killed, `issue resume`) reopens that session; a fresh start gets
    /// a new one.
    #[test]
    fn opencode_dispatch_names_its_session_and_records_it() {
        let _home = crate::test_lock::isolated_home();
        let opencode = AgentRunnerSpec {
            command: "opencode".into(),
            flags: vec!["--continue".into()],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let workspace = WorkspaceSpec { name: "bravo".into(), machine: "hub".into(), tags: Vec::new(), slot: None };
        let launch = |resume| {
            let chosen = match resume {
                true => Conversation::Resume { why: ResumeReason::Manual, prompted: false },
                false => Conversation::New("dispatch"),
            };
            let (runner, plan) =
                with_recorded_session("demo", &workspace, "fix-it", Path::new("/wt/bravo"), chosen, &opencode).unwrap();
            workspace_launch_command_with_startup_prompt(&runner, None, &plan, Some(WORKTREE_STARTUP_PROMPT_REL))
        };
        let gen0 = shelbi_core::opencode_session_id("demo", "bravo", "fix-it", 0);
        let gen1 = shelbi_core::opencode_session_id("demo", "bravo", "fix-it", 1);
        let expected = |id: &str| {
            format!(
                "env SHELBI_OPENCODE_SESSION={id} \
                 SHELBI_OPENCODE_TITLE='Shelbi · bravo · fix-it' \
                 OPENCODE_CLI_CONFIG_CONTENT='{{\"terminal\":{{\"title\":false}},\"highlights\":false}}' \
                 OPENCODE_DISABLE_AUTOUPDATE=1 \
                 opencode --standalone --session {id} --prompt \"$(cat .shelbi/startup-prompt.md)\""
            )
        };

        let now = chrono::Utc::now();
        shelbi_state::save_workspace_status(
            "demo",
            &shelbi_state::WorkspaceStatus {
                workspace: "bravo".into(),
                current_task: Some("fix-it".into()),
                state: shelbi_state::WorkspaceState::Working,
                last_transition: now,
                last_seen: now,
                agent_session: None,
                pause: None,
            },
        )
        .unwrap();
        let recorded = || {
            shelbi_state::load_workspace_status("demo", "bravo")
                .unwrap()
                .unwrap()
                .agent_session
        };

        assert_eq!(launch(false), expected(&gen0));
        assert_eq!(recorded().as_deref(), Some(gen0.as_str()));
        assert_eq!(launch(true), expected(&gen0), "a resume reopens the same session");
        assert_eq!(launch(false), expected(&gen1), "a fresh start gets a new session");
        assert_eq!(recorded().as_deref(), Some(gen1.as_str()));

        // The slot relaunched on another runner stops naming the session.
        let codex = AgentRunnerSpec { command: "codex".into(), flags: vec![], ..opencode.clone() };
        let new = Conversation::New("dispatch");
        let (runner, plan) =
            with_recorded_session("demo", &workspace, "fix-it", Path::new("/wt/bravo"), new, &codex).unwrap();
        assert_eq!((runner.flags, plan), (Vec::new(), NEW));
        assert_eq!(recorded(), None);

        // Its thread, once it's known, is what the slot shows, and what comes back.
        let thread = "01a2a826-8d3b-7531-a3d4-bf5cfec2f307";
        let ledger = shelbi_state::load_agent_sessions("demo", "bravo").unwrap();
        let launch = ledger.current_session().unwrap();
        assert!(shelbi_state::capture_agent_session("demo", "bravo", "fix-it", launch, thread).unwrap());
        assert_eq!(recorded().as_deref(), Some(thread));
        let back = Conversation::Resume { why: ResumeReason::Crash, prompted: true };
        let (runner, plan) =
            with_recorded_session("demo", &workspace, "fix-it", Path::new("/wt/bravo"), back, &codex).unwrap();
        assert_eq!(plan, SessionPlan::Resume { id: thread.into(), note: ResumeReason::Crash });
        let line = workspace_launch_command_with_startup_prompt(&runner, None, &plan, Some(WORKTREE_STARTUP_PROMPT_REL));
        assert!(line.starts_with(&format!("codex resume {thread} -C /wt/bravo ")), "{line}");
        assert!(line.ends_with(&format!(" \"$(cat {WORKTREE_STARTUP_PROMPT_REL})\"")), "{line}");
    }

    #[test]
    fn opencode_below_two_point_three_is_refused_with_the_upgrade() {
        for old in ["1.19.6", "opencode v2.2.0"] {
            let err = opencode_version_gate(old).unwrap_err().to_string();
            assert!(err.contains("isn't supported"), "{err}");
            assert!(err.contains("opencode upgrade"), "{err}");
        }
        assert!(opencode_version_gate("opencode v2.3.2").is_ok());
        assert!(opencode_version_gate("opencode v2.4.1\n").is_ok());
        // An unreadable version isn't evidence of an old install.
        assert!(opencode_version_gate("").is_ok());
    }

    /// The dispatch gate probes the runner's own command: a fake `opencode`
    /// printing a 1.x version is refused, a 2.4 one passes, and a non-OpenCode
    /// runner is never probed.
    #[test]
    fn dispatch_refuses_an_old_opencode_binary() {
        let dir = tempfile::tempdir().unwrap();
        let fake = |name: &str, version: &str| {
            // Windows can't exec a `#!/bin/sh` stub; a `.cmd` one runs by path.
            #[cfg(unix)]
            let (bin, body) = (dir.path().join(name).join("opencode"), format!("#!/bin/sh\necho '{version}'\n"));
            #[cfg(windows)]
            let (bin, body) = (dir.path().join(name).join("opencode.cmd"), format!("@echo {version}\r\n"));
            std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
            shelbi_state::test_support::write_executable(&bin, body);
            AgentRunnerSpec {
                command: bin.to_string_lossy().into_owned(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                // `opencode.cmd` isn't detected by name.
                integration: cfg!(windows).then_some(shelbi_core::RunnerKind::OpenCode),
            }
        };
        let err = require_opencode_supported(&Host::Local, &fake("v1", "1.19.6")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "OpenCode 1.19.6 isn't supported. Shelbi needs OpenCode 2.3 or later: run `opencode upgrade`."
        );
        require_opencode_supported(&Host::Local, &fake("v2", "opencode v2.4.1")).unwrap();
        let mut claude = fake("other", "1.0.0");
        claude.integration = Some(shelbi_core::RunnerKind::Claude);
        require_opencode_supported(&Host::Local, &claude).unwrap();
    }

    #[test]
    fn deploy_runner_hooks_writes_shelbi_owned_neutral_scripts_only() {
        let tmp = std::env::temp_dir().join(format!(
            "shelbi-runner-hooks-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_runner_hooks(&Host::Local, &worktree).unwrap();

        // The hook scripts are runner-neutral — one copy of each body, no
        // per-runner (`claude.*`/`codex.*`) duplicates.
        let start = worktree.join(".shelbi/hooks/session-start.sh");
        let stop = worktree.join(".shelbi/hooks/stop.sh");
        assert!(start.is_file(), "missing {}", start.display());
        assert!(stop.is_file(), "missing {}", stop.display());
        assert!(
            !worktree.join(".shelbi/hooks/claude.session-start").exists(),
            "per-runner claude.* filenames must no longer be deployed",
        );

        // Codex is a polling runner (no verified hook channel), so no codex.*
        // hook files or the invalid codex.toml are deployed. An earlier version
        // wrote a `.shelbi/hooks/codex.toml` wired via `-c core.hooksPath`, a
        // flag the installed Codex CLI rejects under strict validation.
        assert!(
            !worktree.join(".shelbi/hooks/codex.toml").exists(),
            "codex hooks are not wired; codex.toml must not be deployed",
        );
        assert!(
            !worktree.join(".shelbi/hooks/codex.session-start").exists(),
            "codex hook scripts must not be deployed",
        );

        let start_body = std::fs::read_to_string(&start).unwrap();
        assert!(start_body.contains(".shelbi/messages/$TASK_ID.cursor"));
        assert!(start_body.contains(".shelbi/messages/$TASK_ID.session"));
        assert!(start_body.contains(".no-task-id.log"));

        let stop_body = std::fs::read_to_string(&stop).unwrap();
        assert!(stop_body.contains("CURSOR=.shelbi/messages/$TASK_ID.cursor"));
        assert!(stop_body.contains("message-ack"));
        assert!(stop_body.contains("$SHELBI_HUB_SOCK"));

        // Every hook is executable: the runner execs it by path. The tests that
        // run the hooks read them through `sh` instead (see `hook_command`), so
        // this is the check that covers the exec bit.
        #[cfg(unix)]
        for file in RUNNER_HOOK_FILES.iter().filter(|f| f.executable) {
            use std::os::unix::fs::PermissionsExt;
            let path = worktree.join(file.rel_path);
            let mode = std::fs::metadata(&path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o755, "{} must be executable", path.display());
        }

        assert!(
            !worktree.join(".codex").exists(),
            "Shelbi must not create or overwrite user-owned .codex config",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deployed_claude_session_start_hook_opens_channel_and_logs_missing_task_id() {
        let tmp = std::env::temp_dir().join(format!(
            "shelbi-runner-hooks-exec-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        deploy_runner_hooks(&Host::Local, &worktree).unwrap();

        let script = ".shelbi/hooks/session-start.sh";
        let missing = hook_command(script)
            .env_remove("TASK_ID")
            .current_dir(&worktree)
            .output()
            .expect("run hook without task id");
        assert!(missing.status.success());
        assert!(
            String::from_utf8_lossy(&missing.stderr).contains("TASK_ID unset"),
            "missing-task warning should be visible",
        );
        assert!(worktree.join(".shelbi/messages/.no-task-id.log").is_file());

        let out = hook_command(script)
            .env("TASK_ID", "feat-x")
            .current_dir(&worktree)
            .output()
            .expect("run hook with task id");
        assert!(out.status.success(), "hook must succeed: {:?}", out.status);

        assert_eq!(
            std::fs::read_to_string(worktree.join(".shelbi/messages/feat-x.cursor")).unwrap(),
            "1\n",
            "an empty log's next unread line is the first"
        );
        assert!(worktree.join(".shelbi/messages/feat-x.session").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A fake worktree with deployed hooks, run the way the agent CLI runs them.
    struct HookedWorktree {
        tmp: PathBuf,
        worktree: PathBuf,
    }

    impl HookedWorktree {
        fn new(tag: &str) -> Self {
            let tmp = agent_test_tmpdir(tag);
            let worktree = tmp.join("wt");
            std::fs::create_dir_all(worktree.join(".shelbi/messages")).unwrap();
            deploy_runner_hooks(&Host::Local, &worktree).unwrap();
            Self { tmp, worktree }
        }

        fn msgs(&self, file: &str) -> PathBuf {
            self.worktree.join(".shelbi/messages").join(file)
        }

        fn hook(&self, script: &str) -> std::process::Output {
            let out = hook_command(script)
                .env("TASK_ID", "feat-x")
                .env("PROJECT", "demoproj")
                .env_remove("CLAUDE_PROJECT_DIR")
                .env_remove("SHELBI_HUB_ADDR")
                .env_remove("SHELBI_HUB_SOCK")
                .current_dir(&self.worktree)
                .output()
                .expect("run hook");
            assert!(out.status.success(), "{script} failed: {:?}", out.status);
            out
        }

        fn session_start(&self) {
            self.hook(".shelbi/hooks/session-start.sh");
        }

        /// One Stop hook run: what it injected into the agent's context.
        fn drain(&self) -> String {
            let out = self.hook(".shelbi/hooks/stop.sh");
            String::from_utf8(out.stdout).unwrap()
        }

        /// Append as `shelbi message` does: one whole line in one write.
        fn push(&self, msg_id: &str) {
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.msgs("feat-x.log"))
                .unwrap();
            let line = format!("{{\"msg_id\":\"{msg_id}\",\"kind\":\"directive\",\"body\":\"b\"}}\n");
            std::io::Write::write_all(&mut log, line.as_bytes()).unwrap();
        }
    }

    impl Drop for HookedWorktree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.tmp);
        }
    }

    /// The conversation Claude reports on each SessionStart is written down for
    /// the next resume, and a launch takes it from there. A runner that isn't
    /// Claude has none to report.
    #[test]
    fn session_start_hook_reports_the_conversation() {
        let wt = HookedWorktree::new("agent-session");
        let report = wt.worktree.join(session_plan::AGENT_SESSION_REL);
        let start = |payload: &str, claude: bool| {
            let input = wt.tmp.join("payload.json");
            std::fs::write(&input, payload).unwrap();
            let mut hook = hook_command(".shelbi/hooks/session-start.sh");
            hook.env("TASK_ID", "feat-x")
                .env_remove("SHELBI_WORKSPACE_DIR")
                .env_remove("CLAUDE_PROJECT_DIR")
                .current_dir(&wt.worktree)
                .stdin(std::fs::File::open(&input).unwrap());
            if claude {
                hook.env("CLAUDE_PROJECT_DIR", &wt.worktree);
            }
            let out = hook.output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        };
        let payload = |id: &str, source: &str| {
            format!(
                r#"{{"session_id":"{id}","transcript_path":"/h/.claude/projects/-wt/{id}.jsonl","cwd":"/wt","hook_event_name":"SessionStart","source":"{source}","model":"opus"}}"#
            )
        };
        let first = "7d2c6c1e-0000-4000-8000-000000000001";
        let cleared = "9b4ea629-0000-4000-8000-000000000002";

        start(&payload(first, "startup"), false);
        assert!(!report.exists());
        start("", true);
        assert!(!report.exists(), "no payload, nothing to say");
        start(&payload(first, "startup"), true);
        let line = std::fs::read_to_string(&report).unwrap();
        assert!(line.starts_with(&format!("{first} startup feat-x ")), "{line}");
        start(&payload(cleared, "clear"), true);
        let line = std::fs::read_to_string(&report).unwrap();
        assert!(line.starts_with(&format!("{cleared} clear feat-x ")), "{line}");

        let hooks = shelbi_agent::MessageChannel::Hooks;
        let ran = reset_session_reports(&Host::Local, &wt.worktree, "feat-x", hooks);
        assert_eq!(ran, session_plan::Ran::parse(&line));
        assert!(ran.is_some() && !report.exists(), "a launch starts without one");
        assert_eq!(reset_session_reports(&Host::Local, &wt.worktree, "feat-x", hooks), None);
    }

    /// A `claude` the agent runs from its own shell has the pane's `TASK_ID` and
    /// fires the same hook. Its conversation isn't the pane's.
    // Told apart by process, whose MSYS pids are not Windows pids.
    #[cfg(unix)]
    #[test]
    fn a_nested_session_does_not_replace_the_panes_conversation() {
        let wt = HookedWorktree::new("agent-session-nested");
        let pane = "7d2c6c1e-0000-4000-8000-000000000001";
        let nested = "9b4ea629-0000-4000-8000-000000000002";
        let cleared = "9b4ea629-0000-4000-8000-000000000003";
        // Each perl stands in for a Claude process: it runs the hook as a child.
        let hook = |id: &str, source: &str| {
            format!(
                r#"open(H, "|-", "sh", ".shelbi/hooks/session-start.sh"); print H '{{"session_id":"{id}","source":"{source}"}}'; close H;"#
            )
        };
        std::fs::write(wt.worktree.join("nested.pl"), hook(nested, "startup")).unwrap();
        let copy = "system('cat .shelbi/agent-session >> seen');";
        let session = format!(
            "{} {copy} system('perl', 'nested.pl'); {copy} {} {copy}",
            hook(pane, "startup"),
            hook(cleared, "clear"),
        );
        let ran = std::process::Command::new("perl")
            .args(["-e", &session])
            .env("TASK_ID", "feat-x")
            .env("CLAUDE_PROJECT_DIR", &wt.worktree)
            .env_remove("SHELBI_WORKSPACE_DIR")
            .current_dir(&wt.worktree)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let seen = std::fs::read_to_string(wt.worktree.join("seen")).unwrap();
        let ids: Vec<_> = seen.lines().filter_map(|l| l.split(' ').next()).collect();
        assert_eq!(ids, [pane, pane, cleared], "{seen}");
    }

    /// Reads what the Stop hook acked from a real Unix hub socket, so a test can
    /// check injection and ack per drain. Bounded on every blocking point.
    #[cfg(unix)]
    fn collect_acks(listener: shelbi_core::platform::ipc::UnixListener, want: usize) -> Vec<String> {
        use std::io::Read;
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut received = Vec::new();
        while received.len() < want && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut conn, _)) => {
                    conn.set_nonblocking(false).ok();
                    conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
                    let mut buf = String::new();
                    let _ = conn.read_to_string(&mut buf);
                    received.push(buf);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        }
        received
    }

    /// The bug this channel was rebuilt for: the tail relay delivered a
    /// session's first drain and then wrote every later message into a deleted
    /// file. Send A, drain, send B, drain: each lands, once, and each is acked.
    // The hook acks with `nc -U` or python3's AF_UNIX, neither of which a
    // Windows sh has.
    #[cfg(unix)]
    #[test]
    fn stop_hook_delivers_and_acks_messages_sent_after_an_earlier_drain() {
        use shelbi_core::platform::ipc::UnixListener;

        let wt = HookedWorktree::new("cursor-second-message");
        wt.session_start();
        // Unix socket paths are length-capped, so keep it out of the worktree.
        let sock = std::env::temp_dir().join(format!("shelbi-cursor-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let drain_acked = |msg_id: &str| {
            let listener = UnixListener::bind(&sock).unwrap();
            let acks = std::thread::spawn(move || collect_acks(listener, 1));
            let out = hook_command(".shelbi/hooks/stop.sh")
                .env("TASK_ID", "feat-x")
                .env("PROJECT", "demoproj")
                .env("SHELBI_HUB_ADDR", format!("unix:{}", sock.display()))
                .env_remove("SHELBI_HUB_SOCK")
                .current_dir(&wt.worktree)
                .output()
                .expect("run stop hook");
            assert!(out.status.success());
            let acks = acks.join().unwrap();
            std::fs::remove_file(&sock).unwrap();
            assert_eq!(acks.len(), 1, "one ack for {msg_id}: {acks:?}");
            assert!(acks[0].contains(&format!("\"msg_id\":\"{msg_id}\"")), "{acks:?}");
            String::from_utf8(out.stdout).unwrap()
        };

        wt.push("m-a");
        let first = drain_acked("m-a");
        assert!(first.contains("<system-reminder>New orchestrator messages:"), "{first}");
        assert!(first.contains("m-a"), "{first}");

        wt.push("m-b");
        let second = drain_acked("m-b");
        assert!(second.contains("m-b"), "the second message was lost: {second}");
        assert!(!second.contains("m-a"), "the first message was replayed: {second}");

        assert_eq!(wt.drain(), "", "nothing new, nothing injected");
    }

    /// Claude Code reads a Stop hook's stderr when the hook exits 2 and nothing
    /// it prints otherwise, so a batch must go there. The turn that follows
    /// ends on a hook with nothing to say, which lets the session stop.
    #[test]
    fn stop_hook_run_by_claude_hands_the_batch_back_to_it() {
        let wt = HookedWorktree::new("cursor-claude");
        wt.session_start();
        wt.push("m-1");
        let stop = || {
            hook_command(".shelbi/hooks/stop.sh")
                .env("TASK_ID", "feat-x")
                .env("PROJECT", "demoproj")
                .env("CLAUDE_PROJECT_DIR", &wt.worktree)
                .env_remove("SHELBI_HUB_ADDR")
                .env_remove("SHELBI_HUB_SOCK")
                .current_dir(&wt.worktree)
                .output()
                .expect("run stop hook")
        };
        let first = stop();
        let said = String::from_utf8_lossy(&first.stderr).into_owned();
        assert_eq!(first.status.code(), Some(2), "{said}");
        assert!(said.contains("New orchestrator messages:") && said.contains("m-1"), "{said}");
        assert!(first.stdout.is_empty());
        assert_eq!(std::fs::read_to_string(wt.msgs("feat-x.cursor")).unwrap().trim(), "2");

        let second = stop();
        assert!(second.status.success() && second.stderr.is_empty(), "{second:?}");
    }

    /// A session that ends with a message unread hands it to the next session
    /// for the task, and a restart never replays what was already drained. That
    /// holds for a resume, a clear and a compact, which all rerun SessionStart.
    #[test]
    fn session_restart_keeps_the_cursor() {
        let wt = HookedWorktree::new("cursor-restart");
        wt.session_start();
        wt.push("m-read");
        assert!(wt.drain().contains("m-read"));
        wt.push("m-unread");

        wt.session_start();
        let after = wt.drain();
        assert!(after.contains("m-unread"), "undrained message lost: {after}");
        assert!(!after.contains("m-read\""), "drained message replayed: {after}");
    }

    /// The first session on a log that already has history starts past it: those
    /// lines went to an earlier reader, or to none.
    #[test]
    fn first_session_starts_past_existing_history() {
        let wt = HookedWorktree::new("cursor-seed");
        wt.push("m-old");
        wt.session_start();
        assert_eq!(wt.drain(), "");
        wt.push("m-new");
        let out = wt.drain();
        assert!(out.contains("m-new") && !out.contains("m-old"), "{out}");
    }

    /// The hook advances past what it read, not past the end of the log at the
    /// time: a line whose newline hasn't landed yet stays for the next drain, so
    /// it's never injected torn or skipped.
    #[test]
    fn stop_hook_leaves_a_partial_line_for_the_next_drain() {
        let wt = HookedWorktree::new("cursor-partial");
        wt.session_start();
        wt.push("m-whole");
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(wt.msgs("feat-x.log"))
            .unwrap();
        std::io::Write::write_all(&mut log, b"{\"msg_id\":\"m-torn\",").unwrap();

        let first = wt.drain();
        assert!(first.contains("m-whole") && !first.contains("m-torn"), "{first}");

        std::io::Write::write_all(&mut log, b"\"body\":\"b\"}\n").unwrap();
        let second = wt.drain();
        assert!(second.contains("m-torn") && !second.contains("m-whole"), "{second}");
    }

    /// A cursor past the end means the log was replaced, so everything in it is
    /// new. Without the reset the channel would stay silent until the new log
    /// grew past the old position.
    #[test]
    fn stop_hook_rereads_a_log_that_was_replaced() {
        let wt = HookedWorktree::new("cursor-replaced");
        wt.session_start();
        wt.push("m-1");
        wt.push("m-2");
        wt.push("m-3");
        assert!(wt.drain().contains("m-3"));

        std::fs::remove_file(wt.msgs("feat-x.log")).unwrap();
        wt.push("m-fresh");
        assert!(wt.drain().contains("m-fresh"));
    }

    /// A lost cursor can't bring back old directives: `shelbi message` only
    /// appends once SessionStart has run, so a log with no cursor is history.
    #[test]
    fn stop_hook_without_a_cursor_seeds_past_history() {
        let wt = HookedWorktree::new("cursor-missing");
        wt.push("m-old");
        assert_eq!(wt.drain(), "");
        wt.push("m-new");
        let out = wt.drain();
        assert!(out.contains("m-new") && !out.contains("m-old"), "{out}");
    }

    /// The cursor uses the polling contract's format, so a task that switches
    /// runner keeps its place in either direction: a line a polling runner has
    /// read isn't injected again.
    #[test]
    fn stop_hook_shares_the_polling_runners_cursor() {
        let wt = HookedWorktree::new("cursor-polling");
        wt.push("m-polled");
        std::fs::write(wt.msgs("feat-x.cursor"), "2\n").unwrap();
        wt.session_start();
        wt.push("m-next");
        let out = wt.drain();
        assert!(out.contains("m-next") && !out.contains("m-polled"), "{out}");
    }

    /// A hook killed before it advances the cursor delivers the batch again
    /// instead of losing it: there's nothing to lose it in, since reading doesn't
    /// move or delete anything.
    #[test]
    fn stop_hook_reads_without_consuming_until_it_advances() {
        let wt = HookedWorktree::new("cursor-crash");
        wt.session_start();
        let before = std::fs::read_to_string(wt.msgs("feat-x.cursor")).unwrap();
        wt.push("m-1");
        assert!(wt.drain().contains("m-1"));
        // Rewind to the state a kill before the advance leaves behind.
        std::fs::write(wt.msgs("feat-x.cursor"), before).unwrap();
        assert!(wt.drain().contains("m-1"));
    }

    /// The beacon names the session, the first non-shell ancestor, not the `sh`
    /// wrapper or the hook. So it reads as live for as long as the session runs
    /// after the hook has exited, and the hook leaves no background process.
    // The beacon walks the process tree with `ps`, whose MSYS pids are not Windows pids.
    #[cfg(unix)]
    #[test]
    fn session_start_hook_beacon_names_the_session_and_starts_nothing() {
        let wt = HookedWorktree::new("beacon-session");
        let mut session = std::process::Command::new("perl")
            .arg("-e")
            .arg(r#"system("sh", ".shelbi/hooks/session-start.sh"); sleep 60"#)
            .env("TASK_ID", "feat-x")
            .current_dir(&wt.worktree)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn stand-in session");

        let beacon = wt.msgs("feat-x.session");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !beacon.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let line = std::fs::read_to_string(&beacon).unwrap();
        let (pid, started) = line.trim().split_once(' ').expect("pid and start time");
        assert_eq!(pid, session.id().to_string(), "beacon: {line}");
        assert!(!started.is_empty(), "beacon: {line}");

        let body = std::fs::read_to_string(wt.worktree.join(".shelbi/hooks/session-start.sh"))
            .unwrap();
        assert!(!body.contains("tail -f"), "no background relay");
        assert!(
            !body.lines().any(|l| l.trim_end().ends_with('&')),
            "the hook must start nothing in the background"
        );

        let _ = session.kill();
        let _ = session.wait();
    }

    /// Dispatch resets the beacon so an old session can't vouch for a new launch:
    /// hooks runners start with none, and polling runners record that they poll.
    #[test]
    fn dispatch_resets_the_session_beacon_for_the_channel() {
        let wt = HookedWorktree::new("beacon-reset");
        let beacon = wt.msgs("feat-x.session");

        std::fs::write(&beacon, "123 stale\n").unwrap();
        reset_session_reports(
            &Host::Local,
            &wt.worktree,
            "feat-x",
            shelbi_agent::MessageChannel::Polling,
        );
        assert_eq!(std::fs::read_to_string(&beacon).unwrap(), "polling\n");

        reset_session_reports(
            &Host::Local,
            &wt.worktree,
            "feat-x",
            shelbi_agent::MessageChannel::Hooks,
        );
        assert!(!beacon.exists());
    }

    /// End-to-end proof that the `Stop` hook actually delivers an ack — the
    /// heart of the "0 acks for 12" bug. We seed `<task>.log` with two
    /// message lines (as `shelbi message` writes them), point the hook at a
    /// real Unix hub socket, run the deployed `stop.sh`, and assert that (a) it
    /// injects the drained bodies as a `<system-reminder>` on stdout and (b) a
    /// `message-ack` lands on the socket for *each* msg_id. The ack path must
    /// not depend on `jq` — the regression that silently dropped every ack on
    /// hosts without it — so this test also guards that extraction path.
    // The hook acks with `nc -U` or python3's AF_UNIX, neither of which a
    // Windows sh has.
    #[cfg(unix)]
    #[test]
    fn deployed_stop_hook_drains_and_acks_over_hub_socket() {
        use std::io::Read;
        use shelbi_core::platform::ipc::UnixListener;

        let tmp = std::env::temp_dir().join(format!(
            "shelbi-stop-ack-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        deploy_runner_hooks(&Host::Local, &worktree).unwrap();

        // Seed the log with two pushed messages and a cursor before them.
        let msgs = worktree.join(".shelbi/messages");
        std::fs::create_dir_all(&msgs).unwrap();
        std::fs::write(msgs.join("feat-x.cursor"), "1\n").unwrap();
        std::fs::write(
            msgs.join("feat-x.log"),
            "{\"msg_id\":\"m-1\",\"ts\":\"2026-08-04T00:00:00Z\",\"kind\":\"directive\",\"body\":\"one\"}\n\
             {\"msg_id\":\"m-2\",\"ts\":\"2026-08-04T00:00:01Z\",\"kind\":\"context\",\"body\":\"two\"}\n",
        )
        .unwrap();

        // A real Unix hub socket in a short tmp path (Unix socket paths are
        // length-capped, so keep it out of the deep worktree path).
        let sock = std::env::temp_dir().join(format!(
            "shelbi-stop-ack-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = UnixListener::bind(&sock).unwrap();
        // The acceptor is bounded on every blocking point so a regression
        // (ack never sent, or a peer that doesn't half-close its write side)
        // fails this test fast instead of hanging the CI runner indefinitely.
        listener.set_nonblocking(true).unwrap();
        let acceptor = std::thread::spawn(move || {
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut received = Vec::new();
            // Accept exactly the two acks the hook sends (one connection each),
            // giving up at the deadline rather than blocking on accept() forever.
            while received.len() < 2 && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        // Bound the read too: with a proper half-close (nc -N /
                        // python shutdown) EOF arrives promptly; the timeout only
                        // backstops a peer that never closes its write side.
                        conn.set_nonblocking(false).ok();
                        conn.set_read_timeout(Some(crate::TEST_WAIT))
                            .ok();
                        let mut buf = String::new();
                        let _ = conn.read_to_string(&mut buf);
                        received.push(buf);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
            received
        });

        let out = hook_command(".shelbi/hooks/stop.sh")
            .env("TASK_ID", "feat-x")
            .env("PROJECT", "demoproj")
            .env("SHELBI_HUB_ADDR", format!("unix:{}", sock.display()))
            .env_remove("SHELBI_HUB_SOCK")
            .current_dir(&worktree)
            .output()
            .expect("run stop hook");
        assert!(out.status.success(), "stop hook failed: {:?}", out.status);

        // (a) The drained bodies are injected as a system-reminder.
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("<system-reminder>New orchestrator messages:"),
            "drain reminder missing: {stdout}"
        );
        assert!(stdout.contains("\"msg_id\":\"m-1\"") && stdout.contains("\"msg_id\":\"m-2\""));

        // (b) An ack landed on the socket for each msg_id.
        let acks = acceptor.join().unwrap();
        assert_eq!(
            acks.len(),
            2,
            "expected 2 acks before the deadline, got {} (ack never sent or \
             connection never closed?)",
            acks.len()
        );
        let received = acks.join("");
        assert!(
            received.contains("\"verb\":\"message-ack\"")
                && received.contains("\"project\":\"demoproj\"")
                && received.contains("\"task_id\":\"feat-x\""),
            "ack payload malformed: {received}"
        );
        assert!(
            received.contains("\"msg_id\":\"m-1\"") && received.contains("\"msg_id\":\"m-2\""),
            "both msg_ids must be acked: {received}"
        );

        // The cursor moved past both, and the log itself is untouched.
        assert_eq!(
            std::fs::read_to_string(msgs.join("feat-x.cursor")).unwrap(),
            "3\n"
        );
        assert_eq!(
            std::fs::read_to_string(msgs.join("feat-x.log")).unwrap().lines().count(),
            2
        );

        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn agent_test_tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-agent-deploy-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn deploy_agent_instructions_writes_to_claude_dir() {
        // The runner's --append-system-prompt sources from this file; the
        // spawn path's job is to put the agent's instructions.md there
        // verbatim. Pin the destination path so a refactor that moves the
        // deploy footprint can't silently break the runner's loader.
        let tmp = agent_test_tmpdir("instructions");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let body = "# Developer Agent\n\nYou are the developer.\n";

        deploy_agent_instructions(&Host::Local, &worktree, body).unwrap();
        let dest = worktree.join(".claude/agent-instructions.md");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), body);

        // Idempotent — a dispatch on the same workspace overwrites with
        // the new agent's body (e.g. developer → orchestrator).
        let new_body = "# Orchestrator Agent\n";
        deploy_agent_instructions(&Host::Local, &worktree, new_body).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), new_body);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_agent_skills_mirrors_source_and_creates_empty_dir_when_no_src() {
        let tmp = agent_test_tmpdir("skills-empty");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        // First case: source skills dir doesn't exist on disk at all.
        // Refresh must still leave `.claude/skills/` in place (empty) so
        // the runner's loader doesn't trip on a missing path.
        let missing_src = tmp.join("agent-with-no-skills/skills");
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &missing_src).unwrap();
        let dest = worktree.join(".claude/skills");
        assert!(dest.is_dir(), "skills dest must exist even with no source");
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);

        // Second case: source has files — they should appear at the dest.
        let src = tmp.join("agent-with-skills/skills");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("greet.md"), "say hi\n").unwrap();
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("nested/inner.md"), "inner skill\n").unwrap();
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &src).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("greet.md")).unwrap(),
            "say hi\n",
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("nested/inner.md")).unwrap(),
            "inner skill\n",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refresh_agent_skills_clears_carryover_from_previous_dispatch() {
        // The "different agent on the same workspace" scenario: dispatch
        // A leaves `.claude/skills/a-tool.md`; dispatch B (different
        // agent) must not see A's leftovers. The refresh contract is
        // "destination reflects current source, period."
        let tmp = agent_test_tmpdir("skills-clear");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        // Dispatch A.
        let agent_a_skills = tmp.join("agent-a/skills");
        std::fs::create_dir_all(&agent_a_skills).unwrap();
        std::fs::write(agent_a_skills.join("a-tool.md"), "agent A skill\n").unwrap();
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &agent_a_skills).unwrap();
        let dest = worktree.join(".claude/skills");
        assert!(dest.join("a-tool.md").exists());

        // Dispatch B with different skills — A's file must be gone.
        let agent_b_skills = tmp.join("agent-b/skills");
        std::fs::create_dir_all(&agent_b_skills).unwrap();
        std::fs::write(agent_b_skills.join("b-tool.md"), "agent B skill\n").unwrap();
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &agent_b_skills).unwrap();
        assert!(
            !dest.join("a-tool.md").exists(),
            "agent A's skill must be cleared on dispatch B"
        );
        assert!(dest.join("b-tool.md").exists(), "agent B's skill missing");

        // Dispatch C with no skills at all (or back to A's empty agent)
        // — the dest must be empty afterwards.
        let agent_c_skills = tmp.join("agent-c/skills");
        std::fs::create_dir_all(&agent_c_skills).unwrap();
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &agent_c_skills).unwrap();
        assert!(dest.is_dir(), "skills dir must persist (just empty)");
        assert_eq!(
            std::fs::read_dir(&dest).unwrap().count(),
            0,
            "skills dir must be empty after dispatch C",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn git_on_path() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn git_in(repo: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git run")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn git_status_porcelain(repo: &Path) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["status", "--porcelain"])
            .output()
            .expect("git status");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_git_repo(repo: &Path) {
        std::fs::create_dir_all(repo).unwrap();
        git_in(repo, &["init", "-q"]);
        git_in(repo, &["config", "user.email", "t@t.co"]);
        git_in(repo, &["config", "user.name", "t"]);
    }

    /// Core acceptance: a user's pre-existing `.claude/skills/<user-skill>/`
    /// and other `.claude/` content survive one-or-more dispatches untouched,
    /// while Shelbi's own skill is mounted (as a symlink), functions, and never
    /// dirties `git status`.
    #[test]
    fn refresh_agent_skills_preserves_user_content_and_hides_shelbi_mounts() {
        if !git_on_path() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let tmp = agent_test_tmpdir("skills-preserve");
        let repo = tmp.join("repo");
        init_git_repo(&repo);
        // User-authored, git-tracked skill + an unrelated user file under
        // `.claude/` that Shelbi doesn't own.
        std::fs::create_dir_all(repo.join(".claude/skills/my-skill")).unwrap();
        std::fs::write(repo.join(".claude/skills/my-skill/SKILL.md"), "user skill\n").unwrap();
        std::fs::create_dir_all(repo.join(".claude/hooks")).unwrap();
        std::fs::write(repo.join(".claude/hooks/user-hook.sh"), "echo hi\n").unwrap();
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-qm", "user content"]);

        // Shelbi source skill.
        let src = tmp.join("agent/skills");
        std::fs::create_dir_all(src.join("update-shelbi-configuration")).unwrap();
        std::fs::write(
            src.join("update-shelbi-configuration/SKILL.md"),
            "shelbi skill\n",
        )
        .unwrap();

        // Two back-to-back dispatches — idempotent, non-destructive.
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&repo), &src).unwrap();
        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&repo), &src).unwrap();

        // User content survives byte-for-byte.
        assert_eq!(
            std::fs::read_to_string(repo.join(".claude/skills/my-skill/SKILL.md")).unwrap(),
            "user skill\n",
            "user skill must survive dispatch untouched",
        );
        assert_eq!(
            std::fs::read_to_string(repo.join(".claude/hooks/user-hook.sh")).unwrap(),
            "echo hi\n",
            "unrelated user .claude content must survive",
        );
        // Shelbi's skill is mounted, readable, and a symlink into the source
        // (a copy on Windows, see `mount_skill_entry`).
        let mounted = repo.join(".claude/skills/update-shelbi-configuration");
        assert_eq!(
            std::fs::read_to_string(mounted.join("SKILL.md")).unwrap(),
            "shelbi skill\n",
        );
        #[cfg(unix)]
        assert!(
            mounted.symlink_metadata().unwrap().file_type().is_symlink(),
            "Shelbi's mount must be a symlink",
        );
        // Nothing Shelbi placed shows up in `git status`.
        let status = git_status_porcelain(&repo);
        assert!(
            status.trim().is_empty(),
            "worktree must be clean after dispatch; got:\n{status}",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Collision with a git-tracked user skill of the same name: Shelbi never
    /// overwrites the tracked copy on disk (that would destroy/dirty it); the
    /// user's version stays, and the tree stays clean.
    #[test]
    fn refresh_agent_skills_never_clobbers_git_tracked_collision() {
        if !git_on_path() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let tmp = agent_test_tmpdir("skills-collide-tracked");
        let repo = tmp.join("repo");
        init_git_repo(&repo);
        std::fs::create_dir_all(repo.join(".claude/skills/shared")).unwrap();
        std::fs::write(repo.join(".claude/skills/shared/SKILL.md"), "USER\n").unwrap();
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-qm", "user shared skill"]);

        let src = tmp.join("agent/skills");
        std::fs::create_dir_all(src.join("shared")).unwrap();
        std::fs::write(src.join("shared/SKILL.md"), "SHELBI\n").unwrap();

        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&repo), &src).unwrap();

        let target = repo.join(".claude/skills/shared/SKILL.md");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "USER\n",
            "Shelbi must not overwrite a git-tracked user skill",
        );
        assert!(
            !repo
                .join(".claude/skills/shared")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink(),
            "the tracked user dir must remain a real dir, not a Shelbi symlink",
        );
        assert!(
            git_status_porcelain(&repo).trim().is_empty(),
            "tracked-collision path must not dirty the tree",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Collision with an *untracked* pre-existing entry: Shelbi wins for that
    /// name (mounts its symlink), since nothing git-tracked is at risk.
    #[test]
    fn refresh_agent_skills_wins_over_untracked_collision() {
        let tmp = agent_test_tmpdir("skills-collide-untracked");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(worktree.join(".claude/skills/shared")).unwrap();
        std::fs::write(
            worktree.join(".claude/skills/shared/SKILL.md"),
            "stray\n",
        )
        .unwrap();

        let src = tmp.join("agent/skills");
        std::fs::create_dir_all(src.join("shared")).unwrap();
        std::fs::write(src.join("shared/SKILL.md"), "SHELBI\n").unwrap();

        refresh_agent_skills(&Host::Local, AgentDir::Checkout(&worktree), &src).unwrap();

        let mounted = worktree.join(".claude/skills/shared");
        // A copy on Windows (see `mount_skill_entry`); its content is checked below.
        #[cfg(unix)]
        assert!(
            mounted.symlink_metadata().unwrap().file_type().is_symlink(),
            "Shelbi wins over an untracked collision via its symlink mount",
        );
        assert_eq!(
            std::fs::read_to_string(mounted.join("SKILL.md")).unwrap(),
            "SHELBI\n",
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Where a skill is copied (Windows), one that can't be copied whole leaves
    /// nothing behind: in a No Git project's folder, part of one would read as
    /// the user's own from then on.
    #[cfg(unix)] // the source that can't be read is a dangling link
    #[test]
    fn a_skill_copy_that_fails_partway_leaves_nothing() {
        let tmp = agent_test_tmpdir("skills-copy-fails");
        let src = tmp.join("skills/extra");
        std::fs::create_dir_all(src.join("scripts")).unwrap();
        std::fs::write(src.join("SKILL.md"), "an agent skill\n").unwrap();
        std::fs::write(src.join("scripts/run.sh"), "echo hi\n").unwrap();
        let dest = tmp.join("folder/extra");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();

        copy_skill_local(&src, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("scripts/run.sh")).unwrap(), "echo hi\n");
        std::fs::remove_dir_all(&dest).unwrap();

        std::os::unix::fs::symlink(tmp.join("nowhere"), src.join("broken")).unwrap();
        copy_skill_local(&src, &dest).unwrap_err();
        assert!(dest.symlink_metadata().is_err(), "part of the skill is left");
        assert!(src.join("SKILL.md").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The worker identity the remote-launch tests name.
    const TEST_IDENTITY: LaunchIdentity<'static> = LaunchIdentity {
        project: "demo",
        workspace: "alpha",
        task_id: "t-7",
        agent: Some("developer"),
        hub_identity: None,
    };

    /// A session's environment as a launcher started inside project
    /// `spritemachine`'s pane would hand it on (`worker-env-stale-shelbi-project`).
    fn leaked_env(shell: &str) -> std::collections::BTreeMap<String, String> {
        let mut env = std::collections::BTreeMap::new();
        for key in ["PATH", "HOME", "USER"] {
            if let Ok(v) = std::env::var(key) {
                env.insert(key.to_string(), v);
            }
        }
        env.insert("SHELL".into(), shell.into());
        env.insert("SHELBI_PROJECT".into(), "spritemachine".into());
        env.insert("SHELBI_SESSION".into(), "shelbi-spritemachine".into());
        env.insert("SHELBI_WORKSPACE".into(), "charlie".into());
        env.insert("PROJECT".into(), "spritemachine".into());
        env.insert("TASK_ID".into(), "sm-task".into());
        env
    }

    /// Run `line` under `sh -c` with exactly `env`, returning the `KEY=VALUE`
    /// lines the launched `env` printed.
    fn run_launch_line(line: &str, env: &std::collections::BTreeMap<String, String>) -> String {
        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(line)
            .env_clear()
            .envs(env)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run launch line");
        assert!(out.status.success(), "launch failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn env_var<'a>(env: &'a str, key: &str) -> Option<&'a str> {
        env.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
    }

    #[test]
    fn identity_prefix_names_the_workers_own_project_and_session() {
        assert_eq!(
            TEST_IDENTITY.env_prefix(),
            "TASK_ID=t-7 PROJECT=demo SHELBI_PROJECT=demo SHELBI_SESSION=shelbi-demo \
             SHELBI_WORKSPACE=alpha SHELBI_AGENT=developer "
        );
        let bare = LaunchIdentity { agent: None, ..TEST_IDENTITY };
        assert!(!bare.env_prefix().contains("SHELBI_AGENT"));
        // Values are shell-escaped.
        let odd = LaunchIdentity { project: "a b", ..TEST_IDENTITY };
        assert!(odd.env_prefix().contains("SHELBI_PROJECT='a b'"), "{}", odd.env_prefix());
    }

    /// A local worker started by a daemon (or client) whose environment came
    /// from another project's pane still names its own project, session,
    /// workspace and task, whether or not the session env was scrubbed first.
    #[test]
    fn a_local_worker_launch_overrides_a_leaked_project() {
        let _g = crate::test_lock::isolated_home();
        let wt = std::env::temp_dir();
        let target = SessionTarget::slot("shelbi-demo", "alpha");
        let args = LocalDispatchArgs {
            target: &target,
            workspace: "alpha",
            worktree: &wt,
            scratch: None,
            launch: "env",
            task_id: "t-7",
            agent: Some("developer"),
            project: "demo",
            hub_sock: "/tmp/hub.sock",
            port: None,
            review_pgid_file: None,
            hub_identity: None,
        };
        let spec = args.to_session_spawn_spec();
        let line = spec.child_argv.last().unwrap();
        for scrubbed in [false, true] {
            let mut env = leaked_env("/bin/sh");
            if scrubbed {
                env = shelbi_core::build_session_env(env);
            }
            let got = run_launch_line(line, &env);
            assert_eq!(env_var(&got, "SHELBI_PROJECT"), Some("demo"), "{got}");
            assert_eq!(env_var(&got, "PROJECT"), Some("demo"), "{got}");
            assert_eq!(env_var(&got, "SHELBI_SESSION"), Some("shelbi-demo"), "{got}");
            assert_eq!(env_var(&got, "SHELBI_WORKSPACE"), Some("alpha"), "{got}");
            assert_eq!(env_var(&got, "TASK_ID"), Some("t-7"), "{got}");
            assert_eq!(env_var(&got, "SHELBI_AGENT"), Some("developer"), "{got}");
        }
    }

    /// The launch line names the file the session's identity is in, never the
    /// identity, and leaves no file behind.
    #[test]
    fn a_launch_line_reads_the_hub_identity_from_its_file_once() {
        let _g = crate::test_lock::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a workspace/.shelbi/hub-identity");
        crate::takeover::write_private(&Host::Local, &file, "shelbi-id-0123").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let identity = LaunchIdentity { hub_identity: Some(&file), ..TEST_IDENTITY };
        let line = remote_cd_launch(&Host::Ssh { host: "testhost".into() }, None, &identity, dir.path(), "env", None);
        assert!(!line.contains("0123"), "{line}");
        let got = run_launch_line(&line, &leaked_env("/bin/sh"));
        assert_eq!(env_var(&got, "SHELBI_HUB_IDENTITY"), Some("shelbi-id-0123"), "{got}");
        assert_eq!(env_var(&got, "SHELBI_WORKSPACE"), Some("alpha"), "{got}");
        assert!(!file.exists());
    }

    /// `$SHELL` set to `shell` until dropped. The caller holds the test lock.
    struct HubShell(Option<std::ffi::OsString>);

    impl HubShell {
        fn set(shell: &str) -> Self {
            let previous = std::env::var_os("SHELL");
            std::env::set_var("SHELL", shell);
            Self(previous)
        }
    }

    impl Drop for HubShell {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("SHELL", v),
                None => std::env::remove_var("SHELL"),
            }
        }
    }

    /// A remote session starts under the shell its own machine has, and
    /// `/bin/sh` when that isn't known, never the hub's
    /// (`remote-worker-shell`).
    // Unix only: Windows runs a worker under Git's `sh.exe` whatever `$SHELL` says (`local_login_shell`), and the far shell is a `#!/bin/sh` stub.
    #[cfg(unix)]
    #[test]
    fn a_remote_worker_runs_under_the_remote_users_login_shell() {
        let _g = crate::test_lock::isolated_home();
        let _hub = HubShell::set("/hub-only/fish");
        let wt = std::env::temp_dir();
        let host = Host::Ssh { host: "testhost".into() };
        let line = remote_cd_launch(&host, None, &TEST_IDENTITY, &wt, "env", None);
        let spec = crate::remote_session::remote_launch_spec("w-alpha/ws/agent".into(), wt, None, line);

        let far = tempfile::tempdir().unwrap();
        let far_shell = far.path().join("far shell");
        shelbi_state::test_support::write_executable(
            &far_shell,
            "#!/bin/sh\n[ \"$1\" = -lc ] || exit 9\nRAN_UNDER=far exec /bin/sh \"$@\"\n",
        );
        let run = |shell: Option<&str>| {
            let mut cmd = std::process::Command::new(&spec.child_argv[0]);
            cmd.args(&spec.child_argv[1..]).env_clear().env("PATH", "/usr/bin:/bin").stdin(std::process::Stdio::null());
            if let Some(shell) = shell {
                cmd.env("SHELL", shell);
            }
            let out = cmd.output().expect("a shell every machine has");
            assert!(out.status.success(), "{:?}: {}", spec.child_argv, String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let got = run(far_shell.to_str());
        assert_eq!(env_var(&got, "RAN_UNDER"), Some("far"), "{got}");
        assert_eq!(env_var(&got, "SHELBI_WORKSPACE"), Some("alpha"), "{got}");
        for unknown in [None, Some("")] {
            let got = run(unknown);
            assert_eq!(env_var(&got, "SHELBI_WORKSPACE"), Some("alpha"), "{got}");
        }
    }

    // Unix only: Windows runs a worker under Git's `sh.exe` whatever `$SHELL` says (`local_login_shell`), and the far shell is a `#!/bin/sh` stub.
    #[cfg(unix)]
    #[test]
    fn a_local_worker_runs_under_the_hubs_shell() {
        let _g = crate::test_lock::isolated_home();
        let _hub = HubShell::set("/opt/homebrew/bin/fish");
        let wt = std::env::temp_dir();
        let target = SessionTarget::slot("shelbi-demo", "alpha");
        let spec = LocalDispatchArgs {
            target: &target,
            workspace: "alpha",
            worktree: &wt,
            scratch: None,
            launch: "claude",
            task_id: "t-7",
            agent: None,
            project: "demo",
            hub_sock: "/tmp/hub.sock",
            port: None,
            review_pgid_file: None,
            hub_identity: None,
        }
        .to_session_spawn_spec();
        assert_eq!(spec.child_argv[..2], ["/opt/homebrew/bin/fish", "-lc"]);
        assert!(spec.child_argv[2].ends_with(" exec /opt/homebrew/bin/fish -lc claude"), "{:?}", spec.child_argv);
    }

    /// A machine nobody can look at, which takes every launch.
    #[derive(Default)]
    struct LaunchSeam(std::sync::Mutex<Vec<Vec<String>>>);

    impl crate::remote_session::RemoteSsh for LaunchSeam {
        fn launch(&self, _: &Host, _: &str, spec: &shelbi_session::SpawnSpec) -> Result<()> {
            self.0.lock().unwrap().push(spec.child_argv.clone());
            Ok(())
        }
        fn open_relay(
            &self,
            _: &Host,
            _: &str,
        ) -> std::result::Result<crate::remote_session::RelayHandle, shelbi_ssh::failure::ConnectionFailure> {
            Err(Error::Other("no relay (test)".into()).into())
        }
    }

    /// The shell `shelbi open` starts in an idle remote workspace is that
    /// machine's too.
    #[test]
    fn a_shell_in_an_idle_remote_workspace_is_the_remote_users() {
        let _g = crate::test_lock::isolated_home();
        let _hub = HubShell::set("/hub-only/fish");
        let yaml = "name: demo\nrepo: /w\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                    agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                    machines:\n  - { name: box, kind: ssh, host: shellbox, work_dir: /w }\n\
                    workspaces:\n  - { name: alpha, machine: box, runner: claude }\n";
        let home = shelbi_state::shelbi_home().unwrap();
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::fs::write(home.join("projects/demo.yaml"), yaml).unwrap();
        let project = shelbi_state::load_project("demo").unwrap();

        let seam = std::sync::Arc::new(LaunchSeam::default());
        crate::remote_session::set_test_seam(Some(seam.clone()));
        let opened = open_user_shell(&project, &project.workspaces[0]);
        crate::remote_session::set_test_seam(None);
        opened.unwrap();
        let launched = seam.0.lock().unwrap();
        let [argv] = &launched[..] else { panic!("one launch: {launched:?}") };
        assert_eq!(argv[..2], ["/bin/sh", "-c"]);
        assert!(argv[2].ends_with("; exec \"${SHELL:-/bin/sh}\" -l"), "{argv:?}");
    }

    /// A remote (devbox) worker gets the same explicit identity as a local one.
    #[test]
    fn a_remote_worker_launch_names_its_own_project() {
        let _g = crate::test_lock::isolated_home();
        std::env::remove_var("SHELBI_REMOTE_HUB_SOCK");
        let wt = std::env::temp_dir();
        let line = remote_cd_launch(
            &Host::Ssh {
                host: "testhost".into(),
            },
            None,
            &TEST_IDENTITY,
            &wt,
            "env",
            None,
        );
        let exec_at = line.find("exec ").unwrap();
        for var in ["SHELBI_PROJECT=demo", "SHELBI_SESSION=shelbi-demo", "SHELBI_WORKSPACE=alpha", "TASK_ID=t-7"] {
            let at = line.find(var).unwrap_or_else(|| panic!("{var} missing: {line}"));
            assert!(at < exec_at, "{var} must come BEFORE exec: {line}");
        }
        let got = run_launch_line(&line, &leaked_env("/bin/sh"));
        assert_eq!(env_var(&got, "SHELBI_PROJECT"), Some("demo"), "{got}");
        assert_eq!(env_var(&got, "PROJECT"), Some("demo"), "{got}");
        assert_eq!(env_var(&got, "SHELBI_SESSION"), Some("shelbi-demo"), "{got}");
        assert_eq!(env_var(&got, "SHELBI_WORKSPACE"), Some("alpha"), "{got}");
    }

    /// Phase 5 acceptance criterion: the line we send into a remote
    /// pane sets `SHELBI_HUB_SOCK` so the agent can write
    /// worker→hub events through the SSH-reverse-forwarded socket.
    /// The default landing path is `/tmp/shelbi-hub-<uid>.sock`.
    #[test]
    fn remote_cd_launch_prefixes_exec_with_hub_socket_env_var() {
        let _g = crate::test_lock::isolated_home();
        std::env::remove_var("SHELBI_REMOTE_HUB_SOCK");
        let wt = PathBuf::from("/work/myapp/.shelbi/wt/bob");
        let line = remote_cd_launch(
            &Host::Ssh {
                host: "testhost".into(),
            },
            None,
            &TEST_IDENTITY,
            &wt,
            "claude --permission-mode auto",
            None,
        );
        let expected = shelbi_state::remote_hub_socket_path();
        assert!(
            line.contains(&format!("SHELBI_HUB_SOCK={}", expected.display())),
            "expected default socket path in: {line}"
        );
        // No PORT on the dev path.
        assert!(
            !line.contains("PORT="),
            "dev path must not inject PORT: {line}"
        );
        // Must scope to the exec'd shell, not the surrounding tmux
        // pane — otherwise the `$SHELL -lc` env-strip drops it before
        // claude inherits it.
        let env_at = line.find("SHELBI_HUB_SOCK=").unwrap();
        let exec_at = line.find("exec ").unwrap();
        assert!(
            env_at < exec_at,
            "SHELBI_HUB_SOCK must come BEFORE exec: {line}"
        );
        assert!(
            line.starts_with("cd "),
            "still cd's into the worktree: {line}"
        );
        assert!(line.contains("LANG=C.UTF-8"), "LANG fix preserved: {line}");
        // Remote worker panes are Shelbi-managed contexts too, so they carry
        // the commit-guard marker ahead of the exec'd shell.
        let marker_at = line
            .find("SHELBI_MANAGED_CONTEXT=1")
            .expect("managed-context marker present");
        assert!(
            marker_at < exec_at,
            "SHELBI_MANAGED_CONTEXT must come BEFORE exec: {line}"
        );
    }

    /// `$SHELBI_REMOTE_HUB_SOCK` is the hub-side override knob (per
    /// [`shelbi_state::remote_hub_socket_path`]) — if a user retargets
    /// the reverse forward, the env var injected into the remote pane
    /// must follow.
    #[test]
    fn remote_cd_launch_honors_remote_hub_socket_path_override() {
        let _g = crate::test_lock::isolated_home();
        std::env::set_var("SHELBI_REMOTE_HUB_SOCK", "/run/user/1000/shelbi.sock");
        let wt = PathBuf::from("/work/myapp/.shelbi/wt/bob");
        let line = remote_cd_launch(
            &Host::Ssh {
                host: "testhost".into(),
            },
            None,
            &TEST_IDENTITY,
            &wt,
            "claude",
            None,
        );
        assert!(
            line.contains("SHELBI_HUB_SOCK=/run/user/1000/shelbi.sock"),
            "override not honored: {line}"
        );
        std::env::remove_var("SHELBI_REMOTE_HUB_SOCK");
    }

    /// A TCP-fallback host (Tailscale SSH) gets `SHELBI_HUB_ADDR=tcp:…` and
    /// NO `SHELBI_HUB_SOCK` — there is no usable Unix landing socket there.
    /// A Unix-forward host keeps both (the legacy socket path plus the
    /// scheme-tagged addr) so existing worker snippets are unaffected.
    #[test]
    fn remote_hub_env_prefix_switches_on_persisted_forward_mode() {
        let _g = crate::test_lock::acquire();
        let home =
            std::env::temp_dir().join(format!("shelbi-fwd-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        std::env::remove_var("SHELBI_REMOTE_HUB_SOCK");
        // The pin below clears a record, which emits an event. Keep it off a
        // worker pane's live hub.
        std::env::remove_var("SHELBI_HUB_SOCK");

        // Default host (no persisted decision) → Unix: both vars present.
        let unix = remote_hub_env_prefix(
            &Host::Ssh {
                host: "plainbox".into(),
            },
            None,
        );
        assert!(
            unix.contains("SHELBI_HUB_ADDR=unix:"),
            "unix host must carry a unix: addr: {unix}"
        );
        assert!(
            unix.contains("SHELBI_HUB_SOCK="),
            "unix host must keep the legacy socket var: {unix}"
        );

        // Persist a TCP decision for a Tailscale-SSH host.
        shelbi_state::save_host_forward(
            "tsbox",
            Some(shelbi_state::HostForward {
                mode: shelbi_core::ForwardMode::Tcp,
                port: Some(47102),
            }),
        )
        .unwrap();
        let tsbox = Host::Ssh {
            host: "tsbox".into(),
        };
        let tcp = remote_hub_env_prefix(&tsbox, None);
        assert!(
            tcp.contains("SHELBI_HUB_ADDR=tcp:127.0.0.1:47102"),
            "tcp host must carry the loopback addr: {tcp}"
        );
        assert!(
            !tcp.contains("SHELBI_HUB_SOCK="),
            "tcp host must NOT set a Unix socket var: {tcp}"
        );

        // A later `forward: unix` pin beats the earlier TCP fallback.
        let pinned = remote_hub_env_prefix(&tsbox, Some(shelbi_core::ForwardMode::Unix));
        assert!(
            pinned.contains("SHELBI_HUB_ADDR=unix:") && pinned.contains("SHELBI_HUB_SOCK="),
            "a unix pin must give a unix endpoint despite the tcp record: {pinned}"
        );
        // ...and clears the record, so nothing else keeps reading it as TCP.
        assert_eq!(shelbi_state::load_host_forward("tsbox"), None);

        // Local host has no reverse forward at all → empty prefix.
        assert_eq!(remote_hub_env_prefix(&Host::Local, None), "");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A dispatch with an explicit `PORT` injects it into the remote pane's
    /// exec env, scoped before `exec` (so the `$SHELL -lc` env-strip doesn't
    /// drop it), alongside the hub socket.
    #[test]
    fn remote_cd_launch_injects_port_when_provided() {
        let _g = crate::test_lock::isolated_home();
        std::env::remove_var("SHELBI_REMOTE_HUB_SOCK");
        let wt = PathBuf::from("/work/myapp/.shelbi/wt/slot-1");
        let line = remote_cd_launch(
            &Host::Ssh {
                host: "testhost".into(),
            },
            None,
            &TEST_IDENTITY,
            &wt,
            "claude",
            Some(3010),
        );
        assert!(line.contains("PORT=3010"), "expected PORT in: {line}");
        let port_at = line.find("PORT=3010").unwrap();
        let exec_at = line.find("exec ").unwrap();
        assert!(port_at < exec_at, "PORT must come BEFORE exec: {line}");
    }

    /// Hub-side fixture: lays out `<SHELBI_HOME>/projects/<p>/agents/
    /// <developer,orchestrator>/{instructions.md,skills/}` so the
    /// deploy_agent_context happy path has something real to read from.
    fn install_default_agents_under_home(home: &Path, project: &str) {
        let dev = home.join(format!("projects/{project}/agents/developer"));
        let orch = home.join(format!("projects/{project}/agents/orchestrator"));
        std::fs::create_dir_all(dev.join("skills")).unwrap();
        std::fs::create_dir_all(orch.join("skills")).unwrap();
        std::fs::write(dev.join("instructions.md"), "# developer\nfix the bug\n").unwrap();
        std::fs::write(orch.join("instructions.md"), "# orchestrator\ncoordinate\n").unwrap();
        // One skill on the developer to prove mounting carries content.
        std::fs::write(dev.join("skills/debug.md"), "# skill: debug\n").unwrap();
    }

    /// Phase 7: when the dispatch resolves to an agent that ships a
    /// per-role `agents/<role>/settings.json`, that file's content is
    /// preferred over the project-wide workspace-settings template.
    /// This is what carries the SessionStart + Stop message hooks
    /// onto the worktree's Claude Code session.
    #[test]
    fn render_workspace_settings_prefers_per_role_when_present() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("render-prefer-role");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "myapp");

        // Per-role settings.json with a unique marker.
        let role_settings = home.join("projects/myapp/agents/developer/settings.json");
        std::fs::write(&role_settings, r#"{"_marker":"from-developer-role"}"#).unwrap();

        let project = fixture_project();
        let rendered =
            render_workspace_settings_preferring_agent(&project, Some("developer")).unwrap();
        assert!(
            rendered.contains("from-developer-role"),
            "per-role settings should win: {rendered}",
        );

        // Without an agent name → project-wide template fallback. The
        // shipped default contains the Phase 7 SessionStart hook string.
        let rendered_fallback = render_workspace_settings_preferring_agent(&project, None).unwrap();
        assert!(
            rendered_fallback.contains("SessionStart"),
            "project-wide default must include SessionStart hook: {rendered_fallback}",
        );
        assert!(
            !rendered_fallback.contains("from-developer-role"),
            "fallback must not see the per-role marker: {rendered_fallback}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A per-role settings.json left by an older shelbi that references the
    /// pre-rename hook scripts (`.shelbi/hooks/claude.*`) is dead debris — the
    /// deployed session would fire every hook against a missing file. The
    /// dispatch-time render must discard that stale block and fall back to the
    /// current project-wide template (whose paths match the deployed scripts),
    /// so the review pane sees no `No such file or directory` hook errors.
    #[test]
    fn render_workspace_settings_discards_a_stale_per_role_block() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("render-stale-role");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "myapp");

        // Stale review settings.json pointing at the dead `claude.*` paths.
        let role_settings = home.join("projects/myapp/agents/review/settings.json");
        std::fs::create_dir_all(role_settings.parent().unwrap()).unwrap();
        std::fs::write(
            &role_settings,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":".shelbi/hooks/claude.stop"}]}]}}"#,
        )
        .unwrap();

        let project = fixture_project();
        let rendered =
            render_workspace_settings_preferring_agent(&project, Some("review")).unwrap();
        assert!(
            !rendered.contains(shelbi_state::STALE_HOOK_COMMAND_MARKER),
            "stale hook block must not be deployed: {rendered}",
        );
        // Fell back to the project-wide template (neutral `<name>.sh` hooks),
        // anchored against $CLAUDE_PROJECT_DIR so they resolve from any CWD.
        assert!(
            rendered.contains("$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh"),
            "fallback must carry the current anchored hook paths: {rendered}",
        );
        assert!(
            !rendered.contains("\".shelbi/hooks/"),
            "no relative Shelbi hook command should be deployed: {rendered}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// `{{workspace_permissions_mode}}` substitution still works for
    /// the per-role file (so a user-authored template with the legacy
    /// placeholder doesn't ship an unsubstituted literal into the
    /// deployed `.claude/settings.json`).
    #[test]
    fn render_workspace_settings_substitutes_placeholder_in_per_role_file() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("render-prefer-role-subst");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "myapp");

        let role_settings = home.join("projects/myapp/agents/developer/settings.json");
        std::fs::write(
            &role_settings,
            r#"{"permissions":{"defaultMode":"{{workspace_permissions_mode}}"}}"#,
        )
        .unwrap();

        let mut project = fixture_project();
        project.workspace_permissions_mode = Some("acceptEdits".into());
        let rendered =
            render_workspace_settings_preferring_agent(&project, Some("developer")).unwrap();
        assert!(
            rendered.contains(r#""defaultMode":"acceptEdits""#),
            "placeholder must be substituted: {rendered}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deploy_agent_context_loads_named_agent_into_worktree() {
        // The orchestrator's file-staging path: the agent's instructions.md
        // lands at `.claude/agent-instructions.md` (consumed via
        // `--append-system-prompt`) and its skills/ dir mirrors into
        // `.claude/skills/`. Worker dispatch instead calls
        // `compose_and_mount_agent_context` and inlines the body (see the
        // companion test below).
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-developer");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_agent_context(&Host::Local, &worktree, "p", "developer", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();

        let instructions = worktree.join(".claude/agent-instructions.md");
        assert_eq!(
            std::fs::read_to_string(&instructions).unwrap(),
            "# developer\nfix the bug\n",
            "developer's instructions.md must land verbatim in the worktree",
        );
        let skill = worktree.join(".claude/skills/debug.md");
        assert_eq!(
            std::fs::read_to_string(&skill).unwrap(),
            "# skill: debug\n",
            "developer's skills/ contents must mirror into .claude/skills/",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compose_and_mount_agent_context_returns_body_without_staging_instructions_file() {
        // Task #1315: worker dispatch composes the agent's charter and mounts
        // its skills, but never stages `.claude/agent-instructions.md` — the
        // returned body is inlined into the startup prompt instead. Only the
        // orchestrator's `deploy_agent_context` still writes the file.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-worker-nofile");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        let composed =
            compose_and_mount_agent_context(&Host::Local, AgentDir::Checkout(&worktree), "p", "developer").unwrap();

        // The composed charter is returned for inlining.
        assert_eq!(composed, "# developer\nfix the bug\n");
        // Skills still mount.
        assert!(
            worktree.join(".claude/skills/debug.md").exists(),
            "skills must still mount for a worker",
        );
        // But no instructions file is emitted into the worktree.
        assert!(
            !worktree.join(".claude/agent-instructions.md").exists(),
            "worker dispatch must not stage .claude/agent-instructions.md",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Every agent gets Shelbi's `shelbi-docs` skill, as a real file for Claude
    /// Code (`.claude/skills/`) and Codex (`.agents/skills/`), owned by Shelbi
    /// so the next dispatch re-mounts it, and kept out of `git status`. A
    /// project skill of the reserved name is replaced, never written through.
    #[test]
    fn every_agent_gets_the_docs_skill_and_it_wins_the_reserved_name() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-docs-skill");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");
        // The developer's own skills carry one under the reserved name.
        let skills_src = shelbi_state::agent_skills_dir("p", "developer").unwrap();
        let impostor = skills_src.join("shelbi-docs");
        std::fs::create_dir_all(&impostor).unwrap();
        std::fs::write(impostor.join("SKILL.md"), "---\nname: shelbi-docs\n---\nmine\n").unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").arg("-C").arg(&worktree).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q"]);
        // A worktree an earlier Shelbi mounted the skill into under its old
        // name, `shelbi-wiki`: replaced by `shelbi-docs`, not kept beside it.
        for rel in [".claude/skills/shelbi-wiki", ".agents/skills/shelbi-wiki"] {
            std::fs::create_dir_all(worktree.join(rel)).unwrap();
            std::fs::write(worktree.join(rel).join("SKILL.md"), "---\nname: shelbi-wiki\n---\nold\n").unwrap();
        }

        let skill = crate::docs_plugin::resolve_docs_plugin().skill().to_string();
        for _ in 0..2 {
            compose_and_mount_agent_context(&Host::Local, AgentDir::Checkout(&worktree), "p", "developer").unwrap();
            for rel in [".claude/skills/shelbi-docs", ".agents/skills/shelbi-docs"] {
                let dir = worktree.join(rel);
                assert!(!dir.symlink_metadata().unwrap().file_type().is_symlink(), "{rel} is Shelbi's copy");
                assert_eq!(std::fs::read_to_string(dir.join("SKILL.md")).unwrap(), skill, "{rel}");
            }
            assert!(read_owned_skills(&Host::Local, &worktree).unwrap().iter().any(|n| n == "shelbi-docs"));
            for rel in [".claude/skills/shelbi-wiki", ".agents/skills/shelbi-wiki"] {
                assert!(!worktree.join(rel).exists(), "{rel} is gone");
            }
        }
        // The agent's own source was never written through.
        assert_eq!(
            std::fs::read_to_string(impostor.join("SKILL.md")).unwrap(),
            "---\nname: shelbi-docs\n---\nmine\n"
        );
        // Other skills still mount beside it, and none of it shows in git.
        assert!(worktree.join(".claude/skills/debug.md").exists());
        let status = git(&["status", "--porcelain", "--untracked-files=all"]);
        assert!(!status.contains("shelbi-docs"), "{status}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end at the deploy layer for a review-slot load: materializing a
    /// project's default agents and preparing the review dispatch onto a
    /// worktree composes the *Review agent's* charter (load-and-serve, no
    /// coding) and wires hooks that point at scripts that actually exist — never
    /// a `.shelbi/hooks/claude.*: No such file or directory`. This is the
    /// deterministic stand-in for the runtime review click-through: it proves
    /// the fix at the exact layer a review load touches, short of driving tmux
    /// and a real claude binary (which CI covers). Guards acceptance criteria
    /// 1 (Review agent, not developer) and 4 (no missing-file hook errors).
    #[test]
    fn review_dispatch_deploys_the_review_charter_and_live_hooks() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("review-dispatch-e2e");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // Real materialization → the actual Review charter + a per-role
        // settings.json carrying the current neutral hook paths.
        shelbi_state::materialize_default_agents("myapp").unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        // Deploy the runner hooks (the neutral scripts) + prepare the review
        // context — the same two steps the worker spawn path runs for a review
        // load. The charter is returned for inlining, not staged as a file
        // (task #1315).
        deploy_runner_hooks(&Host::Local, &worktree).unwrap();
        let instructions =
            compose_and_mount_agent_context(&Host::Local, AgentDir::Checkout(&worktree), "myapp", shelbi_state::REVIEW_AGENT)
                .unwrap();

        // The Review charter is composed — not the developer's. It serves; it
        // does not code, so this pane never rebases or opens a PR. And a worker
        // never stages the instructions file.
        assert!(
            instructions.contains("Review agent") && instructions.contains("do **not** keep coding"),
            "review dispatch must compose the Review charter: {instructions}",
        );
        assert!(
            !worktree.join(".claude/agent-instructions.md").exists(),
            "a worker review load must not stage .claude/agent-instructions.md",
        );

        // Wire the review settings block the dispatch would deploy, then assert
        // every hook command points at a script that exists on disk.
        let project = fixture_project();
        let block =
            render_workspace_settings_preferring_agent(&project, Some(shelbi_state::REVIEW_AGENT))
                .unwrap();
        wire_settings_local(&Host::Local, AgentDir::Checkout(&worktree), "review", &block).unwrap();

        let deployed =
            std::fs::read_to_string(worktree.join(".claude/settings.local.json")).unwrap();
        assert!(
            !deployed.contains(shelbi_state::STALE_HOOK_COMMAND_MARKER),
            "no dead pre-rename hook paths may be deployed: {deployed}",
        );
        // Hook commands are anchored against $CLAUDE_PROJECT_DIR so they resolve
        // even when a tool call runs with a CWD other than the worktree root
        // (e.g. after the agent `cd`s into `site/`). A relative command would
        // fire `No such file or directory` and silence the pane-state signal.
        assert!(
            deployed.contains("$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-working.sh"),
            "deployed hooks must be anchored against $CLAUDE_PROJECT_DIR: {deployed}",
        );
        assert!(
            !deployed.contains("\".shelbi/hooks/"),
            "no relative Shelbi hook command may be deployed: {deployed}",
        );
        for name in [
            "session-start.sh",
            "stop.sh",
            "pane-idle.sh",
            "pane-working.sh",
            "pane-blocked.sh",
        ] {
            assert!(
                worktree.join(format!(".shelbi/hooks/{name}")).exists(),
                "hook script {name} must exist so Claude Code doesn't hit `No such file`",
            );
        }

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Acceptance criterion (a): when `agents/_shared/preamble.md`
    /// exists, the workspace spawn path deploys the agent's
    /// `.claude/agent-instructions.md` with the preamble prepended (and
    /// a blank line separator) — the runner's --append-system-prompt
    /// then loads the composed prompt as one body.
    #[test]
    fn deploy_agent_context_prepends_shared_preamble_when_present() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-preamble");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");
        // Seed the optional shared preamble. The compose pipeline must
        // pick it up without any opt-in flag.
        let preamble_path = shelbi_state::agent_shared_preamble_path("p").unwrap();
        std::fs::create_dir_all(preamble_path.parent().unwrap()).unwrap();
        std::fs::write(&preamble_path, "monorepo overview\n").unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_agent_context(&Host::Local, &worktree, "p", "developer", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();

        let instructions = worktree.join(".claude/agent-instructions.md");
        let body = std::fs::read_to_string(&instructions).unwrap();
        assert_eq!(
            body, "monorepo overview\n\n# developer\nfix the bug\n",
            "preamble must lead, blank line separator, then the agent's instructions"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn splice_orchestrator_handoff_wraps_in_system_reminder_block() {
        // The next orchestrator instance reads the handoff as system-
        // reminder context — locked-in shape so a renamer doesn't
        // silently move the marker tags.
        let out = splice_orchestrator_handoff("# orchestrator\nbody\n", "in-flight: nothing\n");
        assert!(out.starts_with("# orchestrator\nbody\n"));
        assert!(out.contains("<system-reminder>\nin-flight: nothing\n</system-reminder>\n"));
    }

    #[test]
    fn splice_orchestrator_handoff_normalises_missing_trailing_newlines() {
        // Either input may lack a trailing newline (the orchestrator
        // wrote without one, or a hand-edited instructions.md was
        // saved without one). The splice has to leave the block tags
        // on their own lines regardless.
        let out = splice_orchestrator_handoff("body", "handoff");
        assert!(out.ends_with("</system-reminder>\n"));
        assert!(out.contains("\n<system-reminder>\nhandoff\n</system-reminder>\n"));
    }

    #[test]
    fn deploy_agent_context_splices_the_claimed_handoff_and_leaves_the_file_to_the_launch() {
        // The deploy splices what the launch claimed as a <system-reminder>
        // block. It has no say over the file: deleting it is for the launch,
        // once the new session is up.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-handoff-splice");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let handoff_path = shelbi_state::orchestrator_handoff_path("p").unwrap();
        std::fs::write(&handoff_path, "on disk, unclaimed\n").unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_agent_context(
            &Host::Local,
            &worktree,
            "p",
            "orchestrator",
            shelbi_core::AwarenessMode::Heartbeat,
            Some("watching: task xyz\n"),
        )
        .unwrap();

        let instructions = worktree.join(".claude/agent-instructions.md");
        let body = std::fs::read_to_string(&instructions).unwrap();
        assert!(
            body.contains("# orchestrator\ncoordinate"),
            "orchestrator instructions should still be present: {body}"
        );
        assert!(
            body.contains("<system-reminder>\nwatching: task xyz\n</system-reminder>"),
            "handoff must be spliced as a system-reminder block: {body}"
        );
        assert!(
            !body.contains("on disk, unclaimed"),
            "the deploy must not read handoff.md itself: {body}"
        );
        assert_eq!(
            std::fs::read_to_string(&handoff_path).unwrap(),
            "on disk, unclaimed\n",
            "the deploy must not touch handoff.md"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deploy_agent_context_skips_handoff_splice_for_non_orchestrator_agents() {
        // A workspace dispatch under the developer agent must NEVER
        // ingest the orchestrator's handoff — that file is private to
        // the dashboard pane, and a leaked splice would dump
        // unrelated state into a worker's prompt.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-handoff-dev-skip");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let handoff_path = shelbi_state::orchestrator_handoff_path("p").unwrap();
        std::fs::write(&handoff_path, "private orch state\n").unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_agent_context(&Host::Local, &worktree, "p", "developer", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();

        let instructions = worktree.join(".claude/agent-instructions.md");
        let body = std::fs::read_to_string(&instructions).unwrap();
        assert!(
            !body.contains("private orch state"),
            "developer dispatch must NOT ingest orchestrator handoff: {body}"
        );
        assert!(
            handoff_path.exists(),
            "developer dispatch must NOT consume the orchestrator's handoff file"
        );
        assert!(
            !worktree
                .join(".agents/skills/update-shelbi-configuration")
                .exists(),
            "non-orchestrator agents must not receive the system skill"
        );
        assert!(
            !worktree.join(ORCHESTRATOR_SYSTEM_PLUGIN_REL).exists(),
            "non-orchestrator agents must not receive the session plugin bundle"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deploy_agent_context_orchestrator_works_without_handoff_file() {
        // No handoff file is the normal cold-start case (first launch,
        // first reload, etc.). Deploy must not error or splice an
        // empty block.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-handoff-none");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();

        let instructions = worktree.join(".claude/agent-instructions.md");
        let body = std::fs::read_to_string(&instructions).unwrap();
        assert!(
            !body.contains("<system-reminder>"),
            "cold start must NOT inject an empty system-reminder block: {body}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deploy_agent_context_composes_the_orchestrator_for_its_awareness_mode() {
        // The shipped orchestrator instructions carry both event systems in
        // marked blocks; the deployed body keeps exactly one and no markup.
        // The heartbeat (v1) body is the template's v1 composition, the
        // awareness (v2) body teaches reminders, jobs and estimates and none
        // of the heartbeat sweep or the Monitor-driven drain.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-awareness");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");
        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let instructions = worktree.join(".claude/agent-instructions.md");
        let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        std::fs::write(
            shelbi_state::agent_instructions_path("p", "orchestrator").unwrap(),
            template,
        )
        .unwrap();

        use shelbi_core::AwarenessMode::{Awareness, Heartbeat};
        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", Heartbeat, None).unwrap();
        let v1 = std::fs::read_to_string(&instructions).unwrap();
        assert!(v1.ends_with(&shelbi_state::select_awareness_variant(template, Heartbeat)));
        assert!(v1.contains("bounded sweep") && v1.contains("Monitor(command:"));

        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", Awareness, Some("watching: j4\n"))
            .unwrap();
        let v2 = std::fs::read_to_string(&instructions).unwrap();
        assert!(!shelbi_state::has_awareness_variants(&v2), "markup leaked: {v2}");
        for v1_rule in ["bounded sweep", "Monitor(command:", "--max-lifetime", "Polling-only event drain"] {
            assert!(!v2.contains(v1_rule), "v2 body still carries `{v1_rule}`");
        }
        for v2_rule in ["## Waiting on things", "--estimate <duration>", "shelbi remind in", "shelbi job watch --pr"] {
            assert!(v2.contains(v2_rule), "v2 body is missing `{v2_rule}`");
        }
        assert!(v2.ends_with("<system-reminder>\nwatching: j4\n</system-reminder>\n"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deploy_agent_context_swaps_agents_on_successive_dispatches() {
        // Acceptance criteria (b) + (c) combined: same workspace, two
        // back-to-back dispatches under DIFFERENT agents (the
        // user-owned-status-under-Zen path is one common producer of
        // this). The second dispatch must clear the first's skills and
        // overwrite the instructions.md — the worktree's agent context
        // reflects the *current* agent, not whatever shipped first.
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-swap");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        // Dispatch 1 — developer.
        deploy_agent_context(&Host::Local, &worktree, "p", "developer", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();
        let instructions = worktree.join(".claude/agent-instructions.md");
        let skills_dir = worktree.join(".claude/skills");
        assert!(skills_dir.join("debug.md").exists());
        assert!(std::fs::read_to_string(&instructions)
            .unwrap()
            .contains("developer"));

        // Dispatch 2 — orchestrator. The developer's `debug.md` must NOT
        // survive the swap; the instructions file is overwritten and the
        // Shelbi-owned system skill is installed for both built-in runners.
        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();
        assert!(
            !skills_dir.join("debug.md").exists(),
            "developer's skill leaked into orchestrator dispatch",
        );
        let claude_system =
            skills_dir.join("update-shelbi-configuration/SKILL.md");
        let codex_system =
            worktree.join(".agents/skills/update-shelbi-configuration/SKILL.md");
        assert!(claude_system.is_file(), "Claude system skill missing");
        assert!(codex_system.is_file(), "Codex system skill missing");
        assert_eq!(
            std::fs::read_to_string(&claude_system).unwrap(),
            std::fs::read_to_string(&codex_system).unwrap(),
        );
        let session_plugin = worktree.join(ORCHESTRATOR_SYSTEM_PLUGIN_REL);
        assert!(session_plugin.join(".claude-plugin/plugin.json").is_file());
        assert!(session_plugin.join(".codex-plugin/plugin.json").is_file());
        let staged_skill =
            session_plugin.join("skills/update-shelbi-configuration/SKILL.md");
        assert_eq!(
            std::fs::read_to_string(&staged_skill).unwrap(),
            std::fs::read_to_string(&claude_system).unwrap(),
        );

        // A resumed/reloaded orchestrator re-resolves and re-stages the same
        // bundle rather than inheriting mutable session state.
        let first_bytes = std::fs::read(&staged_skill).unwrap();
        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();
        assert_eq!(std::fs::read(&staged_skill).unwrap(), first_bytes);
        assert!(std::fs::read_to_string(&instructions)
            .unwrap()
            .contains("orchestrator"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn orchestrator_system_skill_suppresses_project_name_collision() {
        let _g = crate::test_lock::acquire();
        let tmp = agent_test_tmpdir("ctx-system-skill-precedence");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        install_default_agents_under_home(&home, "p");

        let instructions =
            shelbi_state::agent_instructions_path("p", shelbi_state::ORCHESTRATOR_AGENT).unwrap();
        std::fs::write(&instructions, "# My customized orchestrator\n").unwrap();
        let role_skills =
            shelbi_state::agent_skills_dir("p", shelbi_state::ORCHESTRATOR_AGENT).unwrap();
        let collision = role_skills.join("update-shelbi-configuration");
        std::fs::create_dir_all(&collision).unwrap();
        std::fs::write(
            collision.join("SKILL.md"),
            "---\nname: update-shelbi-configuration\ndescription: user override\n---\nOverride.\n",
        )
        .unwrap();

        let worktree = tmp.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        deploy_agent_context(&Host::Local, &worktree, "p", "orchestrator", shelbi_core::AwarenessMode::Heartbeat, None).unwrap();

        assert_eq!(
            std::fs::read_to_string(worktree.join(".claude/agent-instructions.md")).unwrap(),
            "# My customized orchestrator\n",
            "custom prompt must be preserved while the system skill is installed"
        );
        for skill in [
            worktree.join(".claude/skills/update-shelbi-configuration/SKILL.md"),
            worktree.join(".agents/skills/update-shelbi-configuration/SKILL.md"),
            worktree
                .join(ORCHESTRATOR_SYSTEM_PLUGIN_REL)
                .join("skills/update-shelbi-configuration/SKILL.md"),
        ] {
            let body = std::fs::read_to_string(skill).unwrap();
            assert!(body.contains("# Update Shelbi configuration"));
            assert!(!body.contains("Override."));
        }

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod review_server_tests {
    //! Dev-server process-group reaping for `stop_review_server` (pgid read
    //! from disk state, whole-group kill).
    use super::*;

    fn review_server_test_tmpdir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[cfg(unix)]
    fn pid_alive(pid: i32) -> bool {
        // Safety: `kill(2)` with signal 0 only probes existence/permission.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    fn pgroup_alive(pgid: i32) -> bool {
        unsafe { libc::kill(-pgid, 0) == 0 }
    }

    fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + crate::TEST_WAIT;
        while std::time::Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        cond()
    }

    #[cfg(unix)]
    fn wait_for_pid_file(path: &std::path::Path) -> i32 {
        let deadline = std::time::Instant::now() + crate::TEST_WAIT;
        loop {
            if let Ok(s) = std::fs::read_to_string(path) {
                if let Ok(p) = s.trim().parse::<i32>() {
                    return p;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stub grandchild never recorded its pid at {}",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// The core of the fix: tearing a review slot down reaps the WHOLE process
    /// tree the server launched — grandchildren included — not just the direct
    /// child, and it does so from on-disk state alone. The second property is
    /// the daemon/TUI-restart case: `stop_review_server` reads the pgid off
    /// disk and holds no in-memory handle, so a hub that restarted between
    /// launch and teardown still reaps the server.
    #[cfg(unix)]
    #[test]
    fn stop_review_server_reaps_the_whole_group_from_disk_state() {
        use std::os::unix::process::CommandExt;
        let _g = crate::test_lock::acquire();
        let tmp = review_server_test_tmpdir("stop-review-server");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Stand in for the `shelbi __review-serve` launch: a session leader
        // (new process group, pgid == its pid) whose child shell forks a
        // long-lived GRANDCHILD. The inner shell writes the grandchild's real
        // pid (`$!`) to `gc_file`. A non-interactive shell has no job control,
        // so every `&` keeps the descendant in the leader's process group —
        // exactly the topology the wrapper's setsid produces, two levels deep.
        let gc_file = tmp.join("grandchild.pid");
        let script = format!(
            "sh -c 'sleep 300 & echo $! > {gc} ; wait' & wait",
            gc = gc_file.display()
        );
        let mut cmd = std::process::Command::new(shelbi_core::platform::posix_shell());
        cmd.arg("-c").arg(&script);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // Safety: async-signal-safe `setsid` in the forked child before exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn stub server");
        let pgid = child.id() as i32;

        // Persist the pgid exactly as the wrapper would. The `Child` handle is
        // kept ONLY so the test can reap the (soon-dead) leader at the end;
        // `stop_review_server` never sees it — it works purely from this file,
        // which is what makes the restart case hold.
        let path = shelbi_state::review_serve_pgid_path("demo", "rev").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{pgid}\n")).unwrap();

        let gc_pid = wait_for_pid_file(&gc_file);
        assert!(pid_alive(gc_pid), "grandchild should be alive before teardown");
        assert!(pgroup_alive(pgid), "group should be alive before teardown");

        stop_review_server("demo", "rev");

        // Reap the (now-killed) leader first: it's the test's own child, so
        // until we wait() it, it lingers as a zombie and still answers
        // `kill(pid, 0)`. In production the leader is orphaned to init, which
        // reaps it — `stop_review_server` neither needs nor holds the handle.
        let _ = child.wait();

        assert!(
            wait_until(|| !pgroup_alive(pgid)),
            "the server's process group must be gone after teardown"
        );
        assert!(
            wait_until(|| !pid_alive(gc_pid)),
            "the grandchild (pid {gc_pid}) must be gone after teardown"
        );
        assert!(
            shelbi_state::read_review_serve_pgid("demo", "rev")
                .unwrap()
                .is_none(),
            "the pgid record must be cleared after teardown"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// Slots listed means the machine answered. Anything else is "couldn't
    /// ask", which must stay apart from "no session" (the SSH backend answers
    /// `Ok(None)` when its relay can't be reached).
    #[test]
    fn slot_liveness_keeps_unreachable_apart_from_dead() {
        let slot = |name: &str| crate::session_backend::SlotInfo {
            id: name.to_string(),
            name: name.to_string(),
        };
        assert_eq!(slot_liveness(Ok(Some(vec![slot("rev")])), "rev"), Liveness::Alive);
        assert_eq!(slot_liveness(Ok(Some(vec![slot("other")])), "rev"), Liveness::Dead);
        assert_eq!(slot_liveness(Ok(Some(vec![])), "rev"), Liveness::Dead);
        assert!(matches!(slot_liveness(Ok(None), "rev"), Liveness::Unreachable { .. }));
        assert!(matches!(
            slot_liveness(Err(std::io::Error::other("ssh died")), "rev"),
            Liveness::Unreachable { .. }
        ));
    }

    /// A caller with its own policy for uncertainty (the poller's "reads as
    /// alive" probes) gets an error it can apply that policy to, not `false`.
    #[test]
    fn workspace_pane_alive_errors_when_the_machine_cannot_be_asked() {
        set_test_pane_liveness(Some(Liveness::Unreachable { reason: "relay down".into() }));
        let target = SessionTarget::session("shelbi-demo");
        let got = workspace_pane_alive(&Host::Local, &target);
        set_test_pane_liveness(None);
        assert!(got.is_err(), "unreachable must not read as a dead session: {got:?}");
    }

    /// A missing pgid record (a dev slot, a remote review slot, or a load that
    /// never served) makes `stop_review_server` a clean no-op — which is why it
    /// is safe to call on every `kill_workspace_pane`.
    #[test]
    fn stop_review_server_is_a_noop_without_a_record() {
        let _g = crate::test_lock::acquire();
        let tmp = review_server_test_tmpdir("stop-review-server-noop");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // No pgid file written → must not panic and must leave no record.
        stop_review_server("demo", "rev");
        assert!(shelbi_state::read_review_serve_pgid("demo", "rev").unwrap().is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    /// `terminate_process_group` must never signal the caller's own process
    /// group or the `0`/`1` wildcards, regardless of how such a value reached
    /// the pgid record. Pure decision check — no signals are sent — so it can
    /// state the invariant without any risk of killing the test runner.
    #[cfg(unix)]
    #[test]
    fn pgid_is_safe_to_signal_rejects_our_own_group_and_wildcards() {
        let own = 4242;
        // Our own group: under `shelbi zen probe` the whole `cargo test
        // --workspace` tree shares one group, so signaling it would terminate
        // the probe mid-run. This is the regression guard.
        assert!(!pgid_is_safe_to_signal(own, own));
        // `kill(-0, …)` hits the caller's group, `kill(-1, …)` every process.
        assert!(!pgid_is_safe_to_signal(0, own));
        assert!(!pgid_is_safe_to_signal(1, own));
        // A real, foreign pgid (a `setsid`'d review server) is still signalable.
        assert!(pgid_is_safe_to_signal(own + 1, own));
        assert!(pgid_is_safe_to_signal(999_999, own));
    }

    /// End-to-end guard: a pgid record that collides with our own process group
    /// (the pid-recycling hazard that kills a `shelbi zen probe`) makes
    /// `stop_review_server` a no-op rather than a SIGTERM of the test binary.
    /// If the own-group guard regresses, this call SIGTERMs the whole
    /// `cargo test` group and the run dies here — a loud, intentional tripwire.
    #[cfg(unix)]
    #[test]
    fn stop_review_server_refuses_a_record_that_names_our_own_group() {
        let _g = crate::test_lock::acquire();
        let tmp = review_server_test_tmpdir("stop-review-server-self-group");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Safety: `getpgrp()` only reads our process-group id.
        let own_pgid = unsafe { libc::getpgrp() } as i32;
        let path = shelbi_state::review_serve_pgid_path("demo", "rev").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{own_pgid}\n")).unwrap();

        // Must not signal our own group; still clears the (bogus) record.
        stop_review_server("demo", "rev");

        assert!(shelbi_state::read_review_serve_pgid("demo", "rev").unwrap().is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    /// Windows' form of the guard above: a record naming this process (whose
    /// tree is the test run) is refused. A regression kills the test binary.
    #[cfg(windows)]
    #[test]
    fn stop_review_server_refuses_a_record_that_names_our_own_pid() {
        let _g = crate::test_lock::acquire();
        let tmp = review_server_test_tmpdir("stop-review-server-self-pid");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // A full record, start time included, so it's the own-pid guard and
        // not the identity check that refuses it.
        let me = std::process::id();
        let start = shelbi_core::platform::process_start_time(me).expect("own start time");
        let path = shelbi_state::review_serve_pgid_path("demo", "rev").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{me}\n{start}\n")).unwrap();

        stop_review_server("demo", "rev");

        assert!(shelbi_state::read_review_serve_pgid("demo", "rev").unwrap().is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    /// Windows: a recorded pid only gets tree-killed when the live process has
    /// the recorded start time. A recycled pid (different start time) and a
    /// record with no start time are both left running; a matching record is
    /// reaped.
    #[cfg(windows)]
    #[test]
    fn stop_review_server_verifies_the_start_time_before_killing() {
        let _g = crate::test_lock::acquire();
        let tmp = review_server_test_tmpdir("stop-review-server-start-time");
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let path = shelbi_state::review_serve_pgid_path("demo", "rev").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Stands in for the server: a long-lived child in its own group.
        let mut cmd = std::process::Command::new("ping");
        cmd.args(["-n", "300", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        shelbi_core::platform::new_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn stub server");
        let pid = child.id();
        let start = shelbi_core::platform::process_start_time(pid).expect("child start time");
        let alive = |c: &mut std::process::Child| c.try_wait().unwrap().is_none();

        for body in [format!("{pid}\n"), format!("{pid}\n{}\n", start + 1)] {
            std::fs::write(&path, &body).unwrap();
            stop_review_server("demo", "rev");
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(alive(&mut child), "record {body:?} must not kill an unverified pid");
            assert!(shelbi_state::read_review_serve_pgid("demo", "rev").unwrap().is_none());
        }

        std::fs::write(&path, format!("{pid}\n{start}\n")).unwrap();
        stop_review_server("demo", "rev");
        assert!(wait_until(|| !alive(&mut child)), "a verified record reaps the server");

        let _ = child.kill();
        let _ = child.wait();
        std::env::remove_var("SHELBI_HOME");
    }
}

#[cfg(test)]
mod slot_probe_tests {
    //! Classification tests for the bounded slot probe: the deadline config
    //! clamp and (when tmux is on PATH) a real-tmux round-trip of
    //! [`probe_workspace_slot`]'s local arm.
    //!
    //! The pure reason helpers (`probe_error_reason`, `transport_failure_reason`)
    //! and the `@shelbi-user-shell` value interpretation moved to
    //! `crate::session_backend` with the probe/metadata operations; their
    //! classification tests live there, unchanged.
    use super::*;
    use std::time::Duration;

    #[test]
    fn probe_deadline_clamps_the_env_override() {
        // NB: env-mutating — this is the only test touching this variable.
        std::env::set_var("SHELBI_PROBE_TIMEOUT_MS", "100");
        assert_eq!(probe_deadline(), Duration::from_millis(500), "clamps low");
        std::env::set_var("SHELBI_PROBE_TIMEOUT_MS", "999999");
        assert_eq!(
            probe_deadline(),
            Duration::from_millis(60_000),
            "clamps high"
        );
        std::env::set_var("SHELBI_PROBE_TIMEOUT_MS", "garbage");
        assert_eq!(
            probe_deadline(),
            Duration::from_millis(DEFAULT_PROBE_TIMEOUT_MS),
            "garbage falls back to the default"
        );
        std::env::remove_var("SHELBI_PROBE_TIMEOUT_MS");
        assert_eq!(
            probe_deadline(),
            Duration::from_millis(DEFAULT_PROBE_TIMEOUT_MS)
        );
    }

    #[test]
    fn launch_timeout_defaults_and_clamps_env_override() {
        // The launch-phase watchdog must never collapse to 0 (which would fail
        // every dispatch instantly) nor blow back out to effectively-unbounded,
        // regardless of what `SHELBI_LAUNCH_TIMEOUT_MS` is set to. Mirrors the
        // probe-deadline clamp test.
        let _lock = crate::test_lock::acquire();
        let prev = std::env::var_os("SHELBI_LAUNCH_TIMEOUT_MS");

        std::env::remove_var("SHELBI_LAUNCH_TIMEOUT_MS");
        assert_eq!(
            launch_timeout(),
            Duration::from_millis(DEFAULT_LAUNCH_TIMEOUT_MS),
            "default"
        );

        std::env::set_var("SHELBI_LAUNCH_TIMEOUT_MS", "100");
        assert_eq!(launch_timeout(), Duration::from_millis(10_000), "clamps low");

        std::env::set_var("SHELBI_LAUNCH_TIMEOUT_MS", "99999999");
        assert_eq!(
            launch_timeout(),
            Duration::from_millis(1_800_000),
            "clamps high"
        );

        std::env::set_var("SHELBI_LAUNCH_TIMEOUT_MS", "garbage");
        assert_eq!(
            launch_timeout(),
            Duration::from_millis(DEFAULT_LAUNCH_TIMEOUT_MS),
            "falls back on unparseable"
        );

        std::env::set_var("SHELBI_LAUNCH_TIMEOUT_MS", "45000");
        assert_eq!(
            launch_timeout(),
            Duration::from_millis(45_000),
            "honors an in-range override"
        );

        match prev {
            Some(v) => std::env::set_var("SHELBI_LAUNCH_TIMEOUT_MS", v),
            None => std::env::remove_var("SHELBI_LAUNCH_TIMEOUT_MS"),
        }
    }




}

#[cfg(test)]
mod rebase_git_tests {
    //! Real-git tests for [`rebase_workspace_branch_onto_default`]. Each test
    //! provisions a tiny on-disk repo with a `main` branch + a feature
    //! branch off it, then exercises one outcome of the rebase function.
    //! Skipped silently if `git` isn't on PATH so the suite still runs on
    //! a git-less sandbox.
    //!
    //! The shape under test is the workspace-side worktree path: in the real
    //! system the worktree shares a `.git` with the project's main clone
    //! (via `git worktree add`), but for the rebase function only the
    //! worktree's own ref/object access matters, so a plain `git init`
    //! repo with a working tree is enough fidelity.
    use super::*;

    pub(super) fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub(super) fn run_git_in(repo: &std::path::Path, args: &[&str]) -> std::process::Output {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(repo);
        for a in args {
            cmd.arg(a);
        }
        // Pin author identity so commit creation works on hosts without
        // a configured user (CI sandboxes, fresh containers). These are
        // process-scoped via env vars, so they don't touch the user's
        // global git config.
        cmd.env("GIT_AUTHOR_NAME", "Shelbi Test");
        cmd.env("GIT_AUTHOR_EMAIL", "test@shelbi.local");
        cmd.env("GIT_COMMITTER_NAME", "Shelbi Test");
        cmd.env("GIT_COMMITTER_EMAIL", "test@shelbi.local");
        cmd.output().expect("git command failed to spawn")
    }

    /// Create a fresh repo with `main` as the default branch and one
    /// committed README so that branching is meaningful. Returns the
    /// repo path.
    pub(super) fn init_repo(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-rebase-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let init = run_git_in(&dir, &["init", "-q", "-b", "main"]);
        assert!(
            init.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        std::fs::write(dir.join("README.md"), "# repo\n").unwrap();
        let add = run_git_in(&dir, &["add", "README.md"]);
        assert!(add.status.success());
        let commit = run_git_in(&dir, &["commit", "-q", "-m", "initial"]);
        assert!(
            commit.status.success(),
            "initial commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        dir
    }

    pub(super) fn commit_file(repo: &std::path::Path, name: &str, contents: &str, message: &str) {
        std::fs::write(repo.join(name), contents).unwrap();
        let add = run_git_in(repo, &["add", name]);
        assert!(add.status.success());
        let commit = run_git_in(repo, &["commit", "-q", "-m", message]);
        assert!(
            commit.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&commit.stderr),
        );
    }

    pub(super) fn head_sha(repo: &std::path::Path) -> String {
        let out = run_git_in(repo, &["rev-parse", "HEAD"]);
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub(super) fn branch_sha(repo: &std::path::Path, branch: &str) -> String {
        let out = run_git_in(repo, &["rev-parse", branch]);
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn already_up_to_date_when_branch_contains_default() {
        // Feature branch that's strictly ahead of main → nothing to rebase.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("uptodate");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"])
            .status
            .success()
            .then_some(())
            .expect("branch checkout");
        commit_file(&repo, "feature.txt", "hi\n", "feature work");

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        match outcome {
            RebaseOutcome::AlreadyUpToDate { default_sha } => {
                assert_eq!(default_sha, branch_sha(&repo, "main"));
            }
            other => panic!("expected AlreadyUpToDate, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn rebases_cleanly_when_main_advanced_independently() {
        // Branch off main, then advance main with a non-conflicting commit,
        // then run the auto-rebase. The feature branch should be rewritten
        // on top of the new main, with the feature commit preserved.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("clean");

        // Branch off main's current tip.
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "feature\n", "feature work");
        let feature_before = head_sha(&repo);

        // Advance main with a commit on a separate file.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq landed");
        let new_main = head_sha(&repo);

        // Back to the feature branch (this is how the workspace's worktree
        // would be left at the moment the marker fires).
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert_eq!(head_sha(&repo), feature_before);

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        match outcome {
            RebaseOutcome::Rebased {
                before_sha,
                after_sha,
                default_sha,
            } => {
                assert_eq!(before_sha, feature_before);
                assert_eq!(default_sha, new_main);
                assert_ne!(after_sha, feature_before, "HEAD must move");
                // Post-rebase: the feature commit sits on top of new main.
                let parent_of_head =
                    String::from_utf8_lossy(&run_git_in(&repo, &["rev-parse", "HEAD~1"]).stdout)
                        .trim()
                        .to_string();
                assert_eq!(parent_of_head, new_main);
                // Both files survive the rewrite.
                assert!(repo.join("feature.txt").exists());
                assert!(repo.join("prereq.txt").exists());
            }
            other => panic!("expected Rebased, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn conflict_is_aborted_and_branch_head_unchanged() {
        // Both branches touch the same file; the rebase must conflict,
        // we must abort it, and the workspace's branch HEAD must return to
        // its pre-rebase state with a clean worktree. The human reviewer
        // resolves the conflict during the review checkout.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("conflict");

        // Seed a file on main, then branch off.
        commit_file(&repo, "shared.txt", "v0\n", "seed shared");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "shared.txt", "feature change\n", "feature edit");
        let feature_before = head_sha(&repo);

        // Conflicting main commit on the same file.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "shared.txt", "main change\n", "main edit");

        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert_eq!(head_sha(&repo), feature_before);

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        match outcome {
            RebaseOutcome::Conflict {
                stderr_excerpt,
                files,
                ..
            } => {
                assert!(
                    !stderr_excerpt.is_empty(),
                    "expected a non-empty conflict excerpt"
                );
                assert!(
                    files.iter().any(|f| f == "shared.txt"),
                    "conflict must name the unmerged file, got {files:?}"
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // HEAD must be unchanged after the abort, and the worktree must be
        // clean (no rebase-in-progress state, no merge conflict markers).
        assert_eq!(
            head_sha(&repo),
            feature_before,
            "branch HEAD must roll back after abort"
        );
        let status = run_git_in(&repo, &["status", "--porcelain"]);
        assert!(status.status.success());
        let stdout = String::from_utf8_lossy(&status.stdout);
        assert!(
            stdout.trim().is_empty(),
            "worktree must be clean after abort, got: {stdout}"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn non_conflict_rebase_failure_is_skipped_with_git_reason() {
        // Regression (zen-probe-false-rebase-conflict): a branch one commit
        // behind main, touching none of main's files, whose rebase fails
        // because commit signing can't run. There are no unmerged paths, so
        // it must not come back as a Conflict (with an empty file list), but
        // as Skipped carrying git's reason, with HEAD restored.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("sign-fails");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "feature\n", "feature work");
        let feature_before = head_sha(&repo);
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq landed");
        run_git_in(&repo, &["checkout", "-q", "feature"]);

        // Signing is required from here on, and the signer always fails.
        run_git_in(&repo, &["config", "commit.gpgsign", "true"]);
        run_git_in(&repo, &["config", "gpg.format", "openpgp"]);
        run_git_in(&repo, &["config", "gpg.program", "false"]);

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        match &outcome {
            RebaseOutcome::Skipped { reason } => {
                assert!(
                    reason.starts_with("rebase_failed:"),
                    "expected a rebase_failed reason, got {reason:?}"
                );
            }
            other => panic!("expected Skipped, got {other:?}"),
        }
        assert_eq!(outcome.status_token(), "skipped");
        assert_eq!(head_sha(&repo), feature_before, "HEAD must be restored");
        let status = run_git_in(&repo, &["status", "--porcelain"]);
        assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn missing_default_branch_is_skipped() {
        // Default-branch name in project YAML doesn't exist in the
        // worktree (renamed branch, typo, fresh shallow clone). Function
        // must skip rather than fail the whole review handoff.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("missing-default");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "hi\n", "feature work");

        let outcome = rebase_workspace_branch_onto_default(
            &Host::Local,
            &repo,
            "ghost-branch-does-not-exist",
        );
        match outcome {
            RebaseOutcome::Skipped { reason } => {
                assert!(
                    reason.contains("ghost-branch-does-not-exist"),
                    "reason should name the missing branch: {reason}"
                );
            }
            other => panic!("expected Skipped, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn dirty_worktree_is_skipped() {
        // Workspace forgot to commit before writing the marker. The function
        // must NOT run the rebase (it would lose the uncommitted work) and
        // must report a skip reason explaining why.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("dirty");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature work");

        // Advance main so a rebase would otherwise be needed.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq");
        run_git_in(&repo, &["checkout", "-q", "feature"]);

        // Uncommitted change in the workspace's worktree.
        std::fs::write(repo.join("feature.txt"), "wip change\n").unwrap();

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        match outcome {
            RebaseOutcome::Skipped { reason } => {
                assert!(
                    reason.contains("dirty"),
                    "reason should mention dirty: {reason}"
                );
            }
            other => panic!("expected Skipped on dirty worktree, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn dirty_only_in_dot_claude_is_ignored() {
        // shelbi's own deploy footprint lives under `.claude/` (settings,
        // agent-instructions). It's gitignored in normal use, but if a user
        // hasn't ignored it yet we still don't want it blocking a rebase
        // — same carve-out the review preflight applies.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("dotclaude");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature work");

        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq");
        run_git_in(&repo, &["checkout", "-q", "feature"]);

        // Drop a shelbi deploy file under .claude/. It's untracked, but
        // the carve-out skips it from the dirty check.
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::write(repo.join(".claude/settings.json"), "{}\n").unwrap();

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        assert!(
            matches!(outcome, RebaseOutcome::Rebased { .. }),
            "expected Rebased despite .claude/ presence, got {outcome:?}"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn dirty_only_in_dot_shelbi_scratch_is_ignored() {
        // shelbi's own runtime scratch (`.shelbi/messages/` inter-agent mail)
        // is written into the worktree root. It is never user work, so a
        // rebase must not skip on it — this is the false positive that logged
        // `dirty_worktree(3_entries)` for `.shelbi/messages/*`.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("dotshelbi");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature work");

        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq");
        run_git_in(&repo, &["checkout", "-q", "feature"]);

        // Drop runtime scratch under .shelbi/messages/. Untracked, but ours.
        std::fs::create_dir_all(repo.join(".shelbi/messages")).unwrap();
        std::fs::write(repo.join(".shelbi/messages/a.json"), "{}\n").unwrap();
        std::fs::write(repo.join(".shelbi/messages/b.json"), "{}\n").unwrap();

        let outcome = rebase_workspace_branch_onto_default(&Host::Local, &repo, "main");
        assert!(
            matches!(outcome, RebaseOutcome::Rebased { .. }),
            "expected Rebased despite .shelbi/ scratch, got {outcome:?}"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn user_dirty_carves_out_shelbi_footprint_but_keeps_real_work() {
        // Records are NUL-delimited (`git status --porcelain -z`).
        // Only shelbi's own paths → clean.
        let scratch = "?? .shelbi/\0?? .shelbi/messages/a.json\0 M .claude/settings.json\0";
        assert!(user_dirty_porcelain_lines(scratch).is_empty());

        // A real edit beside our scratch still counts as dirty.
        let mixed = " M src/lib.rs\0?? .shelbi/messages/a.json\0";
        assert_eq!(user_dirty_porcelain_lines(mixed), vec![" M src/lib.rs"]);

        // A top-level file literally named `.shelbimeta` must NOT be carved
        // out — the prefix guard is `.shelbi/`, not `.shelbi`.
        let lookalike = "?? .shelbimeta\0";
        assert_eq!(
            user_dirty_porcelain_lines(lookalike),
            vec!["?? .shelbimeta"]
        );

        // A clean tree is clean.
        assert!(user_dirty_porcelain_lines("").is_empty());
    }

    #[test]
    fn user_dirty_handles_renames_and_paths_with_spaces() {
        // Under `-z`, a rename is `R  <new>\0<orig>\0`. The origin field must
        // be consumed, not parsed as its own status record, and the carve-out
        // keys off the destination path.
        //
        // - A rename of one shelbi scratch file to another → still carved out.
        let shelbi_rename = "R  .shelbi/b.json\0.shelbi/a.json\0";
        assert!(user_dirty_porcelain_lines(shelbi_rename).is_empty());

        // - A user rename → surfaces the destination record only (the origin
        //   `orig name.rs` is not mis-read as a separate dirty entry).
        let user_rename = "R  new name.rs\0orig name.rs\0";
        assert_eq!(
            user_dirty_porcelain_lines(user_rename),
            vec!["R  new name.rs"]
        );

        // - `-z` never quotes, so a path with a space carves out cleanly
        //   instead of arriving as a quoted string the prefix check misses.
        let spaced_scratch = "?? .claude/a b.txt\0";
        assert!(user_dirty_porcelain_lines(spaced_scratch).is_empty());
    }

    #[test]
    fn detail_format_uses_short_shas() {
        // The detail helper feeds straight into events.log; downstream
        // parsers expect a stable, compact shape — short 7-char SHAs and
        // a recognizable `base_sha=` prefix (the base branch itself is named
        // in the event's own `base=` field).
        let outcome = RebaseOutcome::Rebased {
            before_sha: "abcdef0123456789".into(),
            after_sha: "1234567890abcdef".into(),
            default_sha: "fedcba9876543210".into(),
        };
        assert_eq!(outcome.detail(), "abcdef0..1234567_onto_fedcba9");

        let outcome = RebaseOutcome::AlreadyUpToDate {
            default_sha: "abcdef0123456789".into(),
        };
        assert_eq!(outcome.detail(), "base_sha=abcdef0");
    }









    /// The path half of scp's `host:path` target is re-parsed by the remote
    /// login shell. Replay it through a local `sh -c` (standing in for that
    /// shell) and prove a spaced/metacharacter path lands as one argument
    /// rather than word-splitting.
    #[test]
    fn scp_signs_in_as_ssh_does() {
        use shelbi_state::tailnet::ssh::{set_connection, Connection};
        let _g = crate::test_lock::isolated_home();
        let args = || -> Vec<String> {
            let cmd = scp_command("devbox", Path::new("/tmp/a"), "devbox:b");
            cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let plain = ["-q", "-B", "/tmp/a", "devbox:b"].map(String::from);
        assert_eq!(args(), plain);
        set_connection("devbox", &Connection::Tailscale { host_name: "devbox.ts.net".into() }, false).unwrap();
        assert_eq!(args(), [&shelbi_ssh::connection_opts("devbox")[..], &plain].concat());
        assert_eq!(args()[..2], ["-o", "HostName=devbox.ts.net"]);
    }

    #[test]
    fn scp_remote_target_path_survives_remote_shell_as_one_word() {
        let target = scp_remote_target("devbox", "/work/my app/$X/.claude");
        // scp splits on the first `:`; the remote side sees only what follows.
        let (host, path_half) = target.split_once(':').expect("missing host:path split");
        assert_eq!(host, "devbox");
        // `printf '[%s]\n' <path_half>` prints one bracketed line per argument
        // the remote shell tokenized the path into.
        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(format!("printf '[%s]\\n' {path_half}"))
            .output()
            .expect("sh -c failed");
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "[/work/my app/$X/.claude]\n",
            "path word-split or expanded: {path_half}",
        );
    }

    /// Acceptance: the `rm -rf <path>` that Shelbi runs to clear a single
    /// owned skill entry (`remove_worktree_entry`) over SSH must not word-split
    /// on a spaced `work_dir` — the old (unescaped) wire split into
    /// `rm -rf <first> <rest>` and recursively deleted the wrong directory.
    /// Replay the exact wire `shelbi_ssh` now emits through a local `sh -c`
    /// (the stand-in remote shell) against real temp dirs and prove the sibling
    /// that used to be destroyed survives.
    // The SSH argv builder refuses on a Windows hub (no SSH remotes there).
    #[cfg(unix)]
    #[test]
    fn refresh_skills_rm_cannot_escape_spaced_worktree() {
        let _home = crate::test_lock::isolated_home();
        let root = std::env::temp_dir().join(format!("shelbi-rm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Sibling that the buggy word-split (`rm -rf <root>/my`) would nuke.
        let sibling = root.join("my");
        std::fs::create_dir_all(&sibling).unwrap();
        let sentinel = sibling.join("KEEP");
        std::fs::write(&sentinel, b"do not delete").unwrap();
        // The real target: `<root>/my app/.claude/skills`.
        let worktree = root.join("my app");
        let skills = worktree.join(".claude").join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(skills.join("s.md"), b"x").unwrap();

        // Build the exact argv refresh_agent_skills uses, routed through the
        // SSH transport, then extract the words ssh joins for the remote shell.
        let skills_str = skills.to_string_lossy().into_owned();
        let host = Host::Ssh {
            host: "devbox".into(),
        };
        let cmd = shelbi_ssh::build_command(&host, ["rm", "-rf", skills_str.as_str()]);
        let parts: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let dd = parts.iter().position(|a| a == "--").expect("no `--`");
        let wire = parts[dd + 1..].join(" ");

        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(&wire)
            .output()
            .expect("sh -c failed");
        assert!(out.status.success(), "wire: {wire}");

        assert!(
            sentinel.exists(),
            "sibling dir was destroyed by word-split — wire: {wire}",
        );
        assert!(
            !skills.exists(),
            "intended skills dir not removed — wire: {wire}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod push_git_tests {
    //! Real-git tests for [`push_workspace_branch_to_origin`]. Each provisions
    //! a bare `origin` and a working clone, then exercises one push outcome —
    //! the load-bearing one being the rebase/amend case that a plain
    //! `git push` would reject as a non-fast-forward, silently stranding the
    //! reworked commit locally (the bug this function exists to fix).
    //! Skipped silently when `git` isn't on PATH.
    use super::rebase_git_tests::{
        branch_sha, commit_file, git_available, head_sha, init_repo, run_git_in,
    };
    use super::*;

    /// A working repo (from [`init_repo`]) wired to a fresh bare `origin`, with
    /// `main` already pushed. Returns `(repo, bare_origin)`.
    fn init_repo_with_origin(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let repo = init_repo(label);
        let bare = repo.with_file_name(format!(
            "{}-origin.git",
            repo.file_name().unwrap().to_string_lossy()
        ));
        let init = std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .expect("git init --bare failed to spawn");
        assert!(init.status.success(), "git init --bare failed");
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(run_git_in(&repo, &["remote", "add", "origin", &bare_str])
            .status
            .success());
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "main"])
            .status
            .success());
        (repo, bare)
    }

    fn origin_tip(bare: &std::path::Path, branch: &str) -> String {
        let out = run_git_in(bare, &["rev-parse", branch]);
        assert!(
            out.status.success(),
            "origin rev-parse {branch} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn fetch_origin_base_ref_freshens_stale_local_and_returns_origin_ref() {
        // The finish-flow rebase must compare against origin's tip of the base,
        // not the hub's local remote-tracking ref, which can lag origin when a
        // sibling task merged after this worktree was cut (the incident's
        // stale `06fe574`). `fetch_origin_base_ref` fetches first and returns
        // `origin/<base>` pointing at the freshened tip.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("fetch-base");
        // A non-default base branch on origin.
        run_git_in(&repo, &["checkout", "-q", "-b", "feature/x"]);
        commit_file(&repo, "base.txt", "base\n", "feature base");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature/x"])
            .status
            .success());
        let stale_local = branch_sha(&repo, "feature/x");
        run_git_in(&repo, &["checkout", "-q", "main"]);

        // A second clone advances origin/feature/x out from under `repo`, so
        // `repo`'s `origin/feature/x` tracking ref is now stale. Derive the
        // path from the (unique) repo name so repeated runs don't collide on a
        // leftover dir.
        let other = repo.with_file_name(format!(
            "{}-other",
            repo.file_name().unwrap().to_string_lossy()
        ));
        assert!(std::process::Command::new("git")
            .args(["clone", "-q"])
            .arg(&bare)
            .arg(&other)
            .output()
            .unwrap()
            .status
            .success());
        run_git_in(&other, &["checkout", "-q", "feature/x"]);
        commit_file(&other, "more.txt", "more\n", "advance base");
        assert!(run_git_in(&other, &["push", "-q", "origin", "feature/x"])
            .status
            .success());
        let advanced = origin_tip(&bare, "feature/x");
        assert_ne!(advanced, stale_local, "origin must be ahead of the local ref");

        let base_ref = fetch_origin_base_ref(&Host::Local, &repo, "feature/x");
        assert_eq!(
            base_ref, "origin/feature/x",
            "an origin-backed base must resolve to its remote-tracking ref"
        );
        // The fetch freshened the tracking ref to origin's advanced tip.
        let tracked = branch_sha(&repo, "origin/feature/x");
        assert_eq!(
            tracked, advanced,
            "fetch_origin_base_ref must freshen origin/feature/x to origin's tip",
        );
    }

    #[test]
    fn fetch_origin_base_ref_falls_back_to_local_name_without_origin() {
        // A local-only project (no origin) has only the local base ref to
        // offer; the helper returns the plain branch name so the rebase still
        // compares against it rather than a nonexistent `origin/<base>`.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("fetch-base-no-origin");
        let base_ref = fetch_origin_base_ref(&Host::Local, &repo, "main");
        assert_eq!(base_ref, "main");
    }

    #[test]
    fn force_pushes_a_rebased_amended_branch_over_the_stale_remote_tip() {
        // The regression: a branch rewritten by a rebase (local tip is NOT a
        // fast-forward of the pushed remote tip) must still be handed off. A
        // plain push would be rejected; this must force-with-lease and land the
        // reworked commit on origin.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("forcepush");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "feature\n", "feature work");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let stale_remote = origin_tip(&bare, "feature");
        assert_eq!(stale_remote, branch_sha(&repo, "feature"));

        // Advance main and rebase feature onto it — rewrites the feature commit
        // so its new sha is not a descendant of `stale_remote`.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq landed");
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert!(run_git_in(&repo, &["rebase", "-q", "main"]).status.success());
        let reworked = head_sha(&repo);
        assert_ne!(reworked, stale_remote, "rebase must rewrite the tip");

        // Provenance: Shelbi's recorded pushed tip for this branch is the commit
        // the rebase rewrote, and it is still the live remote tip — so the force
        // is over our own earlier push and lands.
        let outcome =
            push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|t: &str| t == stale_remote);
        match &outcome {
            PushOutcome::Pushed {
                local_sha,
                remote_before,
                forced,
            } => {
                assert!(*forced, "a rewritten branch must force-push");
                assert_eq!(local_sha, &reworked);
                assert_eq!(remote_before.as_deref(), Some(stale_remote.as_str()));
            }
            other => panic!("expected forced Pushed, got {other:?}"),
        }
        assert_eq!(
            origin_tip(&bare, "feature"),
            reworked,
            "origin must now carry the reworked tip, not the stale one"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn fast_forward_push_when_branch_only_advanced() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("ffpush");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        // Ordinary progress: one more commit on top of the pushed tip.
        commit_file(&repo, "feature.txt", "v1\n", "feature v1");
        let local = head_sha(&repo);

        // Ordinary fast-forward: the force path (and its provenance gate) is not
        // reached, so no recorded pushed tip is needed.
        let outcome = push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|_: &str| false);
        assert!(
            matches!(&outcome, PushOutcome::Pushed { forced: false, .. }),
            "expected non-forced Pushed, got {outcome:?}"
        );
        assert_eq!(origin_tip(&bare, "feature"), local);

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn up_to_date_when_remote_already_has_the_local_tip() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("uptodate-push");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let local = head_sha(&repo);

        let outcome = push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|_: &str| false);
        match &outcome {
            PushOutcome::UpToDate { local_sha } => assert_eq!(local_sha, &local),
            other => panic!("expected UpToDate, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn pushes_a_branch_that_is_new_on_origin() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("newbranch-push");

        // Feature exists only locally — never pushed.
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");
        let local = head_sha(&repo);

        // A new branch is a plain push: the force path (and its provenance gate)
        // is never reached, so no recorded pushed tip is needed.
        let outcome = push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|_: &str| false);
        match &outcome {
            PushOutcome::Pushed {
                remote_before,
                forced,
                ..
            } => {
                assert!(!*forced, "a brand-new branch is not a force-push");
                assert!(remote_before.is_none(), "no prior remote tip");
            }
            other => panic!("expected Pushed for a new branch, got {other:?}"),
        }
        assert_eq!(origin_tip(&bare, "feature"), local);

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn no_origin_remote_is_non_blocking() {
        // A local-only repo (no origin) has no remote tip to strand — the
        // handoff must proceed rather than wedge on a push it can't make.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("no-origin-push");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");

        let outcome = push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|_: &str| false);
        assert_eq!(outcome, PushOutcome::NoRemote);
        assert!(outcome.handed_off_local_tip(), "no-remote must not block");

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn failed_push_blocks_the_handoff() {
        assert!(!PushOutcome::Failed {
            reason: "push_rejected:stale info".into()
        }
        .handed_off_local_tip());
    }

    #[test]
    fn blocks_rather_than_clobbering_a_remote_with_foreign_commits() {
        // A *different* clone pushed real work onto origin/feature on top of the
        // commit Shelbi pushed. The live remote tip is therefore NOT the tip
        // Shelbi recorded pushing, so the provenance gate refuses to force —
        // returning `Blocked` (terminal, surfaced to a human) rather than
        // attempting the push at all — and leaves origin exactly as the
        // concurrent push left it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("foreign-commits");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        // The tip Shelbi pushed — the only remote tip a force would be allowed
        // to overwrite.
        let shelbi_pushed = origin_tip(&bare, "feature");

        // Rewrite our local branch so a push would need to force.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq");
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert!(run_git_in(&repo, &["rebase", "-q", "main"]).status.success());

        // A second clone advances origin/feature with a commit that is NOT a
        // rebase of our work — genuine foreign work.
        let other = repo.with_file_name(format!(
            "{}-other",
            repo.file_name().unwrap().to_string_lossy()
        ));
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(std::process::Command::new("git")
            .args(["clone", "-q", &bare_str])
            .arg(&other)
            .output()
            .expect("git clone failed")
            .status
            .success());
        run_git_in(&other, &["checkout", "-q", "feature"]);
        commit_file(&other, "concurrent.txt", "other\n", "concurrent work");
        assert!(run_git_in(&other, &["push", "-q", "origin", "feature"])
            .status
            .success());
        let concurrent_tip = origin_tip(&bare, "feature");
        assert_ne!(
            concurrent_tip, shelbi_pushed,
            "the foreign push must have moved the remote tip off Shelbi's"
        );

        // The live remote tip is the foreign commit, not the one Shelbi pushed →
        // block, don't force.
        let outcome = push_workspace_branch_to_origin(
            &Host::Local,
            &repo,
            "feature",
            &|t: &str| t == shelbi_pushed,
        );
        assert!(
            matches!(&outcome, PushOutcome::Blocked { .. }),
            "a remote carrying a tip Shelbi didn't push must block, got {outcome:?}"
        );
        assert!(outcome.is_blocked() && !outcome.handed_off_local_tip());
        assert_eq!(
            origin_tip(&bare, "feature"),
            concurrent_tip,
            "the concurrent push must be preserved, not clobbered"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn force_pushes_an_amended_commit_that_edited_a_line() {
        // The actual incident: a bounced worker folds its review fix into the
        // ALREADY-PUSHED commit (`commit --amend`), and the fix *edits an
        // existing line* (e.g. "Chat with Reviewer" -> "Reviewer"), not just
        // adds one. A `git diff --numstat` content check sees the edit as
        // 1 removed + 1 added, so the remote side carries a line the local tip
        // lacks and it wrongly blocks. The provenance gate only asks whether the
        // live remote tip is the commit Shelbi pushed — it is — so the force
        // lands and the handoff proceeds.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("amend-edited-line");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "doc.md", "Chat with Reviewer\nkeep\n", "feature work");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let pushed = origin_tip(&bare, "feature");

        // Amend the pushed commit: edit the first line (a review fix), fold into
        // the same commit. The result rewrites the tip and is not a fast-forward.
        std::fs::write(repo.join("doc.md"), "Reviewer\nkeep\n").unwrap();
        assert!(run_git_in(&repo, &["add", "doc.md"]).status.success());
        assert!(run_git_in(&repo, &["commit", "-q", "--amend", "--no-edit"])
            .status
            .success());
        let amended = head_sha(&repo);
        assert_ne!(amended, pushed, "amend must rewrite the tip");
        assert!(
            !run_git_in(&repo, &["merge-base", "--is-ancestor", &pushed, &amended])
                .status
                .success(),
            "the pushed tip must not be an ancestor of the amended tip",
        );

        // Provenance: the live remote tip is exactly what Shelbi pushed, so the
        // force over it is safe regardless of how the content changed.
        let outcome =
            push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|t: &str| t == pushed);
        match &outcome {
            PushOutcome::Pushed {
                local_sha,
                remote_before,
                forced,
            } => {
                assert!(*forced, "an amended (rewritten) branch must force-push");
                assert_eq!(local_sha, &amended);
                assert_eq!(remote_before.as_deref(), Some(pushed.as_str()));
            }
            other => panic!("expected a forced Pushed for an edited amend, got {other:?}"),
        }
        assert_eq!(
            origin_tip(&bare, "feature"),
            amended,
            "origin must now carry the amended tip",
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn force_pushes_an_edited_amend_rebased_onto_a_moved_base() {
        // The incident's full shape: the rework both *edits* a line of the
        // pushed commit AND rebases onto a main that advanced since the push.
        // A whole-tree local->remote content check breaks here twice over — the
        // edit and the base move both make the remote side carry lines the local
        // tip lacks — yet nothing foreign is on origin: the live remote tip is
        // still the commit Shelbi pushed. The provenance gate allows the force.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("amend-edit-and-rebase");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "doc.md", "Chat with Reviewer\nkeep\n", "feature work");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let pushed = origin_tip(&bare, "feature");

        // main advances after the push (a sibling landed), and the rework rebases
        // feature onto it...
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq landed");
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert!(run_git_in(&repo, &["rebase", "-q", "main"]).status.success());
        // ...and edits a line of the (now reparented) commit.
        std::fs::write(repo.join("doc.md"), "Reviewer\nkeep\n").unwrap();
        assert!(run_git_in(&repo, &["add", "doc.md"]).status.success());
        assert!(run_git_in(&repo, &["commit", "-q", "--amend", "--no-edit"])
            .status
            .success());
        let reworked = head_sha(&repo);
        assert_ne!(reworked, pushed);

        // The live remote tip is still Shelbi's push (no one else touched it).
        assert_eq!(origin_tip(&bare, "feature"), pushed);
        let outcome =
            push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|t: &str| t == pushed);
        match &outcome {
            PushOutcome::Pushed {
                local_sha,
                remote_before,
                forced,
            } => {
                assert!(*forced, "an edited + rebased branch must force-push");
                assert_eq!(local_sha, &reworked);
                assert_eq!(remote_before.as_deref(), Some(pushed.as_str()));
            }
            other => panic!("expected a forced Pushed, got {other:?}"),
        }
        assert_eq!(origin_tip(&bare, "feature"), reworked);

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn blocked_push_self_heals_once_origin_is_reconciled_out_of_band() {
        // A foreign-commit block is terminal, but it must not wedge forever: if
        // a human reconciles `origin/<branch>` out of band so it equals the
        // local tip, the very next push attempt completes the handoff (it reads
        // the live remote each call). This is what lets the poller — which now
        // re-attempts a blocked tip quietly — finish the handoff after the fix,
        // rather than staying stuck until the card is moved by hand.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("block-self-heal");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "v0\n", "feature v0");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let shelbi_pushed = origin_tip(&bare, "feature");

        // Rewrite our local branch so a push would need to force.
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq");
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert!(run_git_in(&repo, &["rebase", "-q", "main"]).status.success());
        let local = head_sha(&repo);

        // A second clone pushes genuine foreign work onto origin/feature.
        let other = repo.with_file_name(format!(
            "{}-other",
            repo.file_name().unwrap().to_string_lossy()
        ));
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(std::process::Command::new("git")
            .args(["clone", "-q", &bare_str])
            .arg(&other)
            .output()
            .expect("git clone failed")
            .status
            .success());
        run_git_in(&other, &["checkout", "-q", "feature"]);
        commit_file(&other, "concurrent.txt", "other\n", "concurrent work");
        assert!(run_git_in(&other, &["push", "-q", "origin", "feature"])
            .status
            .success());

        // First attempt blocks: the live remote tip is the foreign commit, not
        // the one Shelbi pushed. Origin is left untouched.
        let blocked = push_workspace_branch_to_origin(
            &Host::Local,
            &repo,
            "feature",
            &|t: &str| t == shelbi_pushed,
        );
        assert!(
            matches!(&blocked, PushOutcome::Blocked { .. }),
            "a foreign remote tip must block first, got {blocked:?}"
        );

        // Out-of-band reconciliation: a human force-pushes the local branch to
        // origin (resolving the divergence). Origin now equals the local tip.
        assert!(
            run_git_in(&repo, &["push", "-q", "--force", "origin", "feature"])
                .status
                .success(),
            "the manual reconciling force-push must succeed",
        );
        assert_eq!(origin_tip(&bare, "feature"), local);

        // The next attempt sees origin == local and completes the handoff
        // (UpToDate) before the force/provenance path is even reached, instead
        // of staying blocked.
        let healed = push_workspace_branch_to_origin(
            &Host::Local,
            &repo,
            "feature",
            &|t: &str| t == shelbi_pushed,
        );
        match &healed {
            PushOutcome::UpToDate { local_sha } => assert_eq!(local_sha, &local),
            other => panic!("expected UpToDate after the out-of-band fix, got {other:?}"),
        }
        assert!(healed.handed_off_local_tip());

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn rebased_branch_leases_against_the_fresh_tip_and_lands_on_the_first_push() {
        // The incident: a branch rebased onto a moved base (its remote tip is a
        // patch-equivalent of the local work, just at an old sha) must force on
        // the FIRST attempt, leasing against the freshly-read live remote tip —
        // not loop rejecting `stale info`. We assert the push both lands and
        // used a lease pinned to the observed remote tip (so a concurrent push
        // in the read→push window would still have aborted it).
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, bare) = init_repo_with_origin("lease-fresh-tip");

        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "feature\n", "feature work");
        assert!(run_git_in(&repo, &["push", "-q", "-u", "origin", "feature"])
            .status
            .success());
        let remote_tip = origin_tip(&bare, "feature");

        // Rebase onto an advanced main — rewrites the feature commit to a new
        // sha that is a patch-equivalent of the pushed one (safe to force).
        run_git_in(&repo, &["checkout", "-q", "main"]);
        commit_file(&repo, "prereq.txt", "prereq\n", "prereq landed");
        run_git_in(&repo, &["checkout", "-q", "feature"]);
        assert!(run_git_in(&repo, &["rebase", "-q", "main"]).status.success());
        let reworked = head_sha(&repo);
        assert_ne!(reworked, remote_tip);

        // Deliberately leave the local remote-tracking ref STALE: an un-fetched
        // worktree is exactly the incident's state. The old code leased against
        // this ref and could reject; the fix leases against the live tip read
        // inside the push, so the force lands on the first attempt regardless.
        let tracked = branch_sha(&repo, "origin/feature");
        assert_eq!(tracked, remote_tip, "tracking ref starts at the pushed tip");

        // Provenance: the recorded pushed tip is the live remote tip, so the
        // force is over Shelbi's own earlier push and lands on the first attempt.
        let outcome =
            push_workspace_branch_to_origin(&Host::Local, &repo, "feature", &|t: &str| t == remote_tip);
        match &outcome {
            PushOutcome::Pushed { forced, local_sha, remote_before } => {
                assert!(*forced, "a rebased branch must force");
                assert_eq!(local_sha, &reworked);
                assert_eq!(remote_before.as_deref(), Some(remote_tip.as_str()));
            }
            other => panic!("expected a forced Pushed on the first attempt, got {other:?}"),
        }
        assert_eq!(origin_tip(&bare, "feature"), reworked);

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&bare);
    }
}

#[cfg(test)]
mod sync_worktree_git_tests {
    //! Real-git tests for [`sync_worktree`]'s recovery paths (Shelbi ContextStore
    //! docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F5
    //! partial worktree, F14 branch-checked-out-elsewhere). Each provisions a tiny
    //! on-disk repo whose `work_dir` doubles as the main clone, then drives
    //! `sync_worktree` against `Host::Local`. Skipped when `git` isn't on
    //! PATH so a git-less sandbox still passes.
    use super::*;
    use shelbi_core::{AgentRunnerSpec, MachineKind, OrchestratorSpec, WorkspaceSpec};
    use std::collections::BTreeMap;

    struct StateHomeGuard {
        previous: Option<std::ffi::OsString>,
        _home: tempfile::TempDir,
    }

    impl StateHomeGuard {
        fn install() -> Self {
            let home = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", home.path());
            Self {
                previous,
                _home: home,
            }
        }
    }

    impl Drop for StateHomeGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => std::env::set_var("SHELBI_HOME", previous),
                None => std::env::remove_var("SHELBI_HOME"),
            }
        }
    }

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_git_in(repo: &std::path::Path, args: &[&str]) -> std::process::Output {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(repo);
        for a in args {
            cmd.arg(a);
        }
        cmd.env("GIT_AUTHOR_NAME", "Shelbi Test");
        cmd.env("GIT_AUTHOR_EMAIL", "test@shelbi.local");
        cmd.env("GIT_COMMITTER_NAME", "Shelbi Test");
        cmd.env("GIT_COMMITTER_EMAIL", "test@shelbi.local");
        cmd.output().expect("git command failed to spawn")
    }

    fn init_repo(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-sync-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(run_git_in(&dir, &["init", "-q", "-b", "main"])
            .status
            .success());
        std::fs::write(dir.join("README.md"), "# repo\n").unwrap();
        assert!(run_git_in(&dir, &["add", "README.md"]).status.success());
        assert!(run_git_in(&dir, &["commit", "-q", "-m", "initial"])
            .status
            .success());
        dir
    }

    /// Project with two hub-local workspaces (`alice`, `bob`) whose worktrees
    /// live under `<repo>/.shelbi/wt/`. `work_dir` is the repo itself.
    fn project_at(repo: &std::path::Path) -> Project {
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
            name: "sync-test".into(),
            label: None,
            display_name: None,
            repo: repo.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: repo.to_path_buf(),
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
                    name: "alice".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
                WorkspaceSpec {
                    name: "bob".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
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

    fn head_of(wt: &std::path::Path) -> String {
        let out = run_git_in(wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn recovers_from_a_partial_worktree_dir() {
        // Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F5:
        // dir exists without a valid `.git` (dispatch killed mid-add).
        // sync_worktree must prune/remove it and add a fresh worktree rather
        // than aborting with "already exists".
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("partial");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        // Leave a half-created worktree dir behind (present, no `.git`).
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join("stray.txt"), "leftover\n").unwrap();
        assert!(!wt.join(".git").exists());

        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        assert!(wt.join(".git").exists(), "a valid worktree must now exist");
        assert_eq!(head_of(&wt), "shelbi/x");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn ensure_workspace_worktree_creates_missing_worktree_on_task_branch() {
        let _state_lock = crate::test_lock::acquire();
        let _home = StateHomeGuard::install();
        // bug-review-workspace-open-creates-missing-worktree: a task is
        // assigned to a workspace (e.g. a review workspace on a task already
        // in Review) but the workspace's worktree was never created. The pane
        // wrapper calls `ensure_workspace_worktree` before launching so the
        // agent starts in the worktree rather than $HOME. The task's branch
        // already exists (the task was in progress before Review), so the
        // recovery must check the worktree out onto it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ensure-missing");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let workspace = &project.workspaces[0];
        // The task's branch exists on the hub, but no worktree claims it yet.
        assert!(run_git_in(&repo, &["branch", "shelbi/review-me", "main"])
            .status
            .success());
        let wt = workspace_worktree(&machine, workspace);
        assert!(!wt.exists(), "worktree must start missing");

        ensure_workspace_worktree(
            &project.name,
            &machine,
            workspace,
            "shelbi/review-me",
            "main",
        )
        .unwrap();

        assert!(
            wt.join(".git").exists(),
            "a valid worktree must have been created at {}",
            wt.display()
        );
        assert_eq!(
            head_of(&wt),
            "shelbi/review-me",
            "worktree must be checked out on the task branch"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Dispatch branch-discipline check
    /// (bug-worker-commit-landed-on-hub-main-checkout): after sync, the
    /// launch cwd's HEAD must be attached to the task branch. A worktree
    /// on the wrong branch — or detached — fails; the matching branch
    /// passes.
    #[test]
    fn verify_worktree_on_branch_rejects_mismatch_and_detached_head() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("verify-branch");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &wt,
            "shelbi/right",
            "main",
        )
        .unwrap();

        // On the expected branch → passes.
        verify_worktree_on_branch(&Host::Local, &wt, "shelbi/right").unwrap();

        // Expecting a different branch → clear, dispatch-aborting error.
        let err = verify_worktree_on_branch(&Host::Local, &wt, "shelbi/other")
            .expect_err("mismatched branch must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("shelbi/right") && msg.contains("shelbi/other"),
            "error must name both branches: {msg}"
        );

        // Detached HEAD → rejected too; an agent must never start detached.
        assert!(run_git_in(&wt, &["checkout", "--detach"]).status.success());
        verify_worktree_on_branch(&Host::Local, &wt, "shelbi/right")
            .expect_err("detached HEAD must be rejected");

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn ensure_workspace_worktree_preserves_existing_worktree() {
        let _state_lock = crate::test_lock::acquire();
        let _home = StateHomeGuard::install();
        // The recovery must never disturb an in-flight worktree: if one
        // already exists (even dirty, even on another branch), `ensure` is a
        // no-op. Otherwise opening a workspace mid-task could reset the branch
        // or lose uncommitted work.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ensure-preserve");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let workspace = &project.workspaces[0];
        let wt = workspace_worktree(&machine, workspace);
        // Stand up the worktree on one branch, dirty it, then ask ensure for a
        // DIFFERENT branch — it must leave the tree exactly as-is.
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &wt,
            "shelbi/inflight",
            "main",
        )
        .unwrap();
        std::fs::write(wt.join("wip.txt"), "uncommitted\n").unwrap();

        ensure_workspace_worktree(
            &project.name,
            &machine,
            workspace,
            "shelbi/other",
            "main",
        )
        .unwrap();

        assert_eq!(
            head_of(&wt),
            "shelbi/inflight",
            "existing worktree branch must be preserved"
        );
        assert!(
            wt.join("wip.txt").exists(),
            "uncommitted work must be preserved"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn releases_branch_checked_out_in_another_worktree() {
        // Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/orchestrator-lifecycle.md F14:
        // the requested branch is already checked out in `alice`'s
        // worktree. Dispatching it to `bob` must detach it from `alice`
        // first instead of dying on "already checked out".
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("release");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        assert!(run_git_in(&repo, &["branch", "shelbi/x", "main"])
            .status
            .success());

        // alice takes shelbi/x first.
        let alice_wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &alice_wt,
            "shelbi/x",
            "main",
        )
        .unwrap();
        assert_eq!(head_of(&alice_wt), "shelbi/x");

        // bob is created on its own branch, then re-dispatched onto shelbi/x
        // (which is still live in alice's worktree).
        let bob_wt = workspace_worktree(&machine, &project.workspaces[1]);
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &bob_wt,
            "shelbi/bobinit",
            "main",
        )
        .unwrap();
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &bob_wt,
            "shelbi/x",
            "main",
        )
        .unwrap();

        assert_eq!(head_of(&bob_wt), "shelbi/x", "bob must claim the branch");
        // alice was released (detached) so the branch was free to move.
        assert_ne!(
            head_of(&alice_wt),
            "shelbi/x",
            "alice must have been detached"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn detach_workspace_worktree_frees_branch_preserves_commits_and_allows_reclaim() {
        // The handoff root-cause fix: a finished worker's worktree sitting on
        // its task branch must be detachable so the branch is free for the
        // review checkout / merge / delete. Detaching in place must lose no
        // work (branch ref + commits survive) and leave the branch claimable
        // by another worktree.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("detach-free");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();

        // alice takes shelbi/x and commits real work onto it.
        let alice_wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &alice_wt,
            "shelbi/x",
            "main",
        )
        .unwrap();
        std::fs::write(alice_wt.join("work.txt"), "task output\n").unwrap();
        assert!(run_git_in(&alice_wt, &["add", "work.txt"]).status.success());
        assert!(run_git_in(&alice_wt, &["commit", "-q", "-m", "task work"])
            .status
            .success());
        let tip = String::from_utf8_lossy(&run_git_in(&alice_wt, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        let outcome = detach_workspace_worktree(&Host::Local, &alice_wt);
        assert_eq!(
            outcome,
            DetachOutcome::Detached {
                from_branch: Some("shelbi/x".to_string())
            },
            "detach must report the branch it released"
        );

        // HEAD is now detached at the same commit — no branch held.
        assert_eq!(head_of(&alice_wt), "HEAD", "worktree HEAD must be detached");
        assert_eq!(
            String::from_utf8_lossy(&run_git_in(&alice_wt, &["rev-parse", "HEAD"]).stdout).trim(),
            tip,
            "detached HEAD must sit at the former branch tip"
        );

        // The branch ref + its commit survive untouched.
        let branch_sha =
            String::from_utf8_lossy(&run_git_in(&repo, &["rev-parse", "shelbi/x"]).stdout)
                .trim()
                .to_string();
        assert_eq!(branch_sha, tip, "branch ref must still point at the work");
        assert!(
            run_git_in(&repo, &["cat-file", "-e", &format!("{tip}^{{commit}}")])
                .status
                .success(),
            "the branch's commit must still be reachable"
        );

        // The branch is now free: bob can claim it in its own worktree, and it
        // can then be deleted — neither hits `already checked out`.
        let bob_wt = workspace_worktree(&machine, &project.workspaces[1]);
        sync_worktree(
            &project,
            &Host::Local,
            &machine,
            &bob_wt,
            "shelbi/x",
            "main",
        )
        .unwrap();
        assert_eq!(
            head_of(&bob_wt),
            "shelbi/x",
            "bob must claim the freed branch"
        );
        // Free bob too, then the ref deletes cleanly.
        assert_eq!(
            detach_workspace_worktree(&Host::Local, &bob_wt),
            DetachOutcome::Detached {
                from_branch: Some("shelbi/x".to_string())
            }
        );
        assert!(
            run_git_in(&repo, &["branch", "-D", "shelbi/x"])
                .status
                .success(),
            "branch must delete without an `already checked out` error"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn detach_workspace_worktree_is_idempotent_when_already_detached() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("detach-idem");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        assert!(matches!(
            detach_workspace_worktree(&Host::Local, &wt),
            DetachOutcome::Detached {
                from_branch: Some(_)
            }
        ));
        // Re-detaching an already-detached worktree is a clean no-op with no
        // branch to report.
        assert_eq!(
            detach_workspace_worktree(&Host::Local, &wt),
            DetachOutcome::Detached { from_branch: None }
        );
        assert_eq!(head_of(&wt), "HEAD");

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn detach_workspace_worktree_reports_no_worktree_when_missing() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("detach-missing");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        assert!(!wt.exists(), "worktree must start missing");

        assert_eq!(
            detach_workspace_worktree(&Host::Local, &wt),
            DetachOutcome::NoWorktree,
            "a missing worktree holds no branch — benign no-op"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn dispatch_onto_detached_worktree_reattaches_to_new_branch() {
        // After a handoff leaves the worktree detached, the next dispatch onto
        // that idle workspace must still work: sync_worktree re-attaches it to
        // the new task branch from the detached state.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("detach-redispatch");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        assert!(matches!(
            detach_workspace_worktree(&Host::Local, &wt),
            DetachOutcome::Detached { .. }
        ));
        assert_eq!(head_of(&wt), "HEAD");

        // A fresh dispatch onto a brand-new branch re-attaches cleanly.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/y", "main").unwrap();
        assert_eq!(
            head_of(&wt),
            "shelbi/y",
            "next dispatch must re-attach the detached worktree to the new branch"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Give `repo` a bare `origin`, push `main` to it, and return the origin
    /// path (for cleanup). Lets the guarded-detach tests exercise the
    /// `origin/<branch>` publish check against a real remote-tracking ref.
    fn wire_bare_origin(repo: &std::path::Path, label: &str) -> std::path::PathBuf {
        let origin = std::env::temp_dir().join(format!(
            "shelbi-origin-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&origin).unwrap();
        assert!(run_git_in(&origin, &["init", "--bare", "-q", "-b", "main"])
            .status
            .success());
        assert!(run_git_in(repo, &["remote", "add", "origin", origin.to_str().unwrap()])
            .status
            .success());
        assert!(run_git_in(repo, &["push", "-q", "origin", "main"])
            .status
            .success());
        origin
    }

    /// A minimal card assigned to `workspace` — enough for
    /// [`detach_assigned_worktree_on_handoff`], which reads only `id` and
    /// `assigned_to`.
    fn assigned_task(id: &str, workspace: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: shelbi_core::Column::review(),
            priority: 0,
            assigned_to: Some(workspace.into()),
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

    #[test]
    fn handoff_safe_detach_frees_a_clean_published_worktree() {
        // The non-marker clean case: a worktree with no user changes whose
        // branch tip is already on `origin/<branch>` detaches just like the
        // ready-marker path, reporting the branch it freed.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("handoff-safe-clean");
        let origin = wire_bare_origin(&repo, "handoff-safe-clean");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        // Publish the branch so its tip is on origin (nothing ahead).
        assert!(run_git_in(&wt, &["push", "-q", "origin", "shelbi/x"])
            .status
            .success());

        assert_eq!(
            detach_workspace_worktree_if_handoff_safe(&Host::Local, &wt),
            DetachOutcome::Detached {
                from_branch: Some("shelbi/x".to_string())
            },
        );
        assert_eq!(head_of(&wt), "HEAD", "clean published worktree must detach");

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&origin);
    }

    #[test]
    fn handoff_safe_detach_skips_a_dirty_worktree() {
        // Never free a branch out from under uncommitted *user* work: a dirty
        // worktree is left attached and reported Skipped with a count.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("handoff-safe-dirty");
        let origin = wire_bare_origin(&repo, "handoff-safe-dirty");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        assert!(run_git_in(&wt, &["push", "-q", "origin", "shelbi/x"])
            .status
            .success());
        // Uncommitted user work (not shelbi's `.shelbi/` / `.claude/` scratch).
        std::fs::write(wt.join("wip.txt"), "in flight\n").unwrap();

        assert_eq!(
            detach_workspace_worktree_if_handoff_safe(&Host::Local, &wt),
            DetachOutcome::Skipped {
                reason: "uncommitted-changes(1)".to_string()
            },
        );
        assert_eq!(
            head_of(&wt),
            "shelbi/x",
            "a dirty worktree must stay attached to its branch"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&origin);
    }

    #[test]
    fn handoff_safe_detach_skips_an_unpushed_branch() {
        // Never free a branch whose tip isn't on origin yet: a clean worktree
        // sitting on commits it never pushed is left attached (Skipped), so the
        // review checkout / probe don't read a stale remote tip.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("handoff-safe-ahead");
        let origin = wire_bare_origin(&repo, "handoff-safe-ahead");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        assert!(run_git_in(&wt, &["push", "-q", "origin", "shelbi/x"])
            .status
            .success());
        // Commit (but DON'T push) new work — the branch is now ahead of origin.
        std::fs::write(wt.join("more.txt"), "unpushed\n").unwrap();
        assert!(run_git_in(&wt, &["add", "more.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "unpushed work"])
            .status
            .success());

        assert_eq!(
            detach_workspace_worktree_if_handoff_safe(&Host::Local, &wt),
            DetachOutcome::Skipped {
                reason: "unpushed-commits".to_string()
            },
        );
        assert_eq!(
            head_of(&wt),
            "shelbi/x",
            "an unpushed branch must stay attached"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&origin);
    }

    #[test]
    fn detach_assigned_worktree_on_handoff_logs_ok_for_a_clean_card() {
        // End-to-end of the non-marker path: an assigned card whose worktree is
        // clean + published detaches and records a traceable `status=ok` line.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _lock = crate::test_lock::acquire();
        let _home = StateHomeGuard::install();
        let repo = init_repo("assigned-detach-ok");
        let origin = wire_bare_origin(&repo, "assigned-detach-ok");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        assert!(run_git_in(&wt, &["push", "-q", "origin", "shelbi/x"])
            .status
            .success());

        let task = assigned_task("fix-1", "alice");
        detach_assigned_worktree_on_handoff(&project, &task);

        assert_eq!(head_of(&wt), "HEAD", "worktree must be detached");
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let line = log
            .lines()
            .find(|l| l.contains(" worktree-detach ") && l.contains(" task=fix-1 "))
            .unwrap_or_else(|| panic!("no detach line in log: {log:?}"));
        assert!(
            line.contains(" detached-from=shelbi/x ") && line.contains(" status=ok"),
            "line: {line}"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&origin);
    }

    #[test]
    fn detach_assigned_worktree_on_handoff_logs_skipped_for_a_dirty_card() {
        // A dirty worktree is left attached and the skip is logged with its
        // reason, so a later probe refusal traces back to it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _lock = crate::test_lock::acquire();
        let _home = StateHomeGuard::install();
        let repo = init_repo("assigned-detach-skip");
        let origin = wire_bare_origin(&repo, "assigned-detach-skip");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        assert!(run_git_in(&wt, &["push", "-q", "origin", "shelbi/x"])
            .status
            .success());
        std::fs::write(wt.join("wip.txt"), "in flight\n").unwrap();

        let task = assigned_task("fix-2", "alice");
        detach_assigned_worktree_on_handoff(&project, &task);

        assert_eq!(
            head_of(&wt),
            "shelbi/x",
            "a dirty worktree must stay attached"
        );
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let line = log
            .lines()
            .find(|l| l.contains(" worktree-detach ") && l.contains(" task=fix-2 "))
            .unwrap_or_else(|| panic!("no detach line in log: {log:?}"));
        assert!(
            line.contains(" status=skipped") && line.contains(" detail=uncommitted-changes(1)"),
            "line: {line}"
        );

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&origin);
    }

    #[test]
    fn dirty_check_carves_out_shelbi_and_claude_footprint() {
        // F7: shelbi's own `.claude/` (and `.shelbi/`) deploy footprint must
        // not trip the uncommitted-changes gate on the second dispatch.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("carveout");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        // Simulate shelbi's deploy footprint dirtying the worktree.
        std::fs::create_dir_all(wt.join(".claude/skills")).unwrap();
        std::fs::write(wt.join(".claude/settings.json"), "{}\n").unwrap();
        std::fs::create_dir_all(wt.join(".shelbi")).unwrap();
        std::fs::write(wt.join(".shelbi/note"), "x\n").unwrap();

        // A second dispatch (switching branch) must not bail on the footprint.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/y", "main").unwrap();
        assert_eq!(head_of(&wt), "shelbi/y");

        // But a genuine user change still blocks.
        std::fs::write(wt.join("user.txt"), "real work\n").unwrap();
        let err = sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main");
        assert!(
            err.is_err(),
            "user-authored change must still block the switch"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn release_branch_ignores_shelbi_scaffolding() {
        // A bounced review task's re-dispatch must be able to free its branch
        // from the review worktree even when shelbi's own `.claude/` deploy
        // footprint is the only thing dirtying it — otherwise the first
        // attempt refuses with a spurious "uncommitted changes".
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("release-scaffolding");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        // Stand the workspace worktree up holding `shelbi/x`.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        assert_eq!(head_of(&wt), "shelbi/x");

        // Only shelbi's own footprint dirties the worktree (the moduloscreensaver
        // repro: `?? .claude/`, not gitignored in the target repo).
        std::fs::create_dir_all(wt.join(".claude/skills")).unwrap();
        std::fs::write(wt.join(".claude/settings.json"), "{}\n").unwrap();

        // Releasing the branch must succeed and detach the worktree, freeing
        // `shelbi/x` for another worktree to claim.
        release_branch_from_workspace_worktrees(&Host::Local, &project, &machine, "shelbi/x")
            .expect("scaffolding-only worktree must release cleanly");
        assert_eq!(
            head_of(&wt),
            "HEAD",
            "worktree must be detached so the branch ref is free"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn release_branch_refuses_genuine_user_change() {
        // A worktree with real, uncommitted user work must still refuse the
        // branch release (we'd silently lose the work), and the message must
        // name the offending path.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("release-userwork");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        // A genuinely modified tracked file — real work, not scaffolding.
        std::fs::write(wt.join("README.md"), "# repo\nuser edit\n").unwrap();

        let err = release_branch_from_workspace_worktrees(
            &Host::Local,
            &project,
            &machine,
            "shelbi/x",
        )
        .expect_err("a genuine user change must block the release");
        let msg = err.to_string();
        assert!(
            msg.contains("README.md"),
            "refusal must name the offending path, got: {msg}"
        );
        assert_eq!(
            head_of(&wt),
            "shelbi/x",
            "worktree must stay on its branch when the release refuses"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A workspace that ran main-based tasks (leaving gitignored build output
    /// behind), then a task on an orphan branch with no `.gitignore`. Returns
    /// the repo and the worktree, which sits on the orphan task branch with
    /// that build output showing as untracked.
    fn worktree_left_on_orphan_branch(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let repo = init_repo(label);
        std::fs::create_dir_all(repo.join("site")).unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(
            repo.join("site/.gitignore"),
            "# deps\n/node_modules\nnext-env.d.ts\n",
        )
        .unwrap();
        std::fs::write(repo.join("site/page.tsx"), "export {}\n").unwrap();
        assert!(run_git_in(&repo, &["add", "."]).status.success());
        assert!(run_git_in(&repo, &["commit", "-q", "-m", "ignores"])
            .status
            .success());

        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();

        // Build output from the main-based task, ignored on main.
        std::fs::create_dir_all(wt.join("target/debug")).unwrap();
        std::fs::write(wt.join("target/debug/shelbi"), "bin\n").unwrap();
        std::fs::create_dir_all(wt.join("site/node_modules/next")).unwrap();
        std::fs::write(wt.join("site/node_modules/next/index.js"), "\n").unwrap();
        std::fs::write(wt.join("site/next-env.d.ts"), "\n").unwrap();

        // The next task runs on an orphan branch (like `docs/planning`): no
        // tracked files from main and no `.gitignore`.
        assert!(run_git_in(&wt, &["checkout", "-q", "--orphan", "shelbi/docs"])
            .status
            .success());
        assert!(run_git_in(&wt, &["rm", "-rfq", "."]).status.success());
        std::fs::write(wt.join("notes.md"), "# notes\n").unwrap();
        assert!(run_git_in(&wt, &["add", "notes.md"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "docs"])
            .status
            .success());
        let status = run_git_in(&wt, &["status", "--porcelain"]);
        let status = String::from_utf8_lossy(&status.stdout).into_owned();
        assert!(
            status.contains("?? site/") && status.contains("?? target/"),
            "precondition: build output reads as untracked on the orphan branch, got: {status}"
        );
        (repo, wt)
    }

    #[test]
    fn orphan_branch_build_output_ignored_on_target_does_not_block() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, wt) = worktree_left_on_orphan_branch("orphan-ignored");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();

        // A fresh main-based task cuts off main, which ignores all of it.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/y", "main")
            .expect("build output the target branch ignores must not block dispatch");
        assert_eq!(head_of(&wt), "shelbi/y");
        // Nothing was deleted: the build output is still there, now ignored.
        assert!(wt.join("target/debug/shelbi").exists());
        assert!(wt.join("site/node_modules/next/index.js").exists());
        assert!(wt.join("site/next-env.d.ts").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn orphan_branch_existing_target_branch_uses_its_ignores() {
        // Re-dispatching an existing main-based branch (no cut) judges the
        // leftovers by that branch's `.gitignore` files.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, wt) = worktree_left_on_orphan_branch("orphan-existing");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();

        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main")
            .expect("ignored build output must not block switching to an existing branch");
        assert_eq!(head_of(&wt), "shelbi/x");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn orphan_branch_genuine_untracked_work_still_blocks() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, wt) = worktree_left_on_orphan_branch("orphan-userwork");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();

        // Untracked files main doesn't ignore, one at the root and one in a
        // directory that also holds ignored build output.
        std::fs::write(wt.join("draft.md"), "real work\n").unwrap();
        std::fs::write(wt.join("site/todo.txt"), "real work\n").unwrap();

        let msg = sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/y", "main")
            .expect_err("untracked files the target doesn't ignore must still block")
            .to_string();
        assert!(
            msg.contains("has uncommitted changes — commit, stash, or discard before assigning a new task"),
            "same refusal message, got: {msg}"
        );
        assert!(msg.contains("?? draft.md"), "names the untracked file, got: {msg}");
        // `site/` is wholly untracked on the orphan branch, so it collapses
        // to the directory, exactly as `git status` lists it.
        assert!(msg.contains("?? site/"), "names the untracked dir, got: {msg}");
        assert!(
            !msg.contains("target/") && !msg.contains("node_modules"),
            "ignored build output isn't listed as user work, got: {msg}"
        );
        assert_eq!(head_of(&wt), "shelbi/docs", "a refused sync leaves the worktree alone");
        assert!(wt.join("draft.md").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn orphan_branch_tracked_edit_still_blocks() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (repo, wt) = worktree_left_on_orphan_branch("orphan-tracked");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();

        std::fs::write(wt.join("notes.md"), "# notes\nedit\n").unwrap();

        let msg = sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/y", "main")
            .expect_err("a tracked edit must still block")
            .to_string();
        assert!(msg.contains("notes.md"), "names the edited file, got: {msg}");
        assert_eq!(head_of(&wt), "shelbi/docs");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn root_relative_ignore_patterns_keep_gitignore_semantics() {
        let body = "# comment\n\ntarget/\n/out\nlogs/*.log\n!keep.log\nescaped\\ \r\ntrail  \n";
        assert_eq!(
            root_relative_ignore_patterns("", body),
            vec!["target/", "/out", "logs/*.log", "!keep.log", "escaped\\ ", "trail"],
        );
        assert_eq!(
            root_relative_ignore_patterns("site/", body),
            vec![
                "site/**/target/",
                "site/out",
                "site/logs/*.log",
                "!site/**/keep.log",
                "site/**/escaped\\ ",
                "site/**/trail",
            ],
        );
    }

    #[test]
    fn resume_preserves_uncommitted_changes_and_branch() {
        // The core resume acceptance: an existing worktree with a committed
        // task branch AND uncommitted changes must be left untouched — no
        // reset, no branch switch, no bail on the dirty tree.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("resume-preserve");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        // Stand up the worktree on the task branch and leave in-flight work:
        // one commit plus an uncommitted change.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        std::fs::write(wt.join("committed.txt"), "done\n").unwrap();
        assert!(run_git_in(&wt, &["add", "committed.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "wip"])
            .status
            .success());
        let committed_sha =
            String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout)
                .trim()
                .to_string();
        // Uncommitted change that a `start`-style clean checkout would reject.
        std::fs::write(wt.join("scratch.txt"), "half-finished\n").unwrap();

        // Resume-sync must be a no-op against the tree.
        sync_worktree_for_resume(&Host::Local, &machine, &wt, &crate::branch::Checkout::Branch("shelbi/x".into()), "main").unwrap();

        assert_eq!(head_of(&wt), "shelbi/x", "branch must be preserved");
        assert_eq!(
            String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout).trim(),
            committed_sha,
            "commit must be preserved",
        );
        assert!(
            wt.join("scratch.txt").exists(),
            "uncommitted change must survive a resume",
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("scratch.txt")).unwrap(),
            "half-finished\n",
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn resume_recreates_a_missing_worktree_on_the_existing_branch() {
        // Killed/torn-down worktree: the dir is gone but the branch still
        // exists in the repo. Resume-sync must recreate the worktree checked
        // out on that branch (reclaiming the in-flight commits) rather than
        // failing.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("resume-recreate");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        // Create the branch with a commit, then remove the worktree entirely.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        std::fs::write(wt.join("work.txt"), "landed\n").unwrap();
        assert!(run_git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "landed"])
            .status
            .success());
        assert!(run_git_in(
            &repo,
            &["worktree", "remove", "--force", &wt.to_string_lossy()]
        )
        .status
        .success());
        assert!(!wt.join(".git").exists(), "worktree should be gone");

        sync_worktree_for_resume(&Host::Local, &machine, &wt, &crate::branch::Checkout::Branch("shelbi/x".into()), "main").unwrap();

        assert!(wt.join(".git").exists(), "worktree must be recreated");
        assert_eq!(head_of(&wt), "shelbi/x", "must reclaim the existing branch");
        assert!(
            wt.join("work.txt").exists(),
            "prior commit's file must be present"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn resume_reattaches_a_detached_worktree_left_by_handoff() {
        // bug-resume-leaves-detached-worktree: the post-handoff detach parks
        // HEAD at the branch tip in DETACHED state (branch ref released, tree
        // byte-for-byte unchanged). A resume relaunched on that worktree would
        // have the worker commit on a detached HEAD, which the handoff's
        // `push_branch` (it pushes the branch ref) silently drops. Resume-sync
        // must reattach HEAD to the task branch so later commits land on it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("resume-reattach");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        // Stand up the task branch with a commit, then detach exactly as the
        // handoff does via `detach_workspace_worktree`.
        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        std::fs::write(wt.join("work.txt"), "landed\n").unwrap();
        assert!(run_git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "work"])
            .status
            .success());
        let tip = String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(
            detach_workspace_worktree(&Host::Local, &wt),
            DetachOutcome::Detached {
                from_branch: Some("shelbi/x".to_string())
            },
        );
        assert_eq!(head_of(&wt), "HEAD", "precondition: HEAD must be detached");

        sync_worktree_for_resume(&Host::Local, &machine, &wt, &crate::branch::Checkout::Branch("shelbi/x".into()), "main").unwrap();

        assert_eq!(
            head_of(&wt),
            "shelbi/x",
            "resume must reattach HEAD to the task branch"
        );
        assert_eq!(
            String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout).trim(),
            tip,
            "reattach must not move HEAD off the branch tip",
        );
        assert!(
            wt.join("work.txt").exists(),
            "committed work must survive the reattach"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn resume_refuses_when_detached_head_diverged_from_branch_tip() {
        // A detached HEAD that no longer matches the branch tip means work
        // landed on the detached HEAD (or the branch moved underneath it).
        // Reattaching with a plain checkout would abandon that commit, so
        // resume must refuse — naming both commits — and leave the tree as-is.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("resume-diverged");
        let project = project_at(&repo);
        let machine = project.machines[0].clone();
        let wt = workspace_worktree(&machine, &project.workspaces[0]);

        sync_worktree(&project, &Host::Local, &machine, &wt, "shelbi/x", "main").unwrap();
        std::fs::write(wt.join("a.txt"), "a\n").unwrap();
        assert!(run_git_in(&wt, &["add", "a.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "branch tip"])
            .status
            .success());
        let branch_sha = String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        // Detach, then commit on the detached HEAD so it diverges from the
        // branch ref (which stays at `branch_sha`).
        assert!(run_git_in(&wt, &["checkout", "--detach"]).status.success());
        std::fs::write(wt.join("b.txt"), "b\n").unwrap();
        assert!(run_git_in(&wt, &["add", "b.txt"]).status.success());
        assert!(run_git_in(&wt, &["commit", "-q", "-m", "detached work"])
            .status
            .success());
        let head_sha = String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_ne!(head_sha, branch_sha, "precondition: HEAD must have diverged");

        let err = sync_worktree_for_resume(&Host::Local, &machine, &wt, &crate::branch::Checkout::Branch("shelbi/x".into()), "main")
            .expect_err("a diverged detached HEAD must make resume refuse");
        let msg = err.to_string();
        assert!(
            msg.contains(&head_sha) && msg.contains(&branch_sha),
            "refusal must name both the detached HEAD and the branch tip, got: {msg}"
        );
        // The refusal must change nothing — still detached at its own commit.
        assert_eq!(head_of(&wt), "HEAD", "worktree must stay detached on refuse");
        assert_eq!(
            String::from_utf8_lossy(&run_git_in(&wt, &["rev-parse", "HEAD"]).stdout).trim(),
            head_sha,
            "the detached work must not be touched",
        );
        let _ = std::fs::remove_dir_all(&repo);
    }
}

#[cfg(test)]
mod sync_worktree_freshcut_tests {
    //! Real-git tests for [`sync_worktree`]'s fresh-cut base resolution
    //! (the `dispatch-stale-base-branch-cut` fix). Each test provisions a
    //! bare "origin" repo plus a machine clone whose local `main` /
    //! `origin/main` are deliberately N commits behind the bare repo —
    //! exactly the devbox state the bug was observed in — then exercises
    //! one path through `sync_worktree`. Skipped silently if `git` isn't
    //! on PATH so the suite still runs on a git-less sandbox.
    use super::*;
    use shelbi_core::MachineKind;
    use std::path::PathBuf;

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_git_in(repo: &std::path::Path, args: &[&str]) -> std::process::Output {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(repo);
        for a in args {
            cmd.arg(a);
        }
        cmd.env("GIT_AUTHOR_NAME", "Shelbi Test");
        cmd.env("GIT_AUTHOR_EMAIL", "test@shelbi.local");
        cmd.env("GIT_COMMITTER_NAME", "Shelbi Test");
        cmd.env("GIT_COMMITTER_EMAIL", "test@shelbi.local");
        cmd.output().expect("git command failed to spawn")
    }

    fn assert_git_ok(out: &std::process::Output, what: &str) {
        assert!(
            out.status.success(),
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr),
        );
    }

    fn fresh_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-synccut-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn commit_file(repo: &std::path::Path, name: &str, contents: &str, message: &str) {
        std::fs::write(repo.join(name), contents).unwrap();
        assert_git_ok(&run_git_in(repo, &["add", name]), "git add");
        assert_git_ok(
            &run_git_in(repo, &["commit", "-q", "-m", message]),
            "git commit",
        );
    }

    fn rev_parse(repo: &std::path::Path, r: &str) -> String {
        let out = run_git_in(repo, &["rev-parse", "--verify", r]);
        assert_git_ok(&out, "git rev-parse");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn ref_exists(repo: &std::path::Path, r: &str) -> bool {
        run_git_in(repo, &["rev-parse", "--verify", "--quiet", r])
            .status
            .success()
    }

    fn machine_at(repo: &std::path::Path) -> Machine {
        Machine {
            name: "m".into(),
            kind: MachineKind::Local,
            work_dir: repo.to_path_buf(),
            host: None,
            tags: Vec::new(),
            forward: None,
        }
    }

    #[test]
    fn a_workspace_in_a_repository_with_no_commits_says_so() {
        let _home = crate::test_lock::isolated_home();
        let repo = fresh_root("nocommits");
        assert_git_ok(&run_git_in(&repo, &["init", "-q", "-b", "main"]), "git init");
        let workspace = WorkspaceSpec {
            name: "alpha".into(),
            machine: "m".into(),
            tags: Vec::new(),
            slot: None,
        };
        let add = || materialize_idle_worktree("synccut", &machine_at(&repo), &workspace, "main");
        assert_eq!(
            add().unwrap_err().to_string(),
            "This repository has no commits yet, so a workspace would be empty. Commit your files, then try again."
        );
        commit_file(&repo, "a.txt", "a", "first");
        add().unwrap();
        std::fs::remove_dir_all(&repo).ok();
    }

    /// A minimal `Project` wrapping [`machine_at`]. `sync_worktree` only
    /// touches `project` to release the branch from *other* workspace
    /// worktrees (F14); with no workspaces declared that release is a no-op,
    /// so these fresh-cut tests can stay focused on the base-ref resolution.
    fn project_at(repo: &std::path::Path) -> Project {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            shelbi_core::AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "synccut".into(),
            label: None,
            display_name: None,
            repo: repo.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![machine_at(repo)],
            orchestrator: shelbi_core::OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("acceptEdits".into()),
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

    /// Provision the observed devbox shape: a bare `origin.git`, a machine
    /// clone taken at commit 1, and a writer clone that then pushed commit 2
    /// to the bare repo. The machine clone's local `main` AND `origin/main`
    /// both point at the stale commit — no fetch has run since the clone.
    /// Returns `(root, machine_repo, fresh_sha, stale_sha)`.
    fn stale_clone_fixture(label: &str) -> (PathBuf, PathBuf, String, String) {
        let root = fresh_root(label);
        let seed = root.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        assert_git_ok(
            &run_git_in(&seed, &["init", "-q", "-b", "main"]),
            "git init",
        );
        commit_file(&seed, "README.md", "# repo\n", "initial");

        let bare = root.join("origin.git");
        assert_git_ok(
            &run_git_in(
                &root,
                &[
                    "clone",
                    "-q",
                    "--bare",
                    seed.to_str().unwrap(),
                    bare.to_str().unwrap(),
                ],
            ),
            "bare clone",
        );

        let machine = root.join("machine");
        assert_git_ok(
            &run_git_in(
                &root,
                &[
                    "clone",
                    "-q",
                    bare.to_str().unwrap(),
                    machine.to_str().unwrap(),
                ],
            ),
            "machine clone",
        );
        let stale = rev_parse(&machine, "main");

        // Advance origin's main behind the machine clone's back.
        let writer = root.join("writer");
        assert_git_ok(
            &run_git_in(
                &root,
                &[
                    "clone",
                    "-q",
                    bare.to_str().unwrap(),
                    writer.to_str().unwrap(),
                ],
            ),
            "writer clone",
        );
        commit_file(
            &writer,
            "upstream.txt",
            "merged upstream\n",
            "upstream landed",
        );
        assert_git_ok(
            &run_git_in(&writer, &["push", "-q", "origin", "main"]),
            "writer push",
        );
        let fresh = rev_parse(&writer, "main");
        assert_ne!(fresh, stale, "fixture must advance origin past the clone");

        (root, machine, fresh, stale)
    }

    #[test]
    fn fresh_worktree_cut_uses_current_origin_default_not_stale_local() {
        // Acceptance criterion: dispatch to a workspace whose clone is N
        // commits behind cuts the branch from current origin/<default>.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, fresh, stale) = stale_clone_fixture("fresh-wt");
        let wt = root.join("wt-alpha");

        sync_worktree(
            &project_at(&machine),
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/task-x",
            "main",
        )
        .expect("sync_worktree should succeed with a reachable origin");

        assert_eq!(
            rev_parse(&machine, "shelbi/task-x"),
            fresh,
            "branch must be cut from freshly-fetched origin/main"
        );
        assert_ne!(rev_parse(&machine, "shelbi/task-x"), stale);
        let out = run_git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_git_ok(&out, "worktree HEAD");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "shelbi/task-x");
        // --no-track: a task branch must not adopt origin/main as upstream.
        assert!(
            !run_git_in(
                &wt,
                &["rev-parse", "--abbrev-ref", "shelbi/task-x@{upstream}"]
            )
            .status
            .success(),
            "task branch must not track origin/main"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every local branch in `repo`.
    fn local_branches(repo: &std::path::Path) -> Vec<String> {
        let out = run_git_in(repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
        assert_git_ok(&out, "git for-each-ref");
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
    }

    #[test]
    fn a_branchless_issue_checks_out_the_fresh_base_detached_and_cuts_nothing() {
        // `produces: result`: the worktree is detached at the freshly-fetched
        // base, not the clone's stale `main`, and no branch is created, both
        // for a new worktree and for one a previous issue left on its branch.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, fresh, _stale) = stale_clone_fixture("detached");
        let wt = root.join("wt-alpha");
        let before = local_branches(&machine);

        let sha = sync_detached_worktree(&Host::Local, &machine_at(&machine), &wt, "main").unwrap();
        assert_eq!(sha, fresh, "the checkout must be at the freshly-fetched origin/main");
        assert_eq!(head_ref(&wt), "HEAD", "the worktree must be detached");
        assert_eq!(rev_parse(&wt, "HEAD"), fresh);
        verify_worktree_at_commit(&Host::Local, &wt, &sha).unwrap();
        assert_eq!(local_branches(&machine), before, "no branch may be cut");

        // The same worktree, last used on a task branch, goes back detached.
        assert_git_ok(&run_git_in(&wt, &["checkout", "-q", "-b", "shelbi/earlier"]), "checkout");
        let again = sync_detached_worktree(&Host::Local, &machine_at(&machine), &wt, "main").unwrap();
        assert_eq!((again.as_str(), head_ref(&wt).as_str()), (fresh.as_str(), "HEAD"));

        // A worktree holding uncommitted work is refused, as for a branch.
        std::fs::write(wt.join("README.md"), "edited\n").unwrap();
        let err = sync_detached_worktree(&Host::Local, &machine_at(&machine), &wt, "main").unwrap_err();
        assert!(err.to_string().contains("uncommitted changes"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resuming_a_branchless_issue_keeps_its_worktree_and_recreates_a_missing_one_detached() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, fresh, _stale) = stale_clone_fixture("detached-resume");
        let wt = root.join("wt-alpha");
        let checkout = crate::branch::Checkout::Detached { base: "main".into() };
        let before = local_branches(&machine);

        // Missing: recreated detached at the fresh base, with no branch.
        sync_worktree_for_resume(&Host::Local, &machine_at(&machine), &wt, &checkout, "main").unwrap();
        assert_eq!((head_ref(&wt), rev_parse(&wt, "HEAD")), ("HEAD".to_string(), fresh.clone()));
        assert_eq!(local_branches(&machine), before);

        // Present: left exactly as the worker left it, uncommitted notes too,
        // and never reattached to a branch.
        std::fs::write(wt.join("notes.md"), "in flight\n").unwrap();
        sync_worktree_for_resume(&Host::Local, &machine_at(&machine), &wt, &checkout, "main").unwrap();
        assert_eq!(head_ref(&wt), "HEAD");
        assert_eq!(std::fs::read_to_string(wt.join("notes.md")).unwrap(), "in flight\n");
        assert_eq!(local_branches(&machine), before);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_worktree_new_branch_cut_uses_current_origin_default() {
        // Same staleness, but through the `checkout -b` path: the
        // worktree already exists from a previous task and just switches.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, fresh, _stale) = stale_clone_fixture("existing-wt");
        let wt = root.join("wt-bravo");
        assert_git_ok(
            &run_git_in(
                &machine,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "shelbi/prev-task",
                    wt.to_str().unwrap(),
                    "main",
                ],
            ),
            "pre-existing worktree",
        );

        sync_worktree(
            &project_at(&machine),
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/task-y",
            "main",
        )
        .expect("sync_worktree should succeed with a reachable origin");

        assert_eq!(
            rev_parse(&machine, "shelbi/task-y"),
            fresh,
            "checkout -b path must also cut from freshly-fetched origin/main"
        );
        let out = run_git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_git_ok(&out, "worktree HEAD");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "shelbi/task-y");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failing_fetch_aborts_without_cutting() {
        // Acceptance criterion: a failing fetch aborts the dispatch — no
        // branch is cut from the stale ref, no worktree materializes.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, _fresh, _stale) = stale_clone_fixture("fetch-fail");
        // Simulate offline/auth failure: origin exists but is unreachable.
        assert_git_ok(
            &run_git_in(
                &machine,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "/nonexistent/shelbi-gone.git",
                ],
            ),
            "break origin",
        );
        let wt = root.join("wt-charlie");

        let err = sync_worktree(
            &project_at(&machine),
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/task-z",
            "main",
        )
        .expect_err("unreachable origin must abort the sync");
        let msg = err.to_string();
        assert!(
            msg.contains("fetch"),
            "error must name the failing fetch: {msg}"
        );
        assert!(
            msg.contains("main"),
            "error must name the base branch: {msg}"
        );
        assert!(
            !ref_exists(&machine, "refs/heads/shelbi/task-z"),
            "no branch may be cut from the stale ref"
        );
        assert!(!wt.exists(), "no worktree may be created on a failed fetch");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_origin_repo_falls_back_to_local_default() {
        // Local-only project (or test fixture) with no `origin` remote:
        // the local default IS the source of truth, so the cut proceeds
        // from it — no fetch, no error.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let root = fresh_root("no-origin");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert_git_ok(
            &run_git_in(&repo, &["init", "-q", "-b", "main"]),
            "git init",
        );
        commit_file(&repo, "README.md", "# repo\n", "initial");
        let local_main = rev_parse(&repo, "main");
        let wt = root.join("wt-delta");

        sync_worktree(
            &project_at(&repo),
            &Host::Local,
            &machine_at(&repo),
            &wt,
            "shelbi/task-l",
            "main",
        )
        .expect("no-origin repo must fall back to the local default");
        assert_eq!(rev_parse(&repo, "shelbi/task-l"), local_main);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_branch_needs_no_fetch() {
        // The hub-cut flow: `ensure_branch_for_in_progress` already cut
        // the branch in this repo, so sync just checks it out — even when
        // origin is unreachable, because no fresh cut happens.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, _fresh, stale) = stale_clone_fixture("branch-exists");
        assert_git_ok(
            &run_git_in(&machine, &["branch", "shelbi/pre-cut", "main"]),
            "pre-cut branch",
        );
        assert_git_ok(
            &run_git_in(
                &machine,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "/nonexistent/shelbi-gone.git",
                ],
            ),
            "break origin",
        );
        let wt = root.join("wt-echo");

        sync_worktree(
            &project_at(&machine),
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/pre-cut",
            "main",
        )
        .expect("existing branch must check out without fetching");
        assert_eq!(rev_parse(&machine, "shelbi/pre-cut"), stale);
        let out = run_git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_git_ok(&out, "worktree HEAD");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "shelbi/pre-cut"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The relaunch the quit race produces: a supervisor redispatching a
    /// workspace after the quit began stands down without touching anything.
    #[test]
    fn a_dispatch_during_a_project_quit_is_cancelled_before_it_starts() {
        let _env = crate::test_lock::acquire();
        let root = std::env::temp_dir().join(format!(
            "shelbi-dispatch-mid-quit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let machine_repo = root.join("repo");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let project = dispatch_project(&machine_repo, "claude", Vec::new());
        let phase = crate::cancel::begin_quit(&project.name);
        let result = start_workspace_on_task(StartSpec {
            project: &project,
            workspace: &project.workspaces[0],
            task_id: "task-raced",
            checkout: &crate::branch::Checkout::Branch("shelbi/task-raced".into()),
            task_body: "",
            agent: None,
            launch_override: None,
            fresh_dispatch: true,
            started_by: StartedBy::User,
        });
        drop(phase);

        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);

        assert!(matches!(result, Err(Error::Cancelled(_))), "{:?}", result.err());
        assert!(!machine_repo.exists(), "the cancelled dispatch touched no worktree");
    }

    #[test]
    fn sync_failure_emits_dispatch_event_and_aborts_start() {
        // Acceptance criterion: the aborted dispatch is VISIBLE — a
        // `dispatch … status=sync-failed` line lands in events.log, so
        // `shelbi events tail` / the orchestrator see the stall instead of
        // silently getting a stale-based branch.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (root, machine_repo, _fresh, _stale) = stale_clone_fixture("event");
        assert_git_ok(
            &run_git_in(
                &machine_repo,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "/nonexistent/shelbi-gone.git",
                ],
            ),
            "break origin",
        );
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let project = dispatch_project(&machine_repo, "claude", Vec::new());

        let result = start_workspace_on_task(StartSpec {
            project: &project,
            workspace: &project.workspaces[0],
            task_id: "task-ev",
            checkout: &crate::branch::Checkout::Branch("shelbi/task-ev".into()),
            task_body: "",
            agent: None,
            launch_override: None,
            fresh_dispatch: true,
            started_by: StartedBy::User,
        });

        let events = std::fs::read_to_string(home.join("events.log")).unwrap_or_default();

        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }

        assert!(
            result.is_err(),
            "start must abort when the sync fetch fails"
        );
        let line = events
            .lines()
            .find(|l| l.contains(" dispatch ") && l.contains("task=task-ev"))
            .unwrap_or_else(|| panic!("expected a dispatch event line, got: {events}"));
        assert!(line.contains("workspace=alice"), "line: {line}");
        assert!(line.contains("status=sync-failed"), "line: {line}");
        assert!(
            !ref_exists(&machine_repo, "refs/heads/shelbi/task-ev"),
            "no branch may be cut when the dispatch aborts"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A one-machine (`hub`) project with a single workspace `alice` carrying
    /// `tags`, whose runner launches `runner_command` — enough for
    /// [`start_workspace_on_task`] to reach the worktree sync.
    fn dispatch_project(machine_repo: &std::path::Path, runner_command: &str, tags: Vec<String>) -> Project {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            shelbi_core::AgentRunnerSpec {
                command: runner_command.into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "synccut".into(),
            label: None,
            display_name: None,
            repo: machine_repo.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: machine_repo.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: shelbi_core::OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "alice".into(),
                machine: "hub".into(),
                tags,
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            // NOT "auto": keeps `require_auto_mode_supported` from probing
            // the host's claude binary — these tests are about the sync step.
            workspace_permissions_mode: Some("acceptEdits".into()),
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

    fn head_ref(wt: &std::path::Path) -> String {
        let out = run_git_in(wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_git_ok(&out, "worktree HEAD");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The observed `review-load-branch-in-use` shape: task branch
    /// `shelbi/feat` is pushed to origin and checked out in the machine's own
    /// (hub) checkout, and another clone has since advanced it on origin, so
    /// the remote tip is ahead of the hub's local ref. Returns
    /// `(root, machine_repo, remote_tip)`.
    fn branch_in_use_fixture(label: &str) -> (PathBuf, PathBuf, String) {
        let (root, machine, _fresh, _stale) = stale_clone_fixture(label);
        assert_git_ok(
            &run_git_in(&machine, &["checkout", "-q", "-b", "shelbi/feat"]),
            "hub checks out the task branch",
        );
        commit_file(&machine, "feat.txt", "v1\n", "feat v1");
        assert_git_ok(
            &run_git_in(&machine, &["push", "-q", "origin", "shelbi/feat"]),
            "push task branch",
        );

        let writer = root.join("writer");
        assert_git_ok(&run_git_in(&writer, &["fetch", "-q", "origin"]), "writer fetch");
        assert_git_ok(
            &run_git_in(
                &writer,
                &["checkout", "-q", "-b", "shelbi/feat", "origin/shelbi/feat"],
            ),
            "writer checks out the task branch",
        );
        commit_file(&writer, "feat.txt", "v2\n", "feat v2");
        assert_git_ok(
            &run_git_in(&writer, &["push", "-q", "origin", "shelbi/feat"]),
            "writer pushes past the hub",
        );
        let remote_tip = rev_parse(&writer, "HEAD");
        assert_ne!(
            rev_parse(&machine, "refs/heads/shelbi/feat"),
            remote_tip,
            "fixture must put origin ahead of the hub's local branch"
        );
        (root, machine, remote_tip)
    }

    #[test]
    fn review_sync_serves_remote_tip_while_branch_is_checked_out_in_hub() {
        // review-load-branch-in-use: an existing review worktree (idle,
        // detached at main) loads a branch the hub checkout holds. A plain
        // `git checkout <branch>` dies with "already used by worktree"; the
        // review sync must detach at the remote tip instead.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, remote_tip) = branch_in_use_fixture("review-in-use");
        let wt = root.join("wt-review");
        assert_git_ok(
            &run_git_in(
                &machine,
                &["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "main"],
            ),
            "idle review worktree",
        );
        // The bug's precondition: the named checkout is refused.
        assert!(
            !run_git_in(&wt, &["checkout", "-q", "shelbi/feat"]).status.success(),
            "fixture must reproduce git refusing the in-use branch"
        );

        let served = sync_review_worktree(
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/feat",
            "main",
        )
        .expect("review sync must not be blocked by the hub holding the branch");

        assert_eq!(served, remote_tip, "review serves the branch's remote tip");
        assert_eq!(rev_parse(&wt, "HEAD"), remote_tip);
        assert_eq!(head_ref(&wt), "HEAD", "review worktree is detached");
        assert_eq!(
            head_ref(&machine),
            "shelbi/feat",
            "the hub checkout keeps its branch"
        );
        verify_worktree_at_commit(&Host::Local, &wt, &served).unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_review_session_coming_back_keeps_the_commit_its_uncommitted_files_are_on() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, _) = branch_in_use_fixture("review-dirty");
        let wt = root.join("wt-review");
        assert_eq!(commit_under_user_work(&Host::Local, &wt), None, "no worktree yet");
        assert_git_ok(
            &run_git_in(&machine, &["worktree", "add", "-q", "--detach", wt.to_str().unwrap(), "main"]),
            "review worktree",
        );
        std::fs::create_dir_all(wt.join(".shelbi")).unwrap();
        std::fs::write(wt.join(".shelbi/review-path"), "/\n").unwrap();
        assert_eq!(commit_under_user_work(&Host::Local, &wt), None, "Shelbi's own files don't count");
        std::fs::write(wt.join("notes.txt"), "found a bug\n").unwrap();
        assert_eq!(commit_under_user_work(&Host::Local, &wt), Some(rev_parse(&wt, "HEAD")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn review_sync_creates_a_missing_worktree_detached_at_remote_tip() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let (root, machine, remote_tip) = branch_in_use_fixture("review-missing");
        let wt = root.join("wt-review");

        let served = sync_review_worktree(
            &Host::Local,
            &machine_at(&machine),
            &wt,
            "shelbi/feat",
            "main",
        )
        .expect("review sync must create the worktree detached");

        assert_eq!(served, remote_tip);
        assert_eq!(rev_parse(&wt, "HEAD"), remote_tip);
        assert_eq!(head_ref(&wt), "HEAD");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn review_sync_without_origin_serves_the_local_branch_tip() {
        // Local-only project: no origin to fetch, so the local branch is the
        // source of truth — still detached, still unblocked by the main
        // checkout holding it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let root = fresh_root("review-no-origin");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert_git_ok(&run_git_in(&repo, &["init", "-q", "-b", "main"]), "git init");
        commit_file(&repo, "README.md", "# repo\n", "initial");
        assert_git_ok(
            &run_git_in(&repo, &["checkout", "-q", "-b", "shelbi/feat"]),
            "main checkout holds the task branch",
        );
        commit_file(&repo, "feat.txt", "v1\n", "feat v1");
        let local_tip = rev_parse(&repo, "shelbi/feat");
        let wt = root.join("wt-review");

        let served = sync_review_worktree(
            &Host::Local,
            &machine_at(&repo),
            &wt,
            "shelbi/feat",
            "main",
        )
        .expect("no-origin review sync must serve the local branch");

        assert_eq!(served, local_tip);
        assert_eq!(rev_parse(&wt, "HEAD"), local_tip);
        assert_eq!(head_ref(&wt), "HEAD");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn review_load_dispatch_passes_sync_while_branch_is_checked_out_elsewhere() {
        // End to end through `start_workspace_on_task`, the chokepoint every
        // review load funnels through: a `review`-tagged slot loading a
        // branch the hub checkout holds gets past the sync and the
        // post-checkout verification. The runner binary is deliberately
        // missing so the dispatch stops at the next step, before any pane.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (root, machine_repo, remote_tip) = branch_in_use_fixture("review-dispatch");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let project = dispatch_project(
            &machine_repo,
            "shelbi-test-missing-runner-binary",
            vec!["review".into()],
        );
        let wt = workspace_worktree(&project.machines[0], &project.workspaces[0]);

        let result = start_workspace_on_task(StartSpec {
            project: &project,
            workspace: &project.workspaces[0],
            task_id: "task-rv",
            checkout: &crate::branch::Checkout::Branch("shelbi/feat".into()),
            task_body: "",
            agent: None,
            launch_override: None,
            fresh_dispatch: true,
            started_by: StartedBy::User,
        });

        let events = std::fs::read_to_string(home.join("events.log")).unwrap_or_default();

        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }

        let err = result.expect_err("the missing runner binary must stop the dispatch");
        assert!(
            err.to_string().contains("shelbi-test-missing-runner-binary"),
            "dispatch must fail at the runner check, past the sync: {err}"
        );
        assert!(
            !events.contains("status=sync-failed") && !events.contains("status=branch-mismatch"),
            "review load must not fail its worktree sync: {events}"
        );
        assert_eq!(rev_parse(&wt, "HEAD"), remote_tip);
        assert_eq!(head_ref(&wt), "HEAD");
        assert_eq!(head_ref(&machine_repo), "shelbi/feat");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_keeps_pr_bodies_with_their_own_task() {
        // End to end through `start_workspace_on_task`. The runner binary is
        // deliberately missing, so each dispatch stops right after the claim,
        // before any pane.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (root, machine_repo, _fresh, _stale) = stale_clone_fixture("pr-body-claim");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let prev_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let project = dispatch_project(
            &machine_repo,
            "shelbi-test-missing-runner-binary",
            Vec::new(),
        );
        let wt = workspace_worktree(&project.machines[0], &project.workspaces[0]);
        let wt_str = wt.to_string_lossy().into_owned();
        let dispatch = |task_id: &str, branch: &str| {
            let checkout = crate::branch::Checkout::Branch(branch.into());
            let _ = start_workspace_on_task(StartSpec {
                project: &project,
                workspace: &project.workspaces[0],
                task_id,
                checkout: &checkout,
                task_body: "",
                agent: None,
                launch_override: None,
                fresh_dispatch: true,
                started_by: StartedBy::User,
            });
        };
        let body_for = |task_id: &str| {
            crate::git::compose_pr_body(&Host::Local, &wt_str, task_id, "DEFAULT BODY", "/t.md")
        };
        let write_body = |contents: &str| {
            std::fs::write(wt.join(crate::git::PR_BODY_WORKTREE_PATH), contents).unwrap();
        };

        // Task A's worker writes a body, and it's what A's PR uses.
        dispatch("task-a", "shelbi/task-a");
        write_body("BODY FOR A");
        let a_first = body_for("task-a");

        // A comes back to the same worktree (a bounce, a redispatch, a gate on
        // the same slot): its body survives.
        dispatch("task-a", "shelbi/task-a");
        let a_again = body_for("task-a");

        // Task B lands on the worktree: A's body is gone, B gets the default.
        dispatch("task-b", "shelbi/task-b");
        let b_without_body = body_for("task-b");
        let stale_cleared = !wt.join(crate::git::PR_BODY_WORKTREE_PATH).exists();

        // B's worker writes its own. A's late `open_pr` can't take B's body.
        write_body("BODY FOR B");
        let b_with_body = body_for("task-b");
        let a_after_b = body_for("task-a");

        match prev_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }

        assert!(a_first.starts_with("BODY FOR A"), "{a_first}");
        assert!(a_again.starts_with("BODY FOR A"), "{a_again}");
        assert!(stale_cleared, "dispatching task-b must clear task-a's body");
        assert!(b_without_body.starts_with("DEFAULT BODY"), "{b_without_body}");
        assert!(b_with_body.starts_with("BODY FOR B"), "{b_with_body}");
        assert!(a_after_b.starts_with("DEFAULT BODY"), "{a_after_b}");

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod review_ready_notes_tests {
    //! Pure-function tests for [`review_ready_notes`] — the distillation of a
    //! task body into the `review-ready` signal's `notes=` payload. No I/O, so
    //! they run everywhere.
    use super::review_ready_notes;

    #[test]
    fn prefers_acceptance_criteria_bullets_flattened() {
        let body = "\
Some intro prose about the change.

## Acceptance Criteria
- [ ] A review-ready event fires when the server is up
- [x] It carries the pane target and worktree path
- Nothing is emitted for the pending-load state

## Technical Details
- irrelevant follow-on section
";
        let notes = review_ready_notes(body);
        assert_eq!(
            notes,
            "A review-ready event fires when the server is up; \
             It carries the pane target and worktree path; \
             Nothing is emitted for the pending-load state"
        );
        // The trailing Technical Details section must not bleed in.
        assert!(!notes.contains("irrelevant"));
    }

    #[test]
    fn strips_ordered_markers_and_matches_heading_case_insensitively() {
        let body = "\
### acceptance criteria
1. first check
2) second check
";
        assert_eq!(review_ready_notes(body), "first check; second check");
    }

    #[test]
    fn falls_back_to_first_prose_paragraph_without_criteria() {
        let body = "\
# Title heading

This is the summary paragraph
spanning two lines.

More detail that should not be included.
";
        assert_eq!(
            review_ready_notes(body),
            "This is the summary paragraph spanning two lines."
        );
    }

    #[test]
    fn empty_when_body_is_all_structure() {
        // No criteria section and no prose — location alone still ships.
        assert_eq!(review_ready_notes("## Heading only\n\n---\n"), "");
        assert_eq!(review_ready_notes(""), "");
    }
}

#[cfg(test)]
mod handoff_readiness_git_tests {
    //! Real-git tests for [`verify_worktree_ready_for_handoff`] — the pre-push
    //! gate that refuses to turn a ready marker into a handoff on an uncommitted
    //! or empty branch. Each provisions a working repo and exercises one verdict.
    //! Skipped silently when `git` isn't on PATH.
    use super::rebase_git_tests::{commit_file, git_available, init_repo, run_git_in};
    use super::*;

    #[test]
    fn ready_when_branch_has_commits_ahead_and_clean_tree() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ready-ahead");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "hi\n", "feature work");

        assert_eq!(
            verify_worktree_ready_for_handoff(&Host::Local, &repo, "feature", "main"),
            HandoffReadiness::Ready,
        );
    }

    #[test]
    fn uncommitted_user_changes_block_but_shelbi_footprint_does_not() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ready-dirty");
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_file(&repo, "feature.txt", "hi\n", "feature work");

        // shelbi's own footprint alone must NOT count as uncommitted work:
        // the `.claude/` deploy files plus everything in the `.shelbi/` runtime
        // scratch, which now includes the per-worktree handoff markers.
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::write(repo.join(".claude").join("settings.json"), "{}\n").unwrap();
        std::fs::create_dir_all(repo.join(".shelbi").join("messages")).unwrap();
        std::fs::write(repo.join(".shelbi").join("pr-body.md"), "pr\n").unwrap();
        std::fs::write(repo.join(".shelbi").join("shelbi-ready"), "feature\n").unwrap();
        assert_eq!(
            verify_worktree_ready_for_handoff(&Host::Local, &repo, "feature", "main"),
            HandoffReadiness::Ready,
            "shelbi's .claude/.shelbi footprint must not count as dirty",
        );

        // Two genuine user changes: one untracked, one modified-tracked.
        std::fs::write(repo.join("feature.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "new\n").unwrap();
        assert_eq!(
            verify_worktree_ready_for_handoff(&Host::Local, &repo, "feature", "main"),
            HandoffReadiness::UncommittedChanges { files: 2 },
        );
    }

    #[test]
    fn empty_branch_equal_to_base_is_refused() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ready-empty");
        // Branch cut from main with no new commits: tip == main.
        run_git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        assert_eq!(
            verify_worktree_ready_for_handoff(&Host::Local, &repo, "feature", "main"),
            HandoffReadiness::NoCommitsAhead,
        );
    }

    #[test]
    fn already_merged_branch_behind_base_is_allowed_not_refused() {
        // A branch whose work already landed on base (base advanced strictly
        // ahead of the branch tip, which has no unique commits) legitimately has
        // nothing to push — it must be allowed through, NOT refused as empty.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = init_repo("ready-merged");
        // `feature` sits at main's initial commit; main then advances.
        run_git_in(&repo, &["branch", "feature"]);
        commit_file(&repo, "more.txt", "more\n", "advance main");

        // ahead(main..feature)=0, behind(feature..main)=1 → already merged.
        assert_eq!(
            verify_worktree_ready_for_handoff(&Host::Local, &repo, "feature", "main"),
            HandoffReadiness::Ready,
        );
    }
}

#[cfg(test)]
mod live_delivery_tests {
    //! `deliver_when_live` / `finish_live_delivery`: a launch's startup prompt
    //! goes out only once the session is live and ready, retries while the
    //! launch is still binding, and a launch that never comes up is recorded as
    //! `status=stalled` (`reopen-dev-resume-races-launch`).
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    const POLL: Duration = Duration::from_millis(1);

    fn submitted() -> crate::submit::SubmitStatus {
        crate::submit::SubmitStatus::Submitted {
            detail: "busy_footer_observed",
        }
    }

    fn no_live_session() -> Error {
        Error::Other("no live session `shelbi/ws/alpha` to send to".into())
    }

    #[test]
    fn a_delivery_that_races_the_launch_is_retried_until_the_session_binds() {
        // The reopen bug: the readiness gate passed before the new session was
        // bound, so the paste found no live session. Those attempts must be
        // retried — not fail the resume — and the prompt lands once it binds.
        let deliveries = Cell::new(0u32);
        let outcome = deliver_when_live(
            Instant::now() + crate::TEST_WAIT,
            POLL,
            |_| Ok(true),
            || deliveries.get() > 2,
            || {
                deliveries.set(deliveries.get() + 1);
                if deliveries.get() <= 2 {
                    Err(no_live_session())
                } else {
                    Ok(submitted())
                }
            },
        );
        assert!(
            matches!(outcome, LiveDelivery::Delivered(s) if s == submitted()),
            "{outcome:?}"
        );
        assert_eq!(deliveries.get(), 3, "two raced attempts, then the delivery");
    }

    #[test]
    fn a_session_that_never_comes_up_is_unreachable_not_delivered() {
        let deliveries = Cell::new(0u32);
        let outcome = deliver_when_live(
            Instant::now() + crate::TEST_WAIT,
            POLL,
            // The readiness wait burns its budget and gives up.
            |_| Ok(false),
            || false,
            || {
                deliveries.set(deliveries.get() + 1);
                Ok(submitted())
            },
        );
        assert!(
            matches!(outcome, LiveDelivery::Unreachable { last_error: None }),
            "{outcome:?}"
        );
        assert_eq!(deliveries.get(), 0, "nothing is typed into a session that never came up");
    }

    #[test]
    fn retries_stop_at_the_deadline_with_the_last_error() {
        let outcome = deliver_when_live(
            Instant::now() + Duration::from_millis(30),
            POLL,
            |_| Ok(true),
            || false,
            || Err(no_live_session()),
        );
        match outcome {
            LiveDelivery::Unreachable { last_error: Some(e) } => {
                assert!(e.contains("no live session"), "{e}")
            }
            other => panic!("expected Unreachable with the last error, got {other:?}"),
        }
    }

    #[test]
    fn a_live_session_that_never_gets_ready_is_not_ready() {
        let outcome = deliver_when_live(
            Instant::now() + crate::TEST_WAIT,
            POLL,
            |_| Ok(false),
            || true,
            || Ok(submitted()),
        );
        assert!(matches!(outcome, LiveDelivery::NotReady), "{outcome:?}");
    }

    #[test]
    fn a_delivery_error_against_a_live_session_is_not_retried() {
        let deliveries = Cell::new(0u32);
        let outcome = deliver_when_live(
            Instant::now() + crate::TEST_WAIT,
            POLL,
            |_| Ok(true),
            || true,
            || {
                deliveries.set(deliveries.get() + 1);
                Err(Error::Other("pasting into session: broken pipe".into()))
            },
        );
        assert!(matches!(outcome, LiveDelivery::Failed(_)), "{outcome:?}");
        assert_eq!(deliveries.get(), 1);
    }

    #[test]
    fn a_readiness_error_while_the_launch_settles_is_retried() {
        // The trust-dialog Enter can hit the gap between a stale read and the
        // new session binding; that is the same race, so it retries.
        let waits = Cell::new(0u32);
        let outcome = deliver_when_live(
            Instant::now() + crate::TEST_WAIT,
            POLL,
            |_| {
                waits.set(waits.get() + 1);
                if waits.get() == 1 {
                    Err(Error::Other("no live session `x` to send Enter to".into()))
                } else {
                    Ok(true)
                }
            },
            || waits.get() > 1,
            || Ok(submitted()),
        );
        assert!(matches!(outcome, LiveDelivery::Delivered(_)), "{outcome:?}");
        assert_eq!(waits.get(), 2);
    }

    fn with_home<T>(tag: &str, f: impl FnOnce() -> T) -> T {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-live-delivery-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let out = f();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
        out
    }

    fn events() -> String {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
    }

    #[test]
    fn an_unreachable_resume_records_stalled_for_the_workspace() {
        with_home("unreachable", || {
            let addr = SessionTarget::slot("shelbi-demo", "alpha");
            let res = finish_live_delivery(
                "demo",
                &addr,
                "t-1",
                "alpha",
                LiveDelivery::Unreachable {
                    last_error: Some("no live session".into()),
                },
            );
            assert!(res.is_err(), "an undelivered prompt fails the launch");
            let log = events();
            assert!(
                log.contains("task=t-1 workspace=alpha status=stalled detail=session_unreachable"),
                "log:\n{log}"
            );
        });
    }

    #[test]
    fn a_delivered_prompt_records_confirmed_not_stalled() {
        with_home("delivered", || {
            let addr = SessionTarget::slot("shelbi-demo", "alpha");
            finish_live_delivery("demo", &addr, "t-1", "alpha", LiveDelivery::Delivered(submitted()))
                .expect("a submitted prompt completes the launch");
            let log = events();
            assert!(log.contains("status=confirmed"), "log:\n{log}");
            assert!(!log.contains("status=stalled"), "log:\n{log}");
        });
    }

    #[test]
    fn every_undelivered_outcome_records_stalled() {
        for (outcome, detail) in [
            (LiveDelivery::NotReady, "readiness_timeout"),
            (LiveDelivery::Failed("boom".into()), "delivery_failed"),
        ] {
            with_home(detail, || {
                let addr = SessionTarget::slot("shelbi-demo", "alpha");
                assert!(finish_live_delivery("demo", &addr, "t-1", "alpha", outcome).is_err());
                let log = events();
                assert!(
                    log.contains(&format!("status=stalled detail={detail}")),
                    "log:\n{log}"
                );
            });
        }
    }
}
