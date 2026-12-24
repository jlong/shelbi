//! Which conversation a worker's launch runs in, for the runners whose
//! conversations Shelbi names (Claude; `docs:Plans/llm-session-resume.md`).
//!
//! A new session gets an id of Shelbi's own (`claude --session-id <uuid>`),
//! kept in the workspace's ledger ([`shelbi_state::agent_sessions`]). A resume
//! asks for that id back (`--resume <uuid>`), so it lands in the task's own
//! conversation whatever else has run in the folder since. It first asks the
//! workspace's host two things:
//!
//! - Which conversation the pane was last in. A `/clear` moves Claude to a new
//!   id, which the SessionStart hook writes to [`AGENT_SESSION_REL`].
//! - Whether that conversation is still there. Claude deletes old ones, and
//!   exits at once on an id it doesn't have.

use std::path::Path;
use std::time::Duration;

use shelbi_core::{Error, Host, Result, RunnerKind};
use shelbi_state::{IdSource, ResumeReason};

use crate::branch::Checkout;

/// Where the SessionStart hook writes the pane's conversation, under the
/// workspace's own directory: `<id> <source> <task> <pid>`. A launch removes
/// it, so what is there was written since the last one.
pub(crate) const AGENT_SESSION_REL: &str = ".shelbi/agent-session";

/// Upper bound on [`PROBE`], so an unreachable host fails the resume.
const PROBE_DEADLINE: Duration = Duration::from_secs(60);

/// Prints what the SessionStart hook last wrote, and each of that conversation
/// and `$2` that is still on this machine. The last line says it got to the end.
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
  for kept in "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/"$id".jsonl; do
    if [ -f "$kept" ]; then echo "shelbi-kept $id"; break; fi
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
    let recorded = || -> Result<Option<shelbi_state::AgentSession>> {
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
    if before.runner != kind {
        return Ok(Conversation::Lost("runner-changed"));
    }
    if before.machine.as_ref().is_some_and(|m| *m != slot.workspace.machine) {
        return Ok(Conversation::Lost("machine-changed"));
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

/// What the SessionStart hook wrote: conversation `id`, running `task`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ran {
    id: String,
    task: String,
}

impl Ran {
    /// `<id> <source> <task> <pid>`. The id goes on a command line and into a
    /// glob, so only one shaped like a UUID counts.
    pub(super) fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let id = words.next().filter(|id| {
            id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') && !id.starts_with('-')
        })?;
        Some(Self { id: id.to_string(), task: words.nth(1)?.to_string() })
    }

    /// Put it down as its task's conversation.
    pub(super) fn adopt(&self, project: &str, workspace: &str, machine: &str) -> Result<()> {
        shelbi_state::adopt_agent_session(project, workspace, &self.task, RunnerKind::Claude, machine, &self.id)
    }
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
/// the runners whose conversations Shelbi names.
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
