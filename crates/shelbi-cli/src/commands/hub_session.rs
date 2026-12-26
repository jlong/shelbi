//! The session a command runs in, when its hub is on another machine.
//!
//! A command whose state lives on the hub (`shelbi job`, `shelbi docs`) asks
//! there rather than using this machine's. Which machine that is comes from the
//! session's environment, never from whether a project of that name is
//! registered here: a leftover registration would take in what nobody on the hub
//! would then see.

use shelbi_orchestrator::job_remote::Caller;
use shelbi_state::hub_link::HubAddr;

/// Added when the hub can't be reached. A session keeps the address it was
/// started with, which a restarted hub may have left.
pub(super) const SINCE_RESTARTED: &str = "If Shelbi was updated or restarted on the hub since this session started, \
     restart the session from there: `shelbi issue resume <issue>` keeps its work.";

pub(super) struct HubSession {
    pub(super) addr: HubAddr,
    /// Whether the environment settles that the hub is elsewhere
    /// ([`HubAddr::elsewhere`]).
    pub(super) sure: bool,
    /// The worker whose session this is, when the environment names it.
    pub(super) caller: Option<Caller>,
}

impl HubSession {
    /// The session this process runs in, when its hub is, as far as the
    /// environment says, on another machine. One that only may be is a worker's:
    /// a shell with nothing but a socket path is this machine's own.
    pub(super) fn current() -> Option<Self> {
        let (addr, sure) = HubAddr::elsewhere()?;
        let caller = env_project()
            .zip(var(shelbi_state::WORKSPACE_ENV))
            .map(|(project, workspace)| Caller { project, workspace });
        (sure || caller.is_some()).then_some(Self { addr, sure, caller })
    }
}

/// The project the session's environment names.
pub(super) fn env_project() -> Option<String> {
    var("PROJECT").or_else(|| var("SHELBI_PROJECT"))
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}
