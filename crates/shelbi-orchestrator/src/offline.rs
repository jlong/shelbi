//! Starting something on a machine that Tailscale says is offline.
//!
//! What **Shelbi starts by itself** (a relaunch, an active gate, the review
//! auto-loader, Zen) is refused at once with [`Error::MachineOffline`], before
//! anything changes. That isn't a failure: nothing counts it, nothing logs it,
//! and the next pass tries again once the machine is back.
//!
//! What **the user starts** gets one real SSH attempt first, because a machine
//! that only lost Tailscale's control plane reads as offline and still answers.
//! When it doesn't answer, the start is refused, and again nothing has changed.
//!
//! Without Tailscale no machine is ever offline here, so none of this runs.

use shelbi_core::{Error, Host, Project, Result, WorkspaceSpec};
use shelbi_ssh::failure::{classify_failure, FailedPart};
use shelbi_state::tailnet::{self, Failure, MachineState, Offline};

use crate::remote_session;

/// Who asked for a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartedBy {
    User,
    /// Shelbi itself, with nobody waiting for the answer.
    Shelbi,
}

impl StartedBy {
    /// Who a `start` with this `--reason` came from. Zen's are Shelbi's own.
    /// Any other start counts as the user's, the orchestrator's included,
    /// because nothing tells those apart.
    pub fn from_reason(reason: Option<&str>) -> StartedBy {
        let zen = reason.is_some_and(|r| r.starts_with("zen:") || r.starts_with("orchestrator:zen-"));
        if zen {
            StartedBy::Shelbi
        } else {
            StartedBy::User
        }
    }
}

fn host_of(project: &Project, workspace: &WorkspaceSpec) -> Option<Host> {
    project.machine(&workspace.machine).map(|m| m.host())
}

fn offline(project: &Project, workspace: &WorkspaceSpec) -> Option<Offline> {
    match tailnet::host_state(&host_of(project, workspace)?, None)? {
        MachineState::Offline(offline) => Some(offline),
        _ => None,
    }
}

/// "Tailscale last saw it 2h ago", or the other reason it's offline.
fn says_who(offline: &Offline) -> String {
    match offline.last_seen.filter(|_| !offline.expired) {
        Some(seen) => format!("Tailscale last saw it {}", tailnet::ago(seen, chrono::Utc::now())),
        None => offline.detail(chrono::Utc::now()).unwrap_or_else(|| "says Tailscale".into()),
    }
}

/// `why` as the refusal of a start on `workspace`.
fn refusal(why: &str, workspace: &WorkspaceSpec, task: &str) -> Error {
    let (name, machine) = (&workspace.name, &workspace.machine);
    Error::MachineOffline(format!(
        "{why}, so {name} can't start {task}. Nothing was changed. \
         Pick another workspace, or start it when {machine} is back."
    ))
}

/// Refuse to start `task` on `workspace` while its machine is offline. Opens no
/// connection.
pub fn refuse_if_offline(project: &Project, workspace: &WorkspaceSpec, task: &str) -> Result<()> {
    match offline(project, workspace) {
        Some(offline) => {
            let why = format!("{} is offline ({})", workspace.machine, says_who(&offline));
            Err(refusal(&why, workspace, task))
        }
        None => Ok(()),
    }
}

/// Before `task` starts on `workspace`: whether its machine can take it. Call
/// it before anything is written. For the user's own start on an offline
/// machine it makes the one real attempt, telling them through `say` first
/// since that can take 10 seconds.
pub fn check_before_start(
    project: &Project,
    workspace: &WorkspaceSpec,
    task: &str,
    by: StartedBy,
    say: &mut dyn FnMut(&str),
) -> Result<()> {
    if by == StartedBy::Shelbi {
        return refuse_if_offline(project, workspace, task);
    }
    let (Some(offline), Some(host)) = (offline(project, workspace), host_of(project, workspace)) else {
        return Ok(());
    };
    let machine = &workspace.machine;
    say(&format!("{machine} looks offline ({}). Trying it anyway…", says_who(&offline)));
    remote_session::try_host(&host).map_err(|failure| {
        let why = match (failure.part, &failure.line) {
            // It's up: SSH reached it.
            (FailedPart::SignIn, Some(line)) => format!("{machine} answered, but SSH couldn't sign in ({line})"),
            _ => format!("{machine} didn't answer"),
        };
        refusal(&why, workspace, task)
    })
}

/// What Tailscale adds to the launch of `task` on `workspace` failing with
/// `error`, as a sentence to put before it. `None` when it adds nothing.
pub fn explain_launch_failure(
    project: &Project,
    workspace: &WorkspaceSpec,
    task: &str,
    error: &str,
) -> Option<String> {
    // Only `ssh` itself exits 255. Anything else failed on the far side, where
    // a "Connection refused" can be about some other machine.
    let ssh = error.contains("exit status: 255").then(|| classify_failure(Some(255), ssh_said(error)));
    let failure = ssh
        .filter(|f| f.part == FailedPart::Ssh)
        .map(|f| Failure { part: tailnet::FailedPart::Ssh, line: f.line });
    let machine = &workspace.machine;
    match tailnet::host_state(&host_of(project, workspace)?, failure)? {
        MachineState::Offline(offline) => Some(format!(
            "{machine} went offline while {} was starting {task} ({})",
            workspace.name,
            says_who(&offline)
        )),
        MachineState::Unreachable(unreachable) => unreachable.sentence(machine),
        MachineState::Reachable | MachineState::Unknown => None,
    }
}

/// The part of an error that is `ssh`'s own output: what follows the exit
/// status, on the same line or under a stderr heading.
fn ssh_said(error: &str) -> &str {
    error.split_once("exit status: 255").map_or(error, |(_, said)| said.trim_start_matches(':'))
}

#[cfg(test)]
mod tests;
