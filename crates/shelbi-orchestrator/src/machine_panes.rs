//! A split pane on another of a project's machines: a workspace's shell,
//! which runs where the workspace is
//! ([`shelbi_app::panes::WorkspaceShell`]).
//!
//! Every other pane runs on its tab's machine, spawned there by the client or
//! by that machine's relay. This one is started over SSH as a dispatch or a
//! workspace's user shell is (`shelbi session new` on the machine), under the
//! pane's own name (`<project>/pane/<id>`), and reached through the machine's
//! relay ([`crate::remote_session`]), so it outlives the window, the hub and
//! the connection.
//!
//! The machine is always named, and one the project doesn't have, or that is
//! this machine, is refused: nothing here ever starts or finds a session on
//! this machine instead.
//!
//! Two callers:
//!
//! - A window on this machine's own project: [`MachinePane`], its connector.
//! - This machine's relay, for a window elsewhere whose tab is here
//!   ([`answer`], behind [`PaneRequest::On`]): the window then attaches
//!   through the relay's `session` service
//!   ([`crate::session_connect::relay_opener`]), the second hop.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use shelbi_app::panes::remote::{FarProbe, PaneReply, PaneRequest, UNKNOWN_REQUEST};
use shelbi_app::panes::PaneId;
use shelbi_app::session::pane::{transport_activity, HANGUP};
use shelbi_app::session::{self as app_session, ConnectFailure, Connected, Connector, GridSize, PaneEnded, SessionRef};
use shelbi_app::session::PaneActivity;
use shelbi_core::Host;

use crate::remote_session::{self, RemoteAttachError};

/// How long a session just started may take to be listed on its machine.
const UP_DEADLINE: Duration = Duration::from_secs(5);

/// Whether someone is there to answer a machine that wants a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignIn {
    /// The user opened this, in a window on this machine.
    Ask,
    /// Nobody: a relay's own channel, or background work.
    Never,
}

/// The project's machine `machine`: its host and where it works. An error,
/// never a guess, for one that isn't there or is this machine.
fn machine_of(project: &str, machine: &str) -> Result<shelbi_core::Machine, String> {
    let p = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let found = p.machine(machine).ok_or_else(|| format!("{project} has no machine named {machine}."))?;
    if found.host().is_local() {
        return Err(format!("{machine} is this machine, not another one."));
    }
    Ok(found.clone())
}

/// The SSH host of the project's machine `machine`.
pub(crate) fn host_of(project: &str, machine: &str) -> Result<Host, String> {
    machine_of(project, machine).map(|m| m.host())
}

fn failure(e: RemoteAttachError) -> ConnectFailure {
    match e {
        RemoteAttachError::Unreachable(message) => ConnectFailure::Unreachable(message),
        e => ConnectFailure::Message(e.to_string()),
    }
}

/// The line the shell runs: the variables every pane gets
/// (`shelbi session new` takes none), then the workspace's worktree and that
/// machine's own login shell, as its user shell does.
fn shell_script(project: &str, id: &PaneId, dir: &Path, work_dir: &Path) -> String {
    format!(
        "export SHELBI_PANE={} SHELBI_PROJECT={}; {}",
        shelbi_agent::shell_escape(id.as_str()),
        shelbi_agent::shell_escape(project),
        crate::workspace_session::remote_user_shell_script(dir, work_dir),
    )
}

