//! Who a request on the hub's socket comes from, by the identity it shows
//! ([`shelbi_state::session_identity`]).
//!
//! The project, the workspace and whom a job reports to are always the ones the
//! identity was issued for. What the request itself says about them is never
//! used in their place.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use shelbi_core::{Host, Project};
use shelbi_state::awareness::JobStarter;
use shelbi_state::session_identity::{self, WorkerSession};

use crate::session_backend::SlotSession;

/// How long the workspace's machine has to say whether the session is up.
const ASK_FOR: Duration = Duration::from_secs(5);

/// A session shows up a moment after its launch, and its agent may ask
/// something at once. One this new gets [`APPEARS_WITHIN`] to show up.
const NEW_FOR: chrono::Duration = chrono::Duration::seconds(30);
const APPEARS_WITHIN: Duration = Duration::from_secs(3);

/// The refusal of a request that shows no identity.
pub const NO_IDENTITY: &str =
    "the hub can't tell which session this request comes from, so it did nothing. Either this session was started \
     before the hub's Shelbi was updated, or the `shelbi` on this machine is older than the hub's. On the hub, update \
     this machine if it is older (`shelbi machine setup <machine>`), then restart this session with `shelbi issue \
     resume <issue>`, which keeps its work";

/// The refusal of one whose session is over.
pub const NOT_VALID: &str =
    "the hub no longer knows this session, so it did nothing: it ended, or was started again since. Use the workspace's \
     current session, or restart this one from the hub with `shelbi issue resume <issue>`, which keeps its work";

/// A worker session that is up.
#[derive(Debug)]
pub struct SessionCaller {
    pub project: Project,
    /// The machine its workspace is on.
    pub host: Host,
    pub starter: JobStarter,
}

impl SessionCaller {
    /// The session `identity` belongs to, or why the request is refused.
    pub fn of(identity: Option<&str>) -> Result<Self, String> {
        let identity = identity.map(str::trim).filter(|i| !i.is_empty()).ok_or(NO_IDENTITY)?;
        let who = session_identity::session_of(identity)
            .map_err(|e| format!("the hub can't check which session this is: {e}"))?
            .ok_or(NOT_VALID)?;
        let project = shelbi_state::load_project(&who.project)
            .map_err(|e| format!("the hub has no project `{}`: {e}", who.project))?;
        let workspace = project
            .workspace(&who.workspace)
            .ok_or_else(|| format!("the hub's project `{}` has no workspace `{}`", who.project, who.workspace))?;
        let host = project
            .machine(&workspace.machine)
            .map(|m| m.host())
            .ok_or_else(|| format!("the hub's project `{}` has no machine `{}`", who.project, workspace.machine))?;
        let target = crate::workspace::workspace_target(&project, workspace).map_err(|e| e.to_string())?;
        let ask = |host: Host| move || crate::backend().slot_session(&host, &target);
        if !still_up(identity, &who, ask(host.clone())) {
            return Err(NOT_VALID.into());
        }
        let starter = JobStarter { workspace: who.workspace, agent: who.agent, task: who.task };
        Ok(Self { project, host, starter })
    }

    /// Refuse a request that names a project other than the session's own.
    /// `what` is what it asked for ("docs", "jobs").
    pub fn check_project(&self, named: Option<&str>, what: &str) -> Result<(), String> {
        match named.filter(|n| !n.is_empty() && *n != self.project.name) {
            Some(other) => Err(format!(
                "this session belongs to project `{}`, so it can't use the {what} of `{other}`",
                self.project.name
            )),
            None => Ok(()),
        }
    }
}

/// Whether `slot` still runs the session `identity` was given to. A machine that
/// can't be asked right now doesn't count against it: the request came from
/// there.
fn still_up(identity: &str, who: &WorkerSession, slot: impl Fn() -> SlotSession + Clone + Send + 'static) -> bool {
    let until = Instant::now() + APPEARS_WITHIN;
    let new = chrono::Utc::now() - who.issued_at < NEW_FOR;
    loop {
        match (within(ASK_FOR, slot.clone()), &who.session) {
            (SlotSession::Unknown, _) => return true,
            (SlotSession::Live(id), Some(own)) => return id == *own,
            (SlotSession::Live(id), None) => {
                if let Err(e) = session_identity::bind_session(identity, &id) {
                    tracing::warn!(workspace = %who.workspace, error = %e, "a session's identity wasn't tied to it");
                }
                return true;
            }
            (SlotSession::Gone, None) if new && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            (SlotSession::Gone, _) => return false,
        }
    }
}

/// `ask`, or [`SlotSession::Unknown`] when it takes longer than `limit`: opening
/// a connection to another machine can.
fn within(limit: Duration, ask: impl FnOnce() -> SlotSession + Send + 'static) -> SlotSession {
    let (tell, told) = mpsc::channel();
    let asking = std::thread::Builder::new().name("hub-caller".into()).spawn(move || tell.send(ask()));
    asking.ok().and_then(|_| told.recv_timeout(limit).ok()).unwrap_or(SlotSession::Unknown)
}

/// The project and key of the job whose runner shows `identity`, or why its
/// report is refused.
pub fn job(identity: Option<&str>) -> Result<(String, String), String> {
    let identity = identity.map(str::trim).filter(|i| !i.is_empty()).ok_or(
        "the hub can't tell which job this report is about: the job was started before the hub's Shelbi was updated",
    )?;
    session_identity::job_of(identity)
        .map_err(|e| format!("the hub can't check which job this is: {e}"))?
        .ok_or_else(|| "the hub doesn't know this job".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(session: Option<&str>, age_secs: i64) -> WorkerSession {
        WorkerSession {
            project: "demo".into(),
            workspace: "alpha".into(),
            task: Some("t1".into()),
            agent: None,
            session: session.map(Into::into),
            issued_at: chrono::Utc::now() - chrono::Duration::seconds(age_secs),
        }
    }

    #[test]
    fn an_identity_is_good_for_its_own_session_while_that_is_up() {
        let _home = crate::test_lock::isolated_home();
        let live = |id: &str| SlotSession::Live(id.to_string());
        for (session, now, up) in [
            (Some("s1"), live("s1"), true),
            (Some("s1"), live("s2"), false),
            (Some("s1"), SlotSession::Gone, false),
            (Some("s1"), SlotSession::Unknown, true),
            (None, SlotSession::Gone, false),
            (None, SlotSession::Unknown, true),
        ] {
            let slot = now.clone();
            assert_eq!(still_up("x", &who(session, 3600), move || slot.clone()), up, "{session:?} {now:?}");
        }
    }

    #[test]
    fn the_first_session_seen_up_is_the_one_an_identity_is_tied_to() {
        let _home = crate::test_lock::isolated_home();
        let id = session_identity::issue_session("demo", "alpha", Some("t1"), None).unwrap();
        // It shows up a moment after it was launched.
        let looks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = move || match looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 | 1 => SlotSession::Gone,
            _ => SlotSession::Live("s1".into()),
        };
        assert!(still_up(id.reveal(), &session_identity::session_of(id.reveal()).unwrap().unwrap(), slot));
        let who = session_identity::session_of(id.reveal()).unwrap().unwrap();
        assert_eq!(who.session.as_deref(), Some("s1"));
        assert!(!still_up(id.reveal(), &who, || SlotSession::Live("s2".into())));
    }

    #[test]
    fn a_machine_that_takes_too_long_is_one_that_cant_be_asked() {
        let slow = || {
            std::thread::sleep(Duration::from_secs(5));
            SlotSession::Gone
        };
        assert_eq!(within(Duration::from_millis(20), slow), SlotSession::Unknown);
    }
}
