//! The identity each worker session shows the hub.
//!
//! A request on the hub's socket comes from this machine or, through an SSH
//! forward, from another, and reads the same either way. So a worker session is
//! given an identity when it is launched, in its environment
//! ([`HUB_IDENTITY_ENV`]), and sends it with each request; the hub looks up
//! here which project, workspace, task and agent that is, whatever else the
//! request says. The runner of a job on another machine outlives the session
//! that started it, so it gets one of its own, good for that job only.
//!
//! They are kept in `~/.shelbi/session-identities.json`, readable by the user
//! only. A workspace has at most one: a launch replaces it ([`issue_session`])
//! and stopping the session drops it ([`end_session`]). For a session that ended
//! by itself the entry stays until the next launch, so whoever takes a request
//! also asks whether the session is still up (`shelbi_orchestrator::hub_caller`).

use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{Error, Result};

use crate::{acquire_file_lock, atomic_write_private, awareness, sibling_lock_path};

/// The variable a session's identity is in. Its name avoids `TOKEN`, `KEY` and
/// `SECRET`: Codex can leave variables named so out of the commands it runs.
pub const HUB_IDENTITY_ENV: &str = "SHELBI_HUB_IDENTITY";

const FILE: &str = "session-identities.json";

/// What every identity starts with, for [`redact`] to find.
const PREFIX: &str = "shelbi-id-";

/// How long the identity of a job no longer in the store is kept: as long as its
/// runner may still be handing over the result.
const JOB_KEPT_HOURS: i64 = 48;

/// What a session or a job's runner shows the hub. `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Identity(String);

impl Identity {
    fn new() -> Result<Self> {
        let mut random = [0u8; 32];
        shelbi_core::platform::random_bytes(&mut random).map_err(Error::Io)?;
        let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self(format!("{PREFIX}{hex}")))
    }

    /// The one in this process's environment.
    pub fn from_env() -> Option<Self> {
        std::env::var(HUB_IDENTITY_ENV).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(Self)
    }

    /// The text itself, to hand to its session or put in a request.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// Compared in full, so the time taken says nothing.
    fn is(&self, shown: &str) -> bool {
        self.0.len() == shown.len() && self.0.bytes().zip(shown.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Identity(…)")
    }
}

/// A worker session, as its launch described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerSession {
    pub project: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The id of the session process, once it has been seen up
    /// ([`bind_session`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub issued_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize)]
struct SessionEntry {
    identity: Identity,
    #[serde(flatten)]
    who: WorkerSession,
}

#[derive(Serialize, Deserialize)]
struct JobEntry {
    identity: Identity,
    project: String,
    /// [`awareness::JobRemote::key`].
    key: String,
    issued_at: DateTime<Utc>,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    sessions: Vec<SessionEntry>,
    #[serde(default)]
    jobs: Vec<JobEntry>,
}

fn path() -> Result<PathBuf> {
    Ok(crate::shelbi_home()?.join(FILE))
}