/// Make sure pane `id`'s shell runs on `machine`, starting one in `dir` there
/// when it doesn't. `Ok(true)` when this call started it. Blocking.
fn ensure(
    project: &str,
    machine: &str,
    id: &PaneId,
    dir: &Path,
    size: GridSize,
    sign_in: SignIn,
) -> Result<bool, ConnectFailure> {
    let m = machine_of(project, machine).map_err(ConnectFailure::Message)?;
    let host = m.host();
    let name = app_session::pane_session_name(project, id);
    if sign_in == SignIn::Ask {
        remote_session::sign_in_for_user(&host).map_err(failure)?;
    }
    let live = || remote_session::found(&host, &name).map(|found| found == Some(true)).map_err(failure);
    if live()? {
        return Ok(false);
    }
    let spawn = || {
        let bin = remote_session::resolve_remote_bin(machine)?;
        let spec = shelbi_session::SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: name.clone(),
            cwd: m.work_dir.clone(),
            cols: size.cols.max(1),
            rows: size.rows.max(1),
            task: None,
            raw_output_log: false,
            child_argv: vec!["sh".into(), "-c".into(), shell_script(project, id, dir, &m.work_dir)],
        };
        remote_session::spawn_remote_session(&host, &bin, &spec)
    };
    spawn().map_err(|e| ConnectFailure::Message(e.to_string()))?;
    let deadline = Instant::now() + UP_DEADLINE;
    while !live()? {
        if Instant::now() >= deadline {
            return Err(ConnectFailure::Starting(app_session::starting_error(&name)));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(true)
}

/// The attach-only look at pane `id` on `machine`: live, on its way out, or
/// gone and how. Blocking.
pub fn probe(project: &str, machine: &str, id: &PaneId) -> Result<FarProbe, ConnectFailure> {
    let host = host_of(project, machine).map_err(ConnectFailure::Message)?;
    // Its own relay knows how a session ended.
    let ask = serde_json::to_vec(&PaneRequest::Probe { id: id.clone() })
        .map_err(|e| ConnectFailure::Message(e.to_string()))?;
    match remote_session::ask_panes(&host, project, &ask) {
        Ok(reply) => {
            if let Ok(PaneReply::Probed { probe }) = serde_json::from_slice(&reply) {
                return Ok(probe);
            }
        }
        Err(e @ RemoteAttachError::Unreachable(_)) => return Err(failure(e)),
        Err(_) => {}
    }
    // One too old for that still lists its sessions.
    let name = app_session::pane_session_name(project, id);
    Ok(match remote_session::found(&host, &name).map_err(failure)? {
        Some(true) => FarProbe::Live,
        found => FarProbe::Gone { ended: PaneEnded { found: found.is_some(), ..PaneEnded::default() } },
    })
}

/// End pane `id`'s session on `machine` with a hangup, as closing a terminal
/// does. One that is already gone is fine; `Err` when it may still be
/// running. Blocking.
pub fn end(project: &str, machine: &str, id: &PaneId) -> Result<(), String> {
    let host = host_of(project, machine)?;
    remote_session::signal(&host, &app_session::pane_session_name(project, id), Some(HANGUP)).map_err(|e| e.to_string())
}

/// What pane `id`'s session on `machine` is doing. Background work (a gone
/// page's sweep), so a machine that is down answers `Unknown` from the polls'
/// last failure rather than with an `ssh` of its own. Blocking.
pub fn activity(project: &str, machine: &str, id: &PaneId) -> PaneActivity {
    let Ok(host) = host_of(project, machine) else {
        return PaneActivity::Unknown;
    };
    match remote_session::open_stream_in_background(&host, &app_session::pane_session_name(project, id)) {
        Ok(stream) => transport_activity(Box::new(stream)),
        Err(RemoteAttachError::NoSession { .. }) => PaneActivity::Ended,
        Err(_) => PaneActivity::Unknown,
    }
}

/// Answer a window elsewhere about a pane on this project's machine `machine`
/// ([`PaneRequest::On`]). `shelbi relay` injects it
/// ([`shelbi_app::panes::remote::MachinePanes`]). Blocking.
pub fn answer(project: &str, machine: &str, request: PaneRequest) -> PaneReply {
    let refused = |failure: ConnectFailure| match failure {
        ConnectFailure::Unreachable(message) => PaneReply::Unreachable { message },
        ConnectFailure::Starting(message) => PaneReply::Starting { message },
        ConnectFailure::Awaiting(message) | ConnectFailure::Message(message) => PaneReply::Failed { message },
        ConnectFailure::Idle(info) => PaneReply::Failed { message: format!("no session `{}`", info.name) },
    };
    match request {
        PaneRequest::Ensure { id, launch, cols, rows } if launch.kind.is_shell() => {
            match ensure(project, machine, &id, &launch.dir, GridSize::new(cols, rows), SignIn::Never) {
                Ok(spawned) => PaneReply::Ensured { name: app_session::pane_session_name(project, &id), spawned },
                Err(e) => refused(e),
            }
        }
        PaneRequest::Ensure { .. } => {
            PaneReply::Failed { message: format!("Only a shell can be opened on {machine} from here.") }
        }
        PaneRequest::Probe { id } => match probe(project, machine, &id) {
            Ok(probe) => PaneReply::Probed { probe },
            Err(e) => refused(e),
        },
        PaneRequest::Menu | PaneRequest::Place { .. } | PaneRequest::On { .. } | PaneRequest::Unknown => {
            PaneReply::Failed { message: UNKNOWN_REQUEST.into() }
        }
    }
}

/// A pane of one of this machine's own projects, on another of its machines:
/// attach-or-spawn by name, as `PaneConnector` is for a pane on this one.
pub struct MachinePane {
    machine: String,
    id: PaneId,
    /// The folder its shell starts in there; `None` only attaches.
    dir: Option<std::path::PathBuf>,
    size: GridSize,
    /// It started its session: one that has ended since stays ended.
    spawned: Mutex<bool>,
    /// Its pane closed: nothing starts, and one that comes up meanwhile ends.
    ended: AtomicBool,
}

impl MachinePane {
    /// Attach to pane `id` on `machine`, starting a shell in `dir` there when
    /// none runs under its name.
    pub fn attach_or_spawn(machine: &str, id: PaneId, dir: std::path::PathBuf, size: GridSize) -> Self {
        MachinePane { dir: Some(dir), size, ..Self::attach_only(machine, id) }
    }

    /// Only attach to pane `id` on `machine`.
    pub fn attach_only(machine: &str, id: PaneId) -> Self {
        MachinePane {
            machine: machine.to_string(),
            id,
            dir: None,
            size: GridSize::new(80, 24),
            spawned: Mutex::new(false),
            ended: AtomicBool::new(false),
        }
    }

    /// End its session (its pane closed); no later connect starts another.
    /// `Err` when it may still be running. Blocking.
    pub fn end(&self, project: &str) -> Result<(), String> {
        self.ended.store(true, Ordering::SeqCst);
        end(project, &self.machine, &self.id)
    }

    fn closed(&self) -> Result<(), ConnectFailure> {
        match self.ended.load(Ordering::SeqCst) {
            true => Err(ConnectFailure::Message("The pane was closed.".into())),
            false => Ok(()),
        }
    }
}

impl Connector for MachinePane {
    fn connect(&self, project: &str, _: &SessionRef) -> Result<Connected, ConnectFailure> {
        self.closed()?;
        if let Some(dir) = &self.dir {
            let mut spawned = self.spawned.lock().unwrap_or_else(|e| e.into_inner());
            if !*spawned {
                ensure(project, &self.machine, &self.id, dir, self.size, SignIn::Ask)?;
                *spawned = true;
            }
        }
        let connected = crate::session_connect::connect(project, &SessionRef::pane(&self.id, Some(&self.machine)))?;
        if let Err(closed) = self.closed() {
            let _ = connected.conn.kill(Some(HANGUP));
            return Err(closed);
        }
        Ok(connected)
    }

    fn drop_route(&self, project: &str, _: &SessionRef) -> shelbi_app::drops::DropRoute {
        crate::session_connect::drop_route(project, &SessionRef::pane(&self.id, Some(&self.machine)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_starts_in_the_worktree_with_the_panes_variables() {
        let id = PaneId::parse("k3v7q2xa").unwrap();
        let script = shell_script("my app", &id, Path::new("/srv/wt/it's"), Path::new("/srv"));
        assert_eq!(
            script,
            format!(
                "export SHELBI_PANE=k3v7q2xa SHELBI_PROJECT={}; cd {} 2>/dev/null || cd /srv; exec \"${{SHELL:-/bin/sh}}\" -l",
                shelbi_agent::shell_escape("my app"),
                shelbi_agent::shell_escape("/srv/wt/it's"),
            )
        );
    }

    #[test]
    fn only_a_shell_is_started_for_a_window_elsewhere() {
        let id = PaneId::parse("k3v7q2xa").unwrap();
        let launch = shelbi_app::panes::PaneLaunch { kind: shelbi_app::panes::LaunchKind::Editor, dir: "/srv".into() };
        let editor = PaneRequest::Ensure { id, launch, cols: 80, rows: 24 };
        assert_eq!(
            answer("demo", "mac2", editor),
            PaneReply::Failed { message: "Only a shell can be opened on mac2 from here.".into() }
        );
        assert_eq!(answer("demo", "mac2", PaneRequest::Menu), PaneReply::Failed { message: UNKNOWN_REQUEST.into() });
    }
}
