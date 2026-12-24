//! Which conversation a worker's launch runs in, for the runners whose
//! conversations Shelbi knows by id (`docs:Plans/llm-session-resume.md`). This
//! is about Claude and Grok, whose conversations Shelbi names. Codex names its
//! own, and [`super::codex_session`] finds out which is which.
//!
//! A new session gets an id of Shelbi's own (`--session-id <uuid>`),
//! kept in the workspace's ledger ([`shelbi_state::agent_sessions`]). A resume
//! asks for that id back (`--resume <uuid>`), so it lands in the task's own
//! conversation whatever else has run in the folder since. It first asks the
//! workspace's host two things:
//!
//! - Which conversation the pane was last in. A `/clear` moves Claude to a new
//!   id, which the SessionStart hook writes to [`AGENT_SESSION_REL`]. Grok has no
//!   hook from Shelbi, so after its `/new` the one Shelbi named comes back.
//! - Whether that conversation is still there. Claude deletes old ones, and
//!   exits at once on an id it doesn't have. Grok stays open on a session picker
//!   that nobody answers.
//!
//! A runner can still turn the conversation down once it runs ([`refused`]).
//! The launch then starts over in a new one.
//!
//! What the next relaunch would do, as `shelbi issue show` and the clients show
//! it, is [`working_sessions`].

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};

use shelbi_app::agent_session::{AgentSessionInfo, Relaunch};
use shelbi_core::{Error, Host, Project, Result, RunnerKind};
use shelbi_state::{AgentSession, IdSource, ResumeReason, SessionPlan};

use crate::branch::Checkout;
use crate::opencode_prompt::{session_state, SessionState};
use crate::session_backend::{backend, SessionBackend, SessionTarget, SlotDeath};

/// Where the SessionStart hook writes the pane's conversation, under the
/// workspace's own directory: `<id> <source> <task> <pid>`. A `shelbi` command
/// that Codex runs writes its thread there too. A launch removes it, so what is
/// there was written since the last one.
pub(crate) const AGENT_SESSION_REL: &str = ".shelbi/agent-session";

/// Upper bound on [`PROBE`], so an unreachable host fails the resume.
const PROBE_DEADLINE: Duration = Duration::from_secs(60);

/// Prints what the SessionStart hook last wrote, and each of that conversation
/// and `$2` that is still on this machine, in Claude's home or in Grok's (whose
/// docs name another folder than the one it uses, so both count). An id is a
/// UUID, so it is in one of them at most. The last line says it got to the end.
/// It has no backslash and no single quote, which not every login shell passes on
/// the same way.
const PROBE: &str = r#"ran=
if [ -f "$1" ]; then
  line=$(head -n 1 "$1")
  ran=${line%% *}
  echo "shelbi-ran $line"
fi
for id in "$ran" "$2"; do
  [ -n "$id" ] || continue
  grok="${GROK_HOME:-$HOME/.grok}"
  for kept in "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/"$id".jsonl "$grok"/agent-host/sessions/"$id" "$grok"/sessions/*/"$id"; do
    if [ -e "$kept" ]; then echo "shelbi-kept $id"; break; fi
  done
done
echo shelbi-asked"#;

/// What a launch does about the conversation, decided before anything is
/// touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Conversation {
    /// Start a new one, for this `events.log` reason.
    New(&'static str),
    /// The task's own one can't come back, for this reason: start a new one.
    Lost(&'static str),
    /// Bring back the task's own one. `prompted` when Shelbi's startup prompt
    /// is in it, so the restart needs only [`restart_note`].
    Resume { why: ResumeReason, prompted: bool },
}

impl Conversation {
    pub(super) fn resume(self) -> Option<ResumeReason> {
        match self {
            Conversation::Resume { why, .. } => Some(why),
            Conversation::New(_) | Conversation::Lost(_) => None,
        }
    }

    /// The agent already has its instructions and the task.
    pub(super) fn is_prompted(self) -> bool {
        matches!(self, Conversation::Resume { prompted: true, .. })
    }
}

/// The task and slot a resume is for.
pub(super) struct Slot<'a> {
    pub project: &'a str,
    pub workspace: &'a shelbi_core::WorkspaceSpec,
    pub task: &'a str,
    pub host: &'a Host,
    /// The workspace's own directory.
    pub dir: &'a Path,
    /// The folder the agent runs in: the same one, or a No Git project's.
    pub cwd: &'a Path,
}