fn read() -> Result<Store> {
    let path = path()?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| Error::Other(format!("{FILE}: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(Error::Io(crate::annotate_io_error(&path, e))),
    }
}

/// Change the store. `f` says whether it did.
fn update(f: impl FnOnce(&mut Store) -> Result<bool>) -> Result<()> {
    let path = path()?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    let mut store = match read() {
        Ok(store) => store,
        // Nothing in it can be made out, so nothing is lost by starting over,
        // and a launch needs somewhere to put its own.
        Err(Error::Other(why)) => {
            tracing::warn!(%why, "session identities unreadable; starting over");
            Store::default()
        }
        Err(e) => return Err(e),
    };
    if f(&mut store)? {
        let body = serde_json::to_vec_pretty(&store).map_err(|e| Error::Other(format!("{FILE}: {e}")))?;
        atomic_write_private(&path, &body)?;
    }
    Ok(())
}

/// A new identity for the session about to be launched on `workspace`. The one
/// its last session had stops working.
pub fn issue_session(project: &str, workspace: &str, task: Option<&str>, agent: Option<&str>) -> Result<Identity> {
    let identity = Identity::new()?;
    update(|store| {
        store.sessions.retain(|s| !(s.who.project == project && s.who.workspace == workspace));
        store.sessions.push(SessionEntry {
            identity: identity.clone(),
            who: WorkerSession {
                project: project.into(),
                workspace: workspace.into(),
                task: task.map(Into::into),
                agent: agent.map(Into::into),
                session: None,
                issued_at: Utc::now(),
            },
        });
        Ok(true)
    })?;
    Ok(identity)
}

/// Tie `identity` to the session process `session`, the first one seen up with
/// it. Any other that takes its place isn't the one it was given to.
pub fn bind_session(identity: &str, session: &str) -> Result<()> {
    update(|store| {
        let entry = store.sessions.iter_mut().find(|s| s.identity.is(identity) && s.who.session.is_none());
        Ok(entry.map(|s| s.who.session = Some(session.into())).is_some())
    })
}

/// The session of `workspace` was stopped: its identity stops working.
pub fn end_session(project: &str, workspace: &str) -> Result<()> {
    update(|store| {
        let before = store.sessions.len();
        store.sessions.retain(|s| !(s.who.project == project && s.who.workspace == workspace));
        Ok(store.sessions.len() != before)
    })
}

/// The session `identity` was given to, if it is one the hub gave out and
/// neither replaced nor ended. Whether that session is still up is for the
/// caller to ask.
pub fn session_of(identity: &str) -> Result<Option<WorkerSession>> {
    Ok(read()?.sessions.into_iter().find(|s| s.identity.is(identity)).map(|s| s.who))
}

/// An identity for the runner of the job of `project` whose
/// [`awareness::JobRemote::key`] is `key`.
pub fn issue_job(project: &str, key: &str) -> Result<Identity> {
    let identity = Identity::new()?;
    let now = Utc::now();
    update(|store| {
        store.jobs.retain(|j| (now - j.issued_at).num_hours() < JOB_KEPT_HOURS || in_store(j));
        store.jobs.push(JobEntry { identity: identity.clone(), project: project.into(), key: key.into(), issued_at: now });
        Ok(true)
    })?;
    Ok(identity)
}

fn in_store(job: &JobEntry) -> bool {
    awareness::read_awareness(&job.project)
        .is_ok_and(|store| store.jobs.iter().any(|j| j.remote.as_ref().is_some_and(|r| r.key == job.key)))
}

/// The project and key of the job `identity` was given for.
pub fn job_of(identity: &str) -> Result<Option<(String, String)>> {
    Ok(read()?.jobs.into_iter().find(|j| j.identity.is(identity)).map(|j| (j.project, j.key)))
}

/// `text` with every identity in it cut to its prefix, for a log line.
pub fn redact(text: &str) -> String {
    let mut parts = text.split(PREFIX);
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str(PREFIX);
        out.push('…');
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_hexdigit()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Shelbi home of this test's own, while it holds the lock.
    struct Home {
        _lock: std::sync::MutexGuard<'static, ()>,
        dir: PathBuf,
        saved: Option<std::ffi::OsString>,
    }

    impl Home {
        fn new(tag: &str) -> Self {
            let lock = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let dir = std::env::temp_dir().join(format!("shelbi-identity-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let saved = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &dir);
            Self { _lock: lock, dir, saved }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            match self.saved.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_launch_replaces_its_workspaces_identity_and_a_stop_ends_it() {
        let _home = Home::new("life");
        let first = issue_session("demo", "alpha", Some("t1"), Some("developer")).unwrap();
        let other = issue_session("other", "alpha", None, None).unwrap();
        let who = session_of(first.reveal()).unwrap().unwrap();
        assert_eq!((who.project.as_str(), who.workspace.as_str(), who.task.as_deref()), ("demo", "alpha", Some("t1")));

        let second = issue_session("demo", "alpha", Some("t2"), None).unwrap();
        assert_eq!(session_of(first.reveal()).unwrap(), None);
        assert_eq!(session_of(second.reveal()).unwrap().unwrap().task.as_deref(), Some("t2"));

        end_session("demo", "alpha").unwrap();
        assert_eq!(session_of(second.reveal()).unwrap(), None);
        assert!(session_of(other.reveal()).unwrap().is_some(), "another project's session goes on");
        for not_one in ["", PREFIX, "shelbi-id-0", &other.reveal()[..20]] {
            assert_eq!(session_of(not_one).unwrap(), None, "{not_one:?}");
        }
    }

    #[test]
    fn an_identity_is_tied_to_the_first_session_seen_with_it() {
        let _home = Home::new("bind");
        let id = issue_session("demo", "alpha", None, None).unwrap();
        bind_session(id.reveal(), "s1").unwrap();
        bind_session(id.reveal(), "s2").unwrap();
        assert_eq!(session_of(id.reveal()).unwrap().unwrap().session.as_deref(), Some("s1"));
    }

    #[test]
    fn a_jobs_identity_is_no_sessions() {
        let _home = Home::new("job");
        let job = issue_job("demo", "k1").unwrap();
        let session = issue_session("demo", "alpha", None, None).unwrap();
        assert_eq!(job_of(job.reveal()).unwrap(), Some(("demo".into(), "k1".into())));
        assert_eq!(session_of(job.reveal()).unwrap(), None);
        assert_eq!(job_of(session.reveal()).unwrap(), None);
    }

    #[test]
    fn a_store_that_cannot_be_read_refuses_and_the_next_launch_starts_over() {
        let home = Home::new("torn");
        let old = issue_session("demo", "alpha", None, None).unwrap();
        std::fs::write(home.dir.join(FILE), "{").unwrap();
        assert!(session_of(old.reveal()).is_err());
        let new = issue_session("demo", "alpha", None, None).unwrap();
        assert!(session_of(new.reveal()).unwrap().is_some());
        assert_eq!(session_of(old.reveal()).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_store() {
        use std::os::unix::fs::PermissionsExt;
        let home = Home::new("mode");
        let mode = || std::fs::metadata(home.dir.join(FILE)).unwrap().permissions().mode() & 0o777;
        issue_session("demo", "alpha", None, None).unwrap();
        assert_eq!(mode(), 0o600);
        std::fs::set_permissions(home.dir.join(FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        issue_session("demo", "bravo", None, None).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn an_identity_is_never_printed() {
        let id = Identity::new().unwrap();
        assert_ne!(id, Identity::new().unwrap());
        assert_eq!(format!("{id:?}"), "Identity(…)");
        let line = format!("{{\"verb\":\"job\",\"identity\":\"{0}\",\"from\":\"{0}\"}}", id.reveal());
        assert_eq!(redact(&line), "{\"verb\":\"job\",\"identity\":\"shelbi-id-…\",\"from\":\"shelbi-id-…\"}");
        assert_eq!(redact("nothing here"), "nothing here");
    }
}
