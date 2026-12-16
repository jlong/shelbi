//! Starting something on a machine that Tailscale says is offline, or that
//! waits for someone to approve a sign-in.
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
//! A machine whose SSH server is Tailscale's can hold a sign-in until someone
//! approves it in a browser. Whoever starts something there, the shared
//! connection is opened first, and when that has to be approved, the start is
//! refused the same way, with the link.
//!
//! Without Tailscale no machine is ever offline here, and none has its SSH
//! server, so none of this runs.

use shelbi_core::{Error, Host, Project, Result, WorkspaceSpec};
use shelbi_ssh::failure::{classify_failure, FailedPart};
use shelbi_state::tailnet::{self, ssh, Failure, MachineState, Offline};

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

/// Refuse to start `task` on `workspace`, as Shelbi itself, while its machine is
/// offline or waits for an approval. An offline machine isn't connected to.
pub fn refuse_if_not_ready(project: &Project, workspace: &WorkspaceSpec, task: &str) -> Result<()> {
    if let Some(offline) = offline(project, workspace) {
        let why = format!("{} is offline ({})", workspace.machine, says_who(&offline));
        return Err(refusal(&why, workspace, task));
    }
    refuse_if_waiting(project, workspace, task)
}

/// Refuse to start `task` while signing in to `workspace`'s machine has to be
/// approved first.
fn refuse_if_waiting(project: &Project, workspace: &WorkspaceSpec, task: &str) -> Result<()> {
    let link = host_of(project, workspace).and_then(|host| remote_session::approval_link(&host));
    link.map_or(Ok(()), |link| Err(approval_refusal(&link, workspace, task)))
}

fn approval_refusal(link: &str, workspace: &WorkspaceSpec, task: &str) -> Error {
    let (needs, name) = (ssh::needs_approval(&workspace.machine), &workspace.name);
    // The link goes last, so that nothing after it reads as part of it.
    Error::MachineOffline(format!(
        "{needs}, so {name} can't start {task}. Nothing was changed. Approve it, then start it again: {link}"
    ))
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
        return refuse_if_not_ready(project, workspace, task);
    }
    let (Some(offline), Some(host)) = (offline(project, workspace), host_of(project, workspace)) else {
        return refuse_if_waiting(project, workspace, task);
    };
    let machine = &workspace.machine;
    say(&format!("{machine} looks offline ({}). Trying it anyway…", says_who(&offline)));
    remote_session::try_host(&host).map_err(|failure| {
        if let Some(link) = failure.line.as_deref().and_then(ssh::approval_in) {
            return approval_refusal(link, workspace, task);
        }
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