/// Decide how `slot`'s task comes back on `runner`, which mints its session
/// ids. An error means the host couldn't be asked.
pub(super) fn plan_resume(
    slot: &Slot<'_>,
    runner: &shelbi_core::AgentRunnerSpec,
    why: ResumeReason,
) -> Result<Conversation> {
    // The user's own flags say which conversation to run.
    if shelbi_agent::picks_own_session(runner) {
        return Ok(Conversation::Resume { why, prompted: false });
    }
    let kind = shelbi_agent::RunnerAdapter::for_spec(runner).kind();
    let recorded = || -> Result<Option<AgentSession>> {
        let mut ledger = shelbi_state::load_agent_sessions(slot.project, &slot.workspace.name)?;
        if why == ResumeReason::Switch {
            // A switch to another runner that didn't start, going back: the
            // failed launch is the newest, and the conversation is this one's.
            if let Some(session) = ledger.session_mut(slot.task, kind) {
                return Ok(Some(session.clone()));
            }
        }
        Ok(ledger.tasks.remove(slot.task))
    };
    let Some(before) = recorded()? else {
        return Ok(Conversation::Resume { why, prompted: false });
    };
    if let Some(why) = left_behind(&before, kind, slot.workspace) {
        return Ok(Conversation::Lost(why));
    }

    let found = ask_host(slot.host, slot.dir, before.id.as_deref())?;
    if let Some(ran) = &found.ran {
        ran.adopt(slot.project, &slot.workspace.name, &slot.workspace.machine)?;
    }
    let Some(session) = recorded()? else {
        return Ok(Conversation::Resume { why, prompted: false });
    };
    Ok(match session.id {
        None => Conversation::Resume { why, prompted: false },
        Some(id) if !found.kept.contains(&id) => Conversation::Lost("transcript-missing"),
        // A conversation Claude started itself (a `/clear`) never got the
        // startup prompt.
        Some(_) => Conversation::Resume { why, prompted: session.id_source == IdSource::Minted },
    })
}

/// Why `session` can't come back in a launch on `runner` in `workspace`, before
/// anyone looks for it: it was on another runner, or its transcript is on
/// another machine.
pub(super) fn left_behind(
    session: &AgentSession,
    runner: RunnerKind,
    workspace: &shelbi_core::WorkspaceSpec,
) -> Option<&'static str> {
    if session.runner != runner {
        return Some("runner-changed");
    }
    let moved = session.machine.as_ref().is_some_and(|m| *m != workspace.machine);
    moved.then_some("machine-changed")
}

/// The session of every slot that holds an issue, and what its next relaunch
/// would do. An issue Shelbi has recorded no launch for has none.
///
/// It asks no host, so it can't know that a conversation has since been deleted:
/// [`plan_resume`] finds that out.
pub fn working_sessions(project: &Project, occupancy: &shelbi_state::BoardOccupancy) -> Vec<AgentSessionInfo> {
    let held = occupancy.working().chain(occupancy.serving());
    held.filter_map(|tf| {
        let workspace = project.workspace(tf.task.assigned_to.as_deref()?)?;
        let mut ledger = shelbi_state::load_agent_sessions(&project.name, &workspace.name).ok()?;
        let session = ledger.tasks.remove(&tf.task.id)?;
        Some(AgentSessionInfo {
            task_id: tf.task.id.clone(),
            workspace: workspace.name.clone(),
            runner: session.runner,
            relaunch: next_relaunch(project, workspace, &tf.task, &session),
            id: session.id,
        })
    })
    .collect()
}

fn next_relaunch(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task: &shelbi_core::Issue,
    session: &AgentSession,
) -> Relaunch {
    // A review slot is loaded again, which starts a new conversation.
    if project.effective_tags(workspace).contains("review") {
        return Relaunch::StartsOver;
    }
    let agent = crate::dispatch::resolve_active_agent(&project.name, task);
    let launch = super::resolve_session_launch(project, workspace, Some(&agent), &task.id, task.launch.as_ref());
    let Ok(launch) = launch else { return Relaunch::StartsOver };
    let adapter = shelbi_agent::RunnerAdapter::for_spec(&launch.runner);
    if left_behind(session, adapter.kind(), workspace).is_some() {
        return Relaunch::StartsOver;
    }
    // The user's own flags may name another conversation than the recorded one.
    if session.id.is_some() && !shelbi_agent::picks_own_session(&launch.runner) {
        Relaunch::Resumes
    } else if adapter.resume_strategy() == shelbi_agent::ResumeStrategy::Transcript {
        Relaunch::Continues
    } else {
        Relaunch::StartsOver
    }
}

/// [`shelbi_app::board::read_open_board`], with the sessions of the slots at
/// work on it.
pub fn read_board_with_sessions(project: &str) -> shelbi_app::board::BoardRead {
    let mut read = shelbi_app::board::read_open_board(project);
    if let shelbi_app::board::BoardOutcome::Warm { base_tasks, .. } = &read.board {
        read.sessions = shelbi_state::load_project(project).ok().map(|project| {
            let assigned = base_tasks.iter().filter(|tf| tf.task.assigned_to.is_some()).cloned().collect();
            let occupancy = shelbi_state::BoardOccupancy::from_board(&project, assigned);
            working_sessions(&project, &occupancy)
        });
    }
    read
}

/// [`plan_resume`] for OpenCode, whose session always comes back under the id
/// Shelbi derived for it. It needs only [`restart_note`] when OpenCode says that
/// session has had a turn: its first one was the startup prompt.
pub(super) fn plan_opencode_resume(slot: &Slot<'_>, command: &str, why: ResumeReason) -> Conversation {
    let id = shelbi_state::load_agent_sessions(slot.project, &slot.workspace.name)
        .ok()
        .and_then(|mut ledger| ledger.session_mut(slot.task, RunnerKind::OpenCode)?.id.clone());
    let prompted = id.is_some_and(|id| {
        matches!(session_state(slot.host, command, &id), SessionState::Exists { last_turn: Some(_) })
    });
    Conversation::Resume { why, prompted }
}

/// Whether the session launched on `plan` at or after `since` has already ended
/// because its runner wouldn't bring the conversation back.
///
/// A conversation Shelbi has an id for is given up only when the runner says it
/// doesn't know it: any other failure (signed out, no network) would hit a new
/// conversation too, and this one should still be there afterwards. Without an
/// id there is nothing to lose by starting over. Only a local session's end can
/// be read; [`plan_resume`] has looked for the conversation on any host.
pub(super) fn refused(host: &Host, addr: &SessionTarget, plan: &SessionPlan, since: DateTime<Utc>) -> bool {
    if !plan.resumes() || !backend().ended_since(host, addr, since) {
        return false;
    }
    backend().slot_death(host, addr) == SlotDeath::Crash
        && (plan.id().is_none() || backend().final_screen(host, addr).is_ok_and(|said| names_no_conversation(&said)))
}

/// The runner's last words say it has no such conversation: Claude's, then
/// Codex's. A narrow pane wraps them, inside a word too.
fn names_no_conversation(screen: &str) -> bool {
    let said: String = screen.split_whitespace().collect();
    ["Noconversationfound", "Nosavedsessionfound", "norolloutfound"].iter().any(|words| said.contains(words))
}

/// What the pane reported: conversation `id`, running `task`. `source` is why
/// Claude says it began, or [`super::codex_session::REPORT_SOURCE`].
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ran {
    pub id: String,
    pub source: String,
    pub task: String,
}

impl Ran {
    /// `<id> <source> <task> <pid>`. The id goes on a command line and into a
    /// glob, so only one shaped like a UUID counts.
    pub(super) fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let id = words.next().filter(|id| shelbi_state::is_session_uuid(id))?;
        Some(Self { id: id.to_string(), source: words.next()?.to_string(), task: words.next()?.to_string() })
    }

    /// Put it down as its task's conversation in Claude.
    pub(super) fn adopt(&self, project: &str, workspace: &str, machine: &str) -> Result<()> {
        shelbi_state::adopt_agent_session(project, workspace, &self.task, RunnerKind::Claude, machine, &self.id)
    }
}

/// Put down the conversation `workspace`'s Claude is in now, when it has moved to
/// another one since its launch (a `/clear`).
pub(super) fn note_live(project: &str, workspace: &shelbi_core::WorkspaceSpec, host: &Host, dir: &Path) -> Result<()> {
    match ask_host(host, dir, None)?.ran {
        Some(ran) if ran.source != super::codex_session::REPORT_SOURCE => {
            ran.adopt(project, &workspace.name, &workspace.machine)
        }
        _ => Ok(()),
    }
}

/// Whether conversation `id`, last run in `dir`, is still on `host`.
pub(crate) fn is_kept(host: &Host, dir: &Path, id: &str) -> Result<bool> {
    Ok(ask_host(host, dir, Some(id))?.kept.iter().any(|kept| kept == id))
}

#[derive(Debug, Default)]
struct Found {
    ran: Option<Ran>,
    /// The ids whose conversations are still on the host.
    kept: Vec<String>,
}

/// Run [`PROBE`] on `host`, under the login shell the pane runs under, so
/// both see the same `CLAUDE_CONFIG_DIR`.
fn ask_host(host: &Host, dir: &Path, id: Option<&str>) -> Result<Found> {
    let quoted = |s: &str| shelbi_agent::shell_escape(s);
    let script = format!(
        "exec sh -c {} sh {} {}",
        quoted(PROBE),
        quoted(&dir.join(AGENT_SESSION_REL).to_string_lossy()),
        quoted(id.unwrap_or_default()),
    );
    let failed = |why: String| Error::Other(format!("couldn't look for the session's saved conversation: {why}"));
    let out = crate::git::run_login_shell_script_with_deadline(host, &script, PROBE_DEADLINE)
        .map_err(|e| failed(e.to_string()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found = Found::default();
    let mut asked = false;
    // A login shell may print lines of its own.
    for line in text.lines().map(str::trim) {
        if let Some(ran) = line.strip_prefix("shelbi-ran ") {
            found.ran = Ran::parse(ran);
        } else if let Some(id) = line.strip_prefix("shelbi-kept ") {
            found.kept.push(id.to_string());
        } else {
            asked |= line == "shelbi-asked";
        }
    }
    if !asked {
        return Err(failed(shelbi_ssh::describe_failure(host, &out)));
    }
    Ok(found)
}

/// The prompt a conversation that comes back gets. It is short because the
/// conversation already holds the instructions and the task.
pub(super) fn restart_note(task: &str, checkout: &Checkout, why: ResumeReason) -> String {
    let why = match why {
        ResumeReason::Manual => "`shelbi issue resume`",
        ResumeReason::Crash => "a crash",
        ResumeReason::Quit => "a Shelbi quit and reopen",
        ResumeReason::Reboot => "a reboot",
        ResumeReason::Reopen => "its process had ended",
        ResumeReason::Switch => "its provider or model was switched",
    };
    let (place, look) = match checkout {
        Checkout::Branch(branch) => (format!("branch `{branch}`, in the same worktree"), "`git status`"),
        Checkout::Detached { .. } => ("in the same worktree".to_string(), "`git status`"),
        Checkout::NoGit => ("in the same folder".to_string(), "the files you were changing"),
    };
    format!(
        "Shelbi restarted this session ({why}). Your conversation is intact and you are still on task \
         `{task}`, {place}. Your instructions still apply.\n\n\
         Background commands and monitors you started before the restart are gone, and so is a ready or \
         handoff marker the hub hadn't picked up. Check {look} and `shelbi job list`, start again anything you \
         need, then carry on. If the work was already finished, check it and write the marker again.\n"
    )
}

/// Write the launch's `session` line to `events.log`. Best-effort, and only for
/// the runners whose conversations Shelbi knows by id (Claude, Grok and Codex).
pub(super) fn log_conversation(slot: (&str, &str, &str), runner: RunnerKind, chosen: Conversation, by_id: bool) {
    let (project, workspace, task) = slot;
    let (status, reason) = match chosen {
        Conversation::New(why) => ("fresh", why),
        Conversation::Lost(why) => ("unresumable", why),
        Conversation::Resume { why, .. } if by_id => ("resumed", why.as_str()),
        Conversation::Resume { .. } => ("unresumable", "no-id"),
    };
    if let Err(error) = shelbi_state::append_session_event(project, task, workspace, runner, status, reason) {
        tracing::warn!(workspace, %error, "append_session_event failed");
    }
}

#[cfg(test)]
#[path = "session_plan_tests.rs"]
mod tests;
