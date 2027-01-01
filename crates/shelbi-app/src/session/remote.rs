//! A remote window's terminal panes: sessions on the far host itself (its
//! orchestrator, its local workspaces' agents, review and workspace content,
//! user shells), attached through the host's relay link.
//!
//! [`RemoteSessionConnector`] is the [`Connector`] a remote window's
//! [`crate::source::ProjectLink`] carries. An attach asks the far relay for
//! its sessions (`ListSessions`), finds the one [`discovery_name`] names,
//! opens a stream to it, and connects over that stream exactly as a local
//! pane connects over its socket (`Connection::connect`, the one code path
//! both share). The outcomes are classified as the hub's own remote
//! workspace attach classifies them (`session_connect::classify_remote`):
//!
//! - the channel is down, or drops at any point of the attach
//!   ([`shelbi_client::link_lost`]): [`ConnectFailure::Unreachable`], so the
//!   pane keeps reconnecting (the session may well still be running);
//! - the session's stream closes under the attach while the channel stays up
//!   (it just ended, or the far side lost its own link to it):
//!   [`ConnectFailure::Starting`], so the far side is asked again, and says;
//! - a workspace agent with no session: [`ConnectFailure::Idle`];
//! - a content session (editor, diff, shell) not registered yet:
//!   [`ConnectFailure::Starting`], since the client just asked the far daemon
//!   to ensure it (through the link's `control` service, as locally);
//! - the orchestrator missing: [`ConnectFailure::Awaiting`], since the far
//!   project declares one (a relaunch in progress);
//! - a session that ran and exited: [`ConnectFailure::Message`].
//!
//! **Reconnect.** The link is the host's shared [`HostLink`]. While its
//! channel is down, each attempt first runs the [`RemoteConnector::connect`]
//! check (the host answers, still has the project, its daemon runs) and only
//! then opens a fresh channel. A reconnect therefore never starts the far
//! daemon: a stopped one ends the pane's loop with the
//! [`RemoteError::DaemonStopped`] message, kept as
//! [`RemoteSessionConnector::refusal`] for the window to offer Start. A sign-in
//! the user refused is kept the same way for the window to offer Sign In, but
//! the pane keeps waiting: the link asks nothing until the user says to
//! ([`HostLink::allow_sign_in`]), and the pane comes back once it is up.
//! Sessions resume by attach and resync (the replay); the agents never stopped.
//!
//! **Two hops.** A workspace the far project runs on another of its own
//! machines is not on the far host's session list, and this machine has no
//! route (and maybe no credentials) to that machine. When a workspace-scoped
//! target misses on the far list and the far project says the workspace is
//! remote ([`crate::source::WorkspaceDetails::is_remote`]), the pane opens the
//! relay's `session` service instead: the far `shelbi relay` resolves the
//! target as the far hub does, through the far side's own relay to that
//! machine, and bridges the session's frames, so the pane speaks the session
//! protocol end to end ([`attach_through`]). This machine's `ssh` gains no
//! `-R` or `-L`; the far side's relay and forward stay there. Either hop
//! dropping ends the stream, and the pane reconnects as for any drop: the
//! far machine being unreachable is [`ConnectFailure::Unreachable`] (the
//! shared notice), and so is the third machine, named in the reason.
//!
//! **Version.** Every reconnect checks the host with
//! [`crate::remote_window::reconnect_check`]: the far Shelbi may have been
//! upgraded while the channel was down, and a host that no longer opens
//! natively refuses ([`RemoteError::NoLongerNative`], kept as the refusal
//! for the window to offer Reopen) rather than have commands sent to it.
//!
//! **Drops** ([`crate::drops`]). Files dropped on any of these panes go to the
//! host with the pane's own target, and the far side saves them on the machine
//! that session runs on, passing them on when it's a second hop.
//!
//! **Split panes** ([`RemotePaneConnector`]). A pane in a remote tab runs on
//! the far machine. Its session is spawned there by the far relay's `pane`
//! service ([`crate::panes::remote`]: resolved with the far config, named
//! `<project>/pane/<id>` there) and attached through the `session` service
//! with the pane target. The same service probes a far pane for its ended
//! card ([`probe_pane_over`]) and reads the far load menu
//! ([`pane_menu_over`]). A far Shelbi older than relay protocol v3 can't do
//! any of it, and is refused with [`RemotePaneError::Unsupported`] before
//! anything is sent.
//!
//! A pane may run on another of the far project's machines instead (`on`, a
//! workspace's shell: [`crate::panes::WorkspaceShell`]). The far side then
//! starts and probes it there ([`PaneRequest::On`]) and bridges its session
//! ([`SessionRef::MachinePane`]), the two hops of a workspace's agent. A far
//! Shelbi too old for that is [`RemotePaneError::MachinesUnsupported`], and
//! nothing is started anywhere.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shelbi_client::{link_lost, ClientError, Connection};
use shelbi_proto::capability;

use super::{
    discovery_name, no_live_session_error, starting_error, ConnectFailure, Connected, Connector,
    GridSize, IdleInfo, PaneActivity, SessionRef,
};
use crate::drops::{DropRoute, ThroughLink};
use crate::launch::link::{sign_in_refused, HostLink};
use crate::panes::launch::LaunchRefused;
use crate::panes::remote::{FarMenu, FarPlace, FarProbe, PaneReply, PaneRequest, PlacedShell, UNKNOWN_REQUEST};
use crate::panes::{LaunchKind, PaneId, PaneLaunch};
use crate::launch::remote::{RemoteConnector, RemoteError, RemoteSession};
use crate::source::remote::RelayLink;
use crate::source::wire::AskError;

/// The reason a pane shows while its host's channel is down.
pub const CONNECTION_LOST: &str = "The connection was lost.";

/// How long the title probe waits for the orchestrator's answer.
const TITLE_DEADLINE: Duration = Duration::from_millis(1500);

/// The [`Connector`] for a project on another machine. See the module docs.
pub struct RemoteSessionConnector {
    link: Arc<HostLink>,
    session: RemoteSession,
    remote: Arc<dyn RemoteConnector>,
    refusal: Mutex<Option<RemoteError>>,
}

impl RemoteSessionConnector {
    /// Panes of `session`'s project, attached over `link` (the host's shared
    /// link), whose reconnects check the host with `remote` first.
    pub fn new(link: Arc<HostLink>, session: RemoteSession, remote: Arc<dyn RemoteConnector>) -> Self {
        RemoteSessionConnector {
            link,
            session,
            remote,
            refusal: Mutex::new(None),
        }
    }

    /// Why the last reconnect was refused, when the host answered but
    /// wouldn't have it ([`RemoteError::DaemonStopped`]: the window offers to
    /// start Shelbi there). Cleared by the next attempt that gets through; a
    /// refused sign-in is over as soon as the link is up, whether or not this
    /// connector's panes have been back yet.
    pub fn refusal(&self) -> Option<RemoteError> {
        let refusal = self.refusal.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        (!sign_in_refused(&refusal) || !self.link.is_up()).then_some(refusal)
    }

    /// The host's channel: the current one, or a fresh one once the host
    /// checks out.
    fn channel(&self) -> Result<Arc<dyn RelayLink>, ConnectFailure> {
        if self.link.is_offline() {
            return Err(ConnectFailure::Unreachable(CONNECTION_LOST.into()));
        }
        let opened = self
            .link
            .connect(&|| crate::remote_window::reconnect_check(self.remote.as_ref(), &self.session, &self.link));
        let mut refusal = self.refusal.lock().unwrap_or_else(|p| p.into_inner());
        match opened {
            Ok(link) => {
                *refusal = None;
                Ok(link)
            }
            Err(RemoteError::Unreachable { reason, .. }) => Err(ConnectFailure::Unreachable(reason)),
            Err(error) => {
                let message = error.to_string();
                // The user said no to a sign-in: the link holds that answer,
                // so this pane's retries ask nothing, and it comes back by
                // itself once the user signs in from the window's bar.
                let waiting = sign_in_refused(&error);
                *refusal = Some(error);
                Err(if waiting {
                    ConnectFailure::Unreachable(message)
                } else {
                    ConnectFailure::Message(message)
                })
            }
        }
    }
}

impl RemoteSessionConnector {
    /// A stream to the host's relay `simulator` service for `service`
    /// (`sim-remote-window`): the window's simulators are its host's. `Err`
    /// says whether the machine can't be reached now or refused it.
    ///
    /// A host that won't have the window back yet (its Shelbi is stopped)
    /// says nothing of its simulators, which run on there: that is
    /// [`ConnectFailure::Unreachable`] too, so a pane waits and comes back
    /// with the window. Until the window's own watch, or the user, has the
    /// link up again, it isn't asked a second time.
    pub fn open_simulator(&self, service: shelbi_proto::RelayService) -> Result<shelbi_client::RelayStream, ConnectFailure> {
        if let Some(refusal) = self.refusal().filter(|_| !self.link.is_up()) {
            return Err(ConnectFailure::Unreachable(refusal.to_string()));
        }
        let link = self.channel().map_err(|failure| match failure {
            ConnectFailure::Message(why) => ConnectFailure::Unreachable(why),
            other => other,
        })?;
        link.open_service(service).map_err(|error| {
            if link_lost(&error, link.silent_for()) {
                ConnectFailure::Unreachable(CONNECTION_LOST.to_string())
            } else if let Some(why) = crate::sim_remote::unreachable_said(&error) {
                ConnectFailure::Unreachable(why)
            } else {
                let host = crate::remote_window::bare_host(link.host());
                ConnectFailure::Message(crate::sim_remote::failure(host, &error))
            }
        })
    }
}

impl Connector for RemoteSessionConnector {
    fn connect(&self, project: &str, target: &SessionRef) -> Result<Connected, ConnectFailure> {
        let link = self.channel()?;
        match attach_over(&*link, project, target) {
            Err(miss @ (ConnectFailure::Idle(_) | ConnectFailure::Starting(_))) => {
                second_hop(link, project, target, miss)
            }
            attached => attached,
        }
    }

    fn drop_route(&self, project: &str, target: &SessionRef) -> DropRoute {
        DropRoute::Far(Arc::new(ThroughLink {
            link: self.link.clone(),
            project: project.to_string(),
            target: Some(target.to_target()),
        }))
    }
}

/// A workspace-scoped target with no session on the far host: idle (or not
/// started yet) there, or, when the far project runs the workspace on another
/// of its machines, attached through the far side ([`attach_through`]).
/// `miss` is the far-host outcome, kept for a target that isn't remote.
fn second_hop(
    link: Arc<dyn RelayLink>,
    project: &str,
    target: &SessionRef,
    miss: ConnectFailure,
) -> Result<Connected, ConnectFailure> {
    let Some(workspace) = target.workspace() else {
        return Err(miss);
    };
    let source = crate::source::remote::RemoteSource::new(project, link.clone());
    match source.ask_workspace(workspace) {
        Ok(details) if details.is_remote => attach_through(&*link, project, target, &details.machine),
        // Whether it runs elsewhere is still to be asked.
        Err(AskError::Link(error)) if link_lost(&error, link.silent_for()) => {
            Err(ConnectFailure::Unreachable(CONNECTION_LOST.to_string()))
        }
        _ => Err(miss),
    }
}

/// Attach to `target` in `project` through the far side: the relay's
/// `session` service resolves it where the far project runs it (on
/// `machine`, another of its machines, through the far side's own relay
/// there) and bridges its frames. A full replay, as [`attach_over`].
/// Blocking.
///
/// Classified as a far-local attach is: either hop unreachable is
/// [`ConnectFailure::Unreachable`] (the reason names the far side's view of
/// it), a workspace agent with no session [`ConnectFailure::Idle`] on
/// `machine`, a content session not registered yet
/// [`ConnectFailure::Starting`], one that exited a message.
pub fn attach_through(
    link: &dyn RelayLink,
    project: &str,
    target: &SessionRef,
    machine: &str,
) -> Result<Connected, ConnectFailure> {
    use shelbi_proto::{RelayService, SessionOpenError};
    let host = link.host();
    let want = discovery_name(project, target);
    let service = RelayService::Session {
        project: project.to_string(),
        target: target.to_target(),
    };
    let stream = match link.open_service(service) {
        Ok(stream) => stream,
        Err(ClientError::Relay(error)) => {
            return Err(match SessionOpenError::from_wire(&error) {
                SessionOpenError::Unreachable { message } => ConnectFailure::Unreachable(message),
                SessionOpenError::NoSession { exited: true } => {
                    ConnectFailure::Message(no_live_session_error(&want, None))
                }
                SessionOpenError::NoSession { exited: false } => match target {
                    SessionRef::Workspace(name) => ConnectFailure::Idle(IdleInfo {
                        name: name.clone(),
                        machine: machine.to_string(),
                        branch: None,
                    }),
                    _ => ConnectFailure::Starting(starting_error(&want)),
                },
                SessionOpenError::Failed { message } => {
                    ConnectFailure::Message(format!("attaching to `{want}` on `{machine}` through `{host}`: {message}"))
                }
            })
        }
        Err(other) => return Err(relay_failure(link, &want, other)),
    };
    connect_stream(stream, link, &want)
}

/// `error` attaching to `want` over `link` as a connect failure: the channel
/// going away is [`ConnectFailure::Unreachable`] (keep reconnecting), the
/// session's stream closing on its own [`ConnectFailure::Starting`] (ask the
/// far side again: only it knows whether the session ended), anything else a
/// message naming what was being attached.
fn relay_failure(link: &dyn RelayLink, want: &str, error: ClientError) -> ConnectFailure {
    if link_lost(&error, link.silent_for()) {
        return ConnectFailure::Unreachable(CONNECTION_LOST.to_string());
    }
    let host = link.host();
    match error {
        ClientError::UnexpectedEof | ClientError::ReaderGone => {
            ConnectFailure::Starting(format!("session `{want}` on `{host}` closed the connection"))
        }
        other => ConnectFailure::Message(format!("attaching to `{want}` on `{host}`: {other}")),
    }
}

/// Attach to `target` in `project` on `link`'s host with a full replay.
/// Blocking: run it off the UI thread.
pub fn attach_over(link: &dyn RelayLink, project: &str, target: &SessionRef) -> Result<Connected, ConnectFailure> {
    let host = link.host();
    let want = discovery_name(project, target);
    let sessions = link.list_sessions().map_err(|e| relay_failure(link, &want, e))?;
    let Some(session) = sessions.iter().find(|s| s.alive && s.name == want) else {
        let exited = sessions.iter().any(|s| s.name == want);
        return Err(match target {
            _ if exited => ConnectFailure::Message(no_live_session_error(&want, None)),
            SessionRef::Workspace(name) => ConnectFailure::Idle(IdleInfo {
                name: name.clone(),
                machine: host.to_string(),
                branch: None,
            }),
            SessionRef::Orchestrator => ConnectFailure::Awaiting(no_live_session_error(&want, None)),
            SessionRef::Review { .. } | SessionRef::WorkspaceContent { .. } => {
                ConnectFailure::Starting(starting_error(&want))
            }
            // Nothing brings a pane's session back by itself: only its
            // pane's Relaunch does.
            SessionRef::Pane(_) | SessionRef::MachinePane { .. } => {
                ConnectFailure::Message(no_live_session_error(&want, None))
            }
        });
    };
    attach_stream(link, &session.short_id, &want)
}

/// Attach to the far session named `name` (one with no [`SessionRef`]: an
/// editor session a remote window asked the far daemon for) with a full
/// replay. A name not live yet is [`ConnectFailure::Starting`]; one that
/// exited, a message. Blocking.
pub fn attach_named_over(link: &dyn RelayLink, name: &str) -> Result<Connected, ConnectFailure> {
    let sessions = link.list_sessions().map_err(|e| relay_failure(link, name, e))?;
    let Some(session) = sessions.iter().find(|s| s.alive && s.name == name) else {
        return Err(if sessions.iter().any(|s| s.name == name) {
            ConnectFailure::Message(no_live_session_error(name, None))
        } else {
            ConnectFailure::Starting(starting_error(name))
        });
    };
    attach_stream(link, &session.short_id, name)
}

/// Open far session `short_id` (named `want`) and attach with a replay.
fn attach_stream(link: &dyn RelayLink, short_id: &str, want: &str) -> Result<Connected, ConnectFailure> {
    let stream = link
        .open_session(short_id)
        .map_err(|e| relay_failure(link, want, e))?;
    connect_stream(stream, link, want)
}

/// Connect over `stream`, open on `link` to `want`, and attach with a replay.
fn connect_stream(
    stream: shelbi_client::RelayStream,
    link: &dyn RelayLink,
    want: &str,
) -> Result<Connected, ConnectFailure> {
    let (conn, events) =
        Connection::connect(Box::new(stream), None, capability::VIEWER).map_err(|e| relay_failure(link, want, e))?;
    let size = match conn.info() {
        Ok(info) => GridSize::new(info.cols.max(1), info.rows.max(1)),
        Err(_) => GridSize::new(80, 24),
    };
    conn.attach(None).map_err(|e| relay_failure(link, want, e))?;
    Ok(Connected { conn, events, size })
}

/// The far orchestrator's window title, asked over a short-lived,
/// never-attached stream (the session protocol's `info`), as the local probe
/// asks its socket. `None` when the channel is down, there is no live
/// orchestrator, it doesn't answer in time, or it has set no title.
pub fn orchestrator_title_over(link: &dyn RelayLink, project: &str) -> Option<String> {
    if !link.is_reachable() {
        return None;
    }
    let want = discovery_name(project, &SessionRef::Orchestrator);
    let sessions = link.list_sessions().ok()?;
    let session = sessions.iter().find(|s| s.alive && s.name == want)?;
    let stream = link.open_session(&session.short_id).ok()?;
    // `info` has no timeout of its own: answer on a thread, and give up on
    // it (the stream closes when the connection drops) after the deadline.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("shelbi-remote-title".into())
        .spawn(move || {
            let title = Connection::connect(Box::new(stream), None, &[capability::INFO])
                .ok()
                .and_then(|(conn, _events)| conn.info().ok())
                .and_then(|info| info.title);
            let _ = tx.send(title);
        })
        .ok()?;
    rx.recv_timeout(TITLE_DEADLINE).ok().flatten()
}

/// Type `text` into `project`'s orchestrator on `link`'s host (New task's
/// write-up hand-off), over a stream the relay opens to its session.
pub fn message_orchestrator_over(
    link: &dyn RelayLink,
    project: &str,
    text: &str,
) -> Result<(), crate::new_task::HandoffError> {
    use crate::new_task::HandoffError;
    let want = discovery_name(project, &SessionRef::Orchestrator);
    let sessions = link
        .list_sessions()
        .map_err(|e| HandoffError::Failed(format!("{}: {e}", link.host())))?;
    let Some(session) = sessions.iter().find(|s| s.alive && s.name == want) else {
        return Err(HandoffError::NotRunning);
    };
    let stream = link
        .open_session(&session.short_id)
        .map_err(|e| HandoffError::Failed(format!("{}: {e}", link.host())))?;
    let (conn, _events) = Connection::connect(Box::new(stream), None, capability::ALL)
        .map_err(|e| HandoffError::Failed(format!("{}: {e}", link.host())))?;
    crate::new_task::paste_then_return(&conn, text)
}

/// This machine's orchestrator's window title, from its session socket.
/// `None` when there is no live session, it doesn't answer within half a
/// second, or it has set no title.
pub fn local_orchestrator_title(project: &str) -> Option<String> {
    let root = shelbi_state::sessions_dir().ok()?;
    let sessions = shelbi_client::list(&root).ok()?;
    let session = shelbi_client::choose_session(&sessions, &discovery_name(project, &SessionRef::Orchestrator))?;
    let (conn, _events) = Connection::open_with_timeout(
        &session.sock,
        None,
        &[capability::INFO],
        Duration::from_millis(500),
    )
    .ok()?;
    conn.info().ok()?.title
}

// ---------------------------------------------------------------------------
// Split panes on the far machine
// ---------------------------------------------------------------------------

/// Why a far pane request didn't go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemotePaneError {
    /// The far Shelbi is too old to open panes (its relay is older than
    /// protocol v3, or has no `pane` service). The split is refused with
    /// this, and nothing was asked of it (catalog row 31).
    Unsupported { host: String },
    /// The far Shelbi is too old to say where a shell opens there (it is
    /// from before remote shells): no shell opens, here or there.
    ShellsUnsupported { host: String },
    /// The far Shelbi is too old to open a shell on another of its project's
    /// machines, `machine`: no shell opens, on any machine.
    MachinesUnsupported { host: String, machine: String },
    /// The far side won't launch it: [`LaunchRefused`] there (not
    /// installed on that machine, ...).
    Refused(LaunchRefused),
    /// An older session under the name is still exiting there: try again.
    Starting(String),
    /// The channel is down: keep reconnecting.
    Unreachable(String),
    /// Anything else, as the far side or the relay said it.
    Failed(String),
}

impl std::fmt::Display for RemotePaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemotePaneError::Unsupported { host } => write!(f, "Shelbi on {host} is older and can't open panes"),
            RemotePaneError::ShellsUnsupported { host } => {
                let host = crate::remote_window::bare_host(host);
                write!(f, "Shelbi on {host} is too old to open shells: update it there.")
            }
            RemotePaneError::MachinesUnsupported { host, machine } => {
                let host = crate::remote_window::bare_host(host);
                write!(f, "Shelbi on {host} is too old to open a shell on {machine}: update it on {host}.")
            }
            RemotePaneError::Refused(refused) => write!(f, "{refused}"),
            RemotePaneError::Starting(m) | RemotePaneError::Unreachable(m) | RemotePaneError::Failed(m) => {
                f.write_str(m)
            }
        }
    }
}

impl RemotePaneError {
    /// As a pane's connect outcome: an unreachable machine keeps
    /// reconnecting, an exiting session is retried, the rest is said.
    pub fn into_connect_failure(self) -> ConnectFailure {
        match self {
            RemotePaneError::Unreachable(m) => ConnectFailure::Unreachable(m),
            RemotePaneError::Starting(m) => ConnectFailure::Starting(m),
            other => ConnectFailure::Message(other.to_string()),
        }
    }
}

/// `error` opening a pane stream (or the pane target) as a
/// [`RemotePaneError`]. A relay that refuses to open the `pane` service at
/// all has none: it is as unsupported as one too old to be asked.
fn pane_open_error(link: &dyn RelayLink, error: ClientError) -> RemotePaneError {
    if link_lost(&error, link.silent_for()) {
        return RemotePaneError::Unreachable(CONNECTION_LOST.to_string());
    }
    let host = link.host();
    match error {
        ClientError::RelayPanesUnsupported { .. } | ClientError::RelayServicesUnsupported { .. } => {
            RemotePaneError::Unsupported { host: host.to_string() }
        }
        ClientError::NotAgreed(why) => RemotePaneError::Failed(why),
        other => RemotePaneError::Failed(format!("{host}: {other}")),
    }
}

/// Ask `link`'s far `pane` service one `request` for `project`. Blocking.
fn pane_call(link: &dyn RelayLink, project: &str, request: &PaneRequest) -> Result<PaneReply, RemotePaneError> {
    let host = link.host();
    let stream = link
        .open_service(shelbi_proto::RelayService::Pane {
            project: project.to_string(),
        })
        .map_err(|e| match e {
            ClientError::Relay(_) => RemotePaneError::Unsupported { host: host.to_string() },
            other => pane_open_error(link, other),
        })?;
    let mut stream = shelbi_client::QueryStream::new(stream).map_err(|e| pane_open_error(link, e))?;
    let payload = serde_json::to_vec(request).map_err(|e| RemotePaneError::Failed(e.to_string()))?;
    let answer = stream.call(&payload).map_err(|e| match e {
        ClientError::UnexpectedEof => RemotePaneError::Unreachable(CONNECTION_LOST.to_string()),
        other => pane_open_error(link, other),
    })?;
    serde_json::from_slice(&answer).map_err(|e| RemotePaneError::Failed(format!("{host} answered a pane request oddly: {e}")))
}

/// A far reply that isn't the one asked for, as an error.
fn pane_reply_error(host: &str, reply: PaneReply) -> RemotePaneError {
    match reply {
        PaneReply::Refused { refused } => RemotePaneError::Refused(refused),
        PaneReply::Starting { message } => RemotePaneError::Starting(message),
        PaneReply::Unreachable { message } => RemotePaneError::Unreachable(message),
        PaneReply::Failed { message } => RemotePaneError::Failed(message),
        other => RemotePaneError::Failed(format!("{host} answered a pane request oddly: {other:?}")),
    }
}

/// [`pane_call`] about a pane `on` another of the project's machines, or
/// (`None`) on `link`'s own.
fn pane_call_on(
    link: &dyn RelayLink,
    project: &str,
    on: Option<&str>,
    request: PaneRequest,
) -> Result<PaneReply, RemotePaneError> {
    let Some(machine) = on else {
        return pane_call(link, project, &request);
    };
    let request = PaneRequest::On { machine: machine.to_string(), request: Box::new(request) };
    match pane_call(link, project, &request)? {
        PaneReply::Failed { message } if message == UNKNOWN_REQUEST => Err(RemotePaneError::MachinesUnsupported {
            host: link.host().to_string(),
            machine: machine.to_string(),
        }),
        reply => Ok(reply),
    }
}

/// `launch` as the machine that runs it is asked for it: a workspace's shell
/// is a shell like any other there, so a far Shelbi from before the Shell
/// button's panes starts it too.
fn plain(launch: &PaneLaunch) -> PaneLaunch {
    let kind = match &launch.kind {
        LaunchKind::WorkspaceShell(_) => LaunchKind::Shell,
        kind => kind.clone(),
    };
    PaneLaunch { kind, dir: launch.dir.clone() }
}

/// Make sure pane `id` of `project` runs on `link`'s machine (or on the
/// machine `launch` names, through it), spawning `launch` there at `size`
/// (resolved with the far config) when it doesn't. `Ok(true)` when this call
/// spawned it. Blocking.
pub fn ensure_pane_over(
    link: &dyn RelayLink,
    project: &str,
    id: &PaneId,
    launch: &PaneLaunch,
    size: GridSize,
) -> Result<bool, RemotePaneError> {
    let request = PaneRequest::Ensure {
        id: id.clone(),
        launch: plain(launch),
        cols: size.cols,
        rows: size.rows,
    };
    match pane_call_on(link, project, launch.kind.machine(), request)? {
        PaneReply::Ensured { spawned, .. } => Ok(spawned),
        other => Err(pane_reply_error(link.host(), other)),
    }
}

/// The attach-only look at pane `id` of `project` on `link`'s machine (`on`
/// another of the project's, through it): live, on its way out, or gone and
/// how ([`FarProbe`]). Blocking.
pub fn probe_pane_over(
    link: &dyn RelayLink,
    project: &str,
    id: &PaneId,
    on: Option<&str>,
) -> Result<FarProbe, RemotePaneError> {
    match pane_call_on(link, project, on, PaneRequest::Probe { id: id.clone() })? {
        PaneReply::Probed { probe } => Ok(probe),
        other => Err(pane_reply_error(link.host(), other)),
    }
}

/// The load menu's facts on `link`'s machine, for `project` there (its
/// editor, runners and agents, and what is installed there). Blocking.
pub fn pane_menu_over(link: &dyn RelayLink, project: &str) -> Result<FarMenu, RemotePaneError> {
    match pane_call(link, project, &PaneRequest::Menu)? {
        PaneReply::Menu { menu, home, checkout } => Ok(FarMenu { menu, home, checkout }),
        other => Err(pane_reply_error(link.host(), other)),
    }
}

/// What pane `id`'s session of `project` on `link`'s machine (`on` another of
/// the project's, through it) is doing, asked over a session stream that never attaches, so any far Shelbi that has
/// panes takes the question (one that can't answer it is
/// [`PaneActivity::Unknown`]). Blocking.
pub fn pane_activity_over(link: &dyn RelayLink, project: &str, id: &PaneId, on: Option<&str>) -> PaneActivity {
    use shelbi_proto::SessionOpenError;
    match pane_stream(link, project, &SessionRef::pane(id, on)) {
        Ok(stream) => super::pane::transport_activity(Box::new(stream)),
        // Exiting counts as over: its exit is written.
        Err(PaneStreamError::Far(SessionOpenError::NoSession { .. })) => PaneActivity::Ended,
        Err(_) => PaneActivity::Unknown,
    }
}

/// Where a shell at `place` opens on `link`'s machine, in `project` there
/// (`""` for none), and what its tab says. A far Shelbi from before remote
/// shells is [`RemotePaneError::ShellsUnsupported`]. Blocking.
pub fn place_shell_over(link: &dyn RelayLink, project: &str, place: FarPlace) -> Result<PlacedShell, RemotePaneError> {
    let too_old = || RemotePaneError::ShellsUnsupported { host: link.host().to_string() };
    match pane_call(link, project, &PaneRequest::Place { place }) {
        Ok(PaneReply::Placed { shell }) => Ok(shell),
        Ok(PaneReply::Failed { message }) if message == UNKNOWN_REQUEST => Err(too_old()),
        Ok(other) => Err(pane_reply_error(link.host(), other)),
        Err(RemotePaneError::Unsupported { .. }) => Err(too_old()),
        Err(error) => Err(error),
    }
}

/// Attach to pane `id` of `project` on `link`'s machine (`on` another of the
/// project's, through it) with a full replay, through the relay's `session`
/// service. A pane's session never comes back
/// by itself, so one that isn't there is a message (its pane offers
/// Relaunch), unless `fresh` (just spawned, not registered yet): then it is
/// starting. Blocking.
pub fn attach_pane_over(
    link: &dyn RelayLink,
    project: &str,
    id: &PaneId,
    on: Option<&str>,
    fresh: bool,
) -> Result<Connected, ConnectFailure> {
    let target = SessionRef::pane(id, on);
    let want = discovery_name(project, &target);
    let stream = open_pane_session(link, project, &target, &want, fresh)?;
    connect_stream(stream, link, &want)
}

/// Why a pane's session stream didn't open.
enum PaneStreamError {
    /// The far side's answer about the session.
    Far(shelbi_proto::SessionOpenError),
    /// The link's own failure.
    Link(RemotePaneError),
}

/// A stream to pane session `target` through the `session` service.
fn pane_stream(
    link: &dyn RelayLink,
    project: &str,
    target: &SessionRef,
) -> Result<shelbi_client::RelayStream, PaneStreamError> {
    let service = shelbi_proto::RelayService::Session {
        project: project.to_string(),
        target: target.to_target(),
    };
    link.open_service(service).map_err(|e| match e {
        ClientError::Relay(error) => PaneStreamError::Far(shelbi_proto::SessionOpenError::from_wire(&error)),
        other => PaneStreamError::Link(pane_open_error(link, other)),
    })
}

/// [`pane_stream`] to the session named `want`, classified as
/// [`attach_pane_over`] says.
fn open_pane_session(
    link: &dyn RelayLink,
    project: &str,
    target: &SessionRef,
    want: &str,
    fresh: bool,
) -> Result<shelbi_client::RelayStream, ConnectFailure> {
    use shelbi_proto::SessionOpenError;
    pane_stream(link, project, target).map_err(|e| match e {
        PaneStreamError::Far(SessionOpenError::Unreachable { message }) => ConnectFailure::Unreachable(message),
        PaneStreamError::Far(SessionOpenError::NoSession { exited: false }) if fresh => {
            ConnectFailure::Starting(starting_error(want))
        }
        PaneStreamError::Far(SessionOpenError::NoSession { .. }) => {
            ConnectFailure::Message(no_live_session_error(want, None))
        }
        PaneStreamError::Far(SessionOpenError::Failed { message }) => {
            ConnectFailure::Message(format!("attaching to `{want}` on `{}`: {message}", link.host()))
        }
        PaneStreamError::Link(error) => error.into_connect_failure(),
    })
}

/// End pane `id` of `project` on `link`'s machine, or `on` another of the
/// project's (its pane closed): its session gets a hangup, sent over the session stream as a local pane's
/// is. `Ok` only when nothing runs under its name any more, or the hangup
/// was sent: a machine that can't be reached, or a session that couldn't be
/// opened, is an error, since it may still be running there. Blocking.
pub fn end_pane_over(
    link: &dyn RelayLink,
    project: &str,
    id: &PaneId,
    on: Option<&str>,
) -> Result<(), RemotePaneError> {
    use shelbi_proto::SessionOpenError;
    let host = link.host();
    let target = SessionRef::pane(id, on);
    let want = discovery_name(project, &target);
    let stream = match pane_stream(link, project, &target) {
        Ok(stream) => stream,
        // Nothing to end.
        Err(PaneStreamError::Far(SessionOpenError::NoSession { .. })) => return Ok(()),
        Err(PaneStreamError::Far(SessionOpenError::Unreachable { message })) => {
            return Err(RemotePaneError::Unreachable(message))
        }
        Err(PaneStreamError::Far(SessionOpenError::Failed { message })) => {
            return Err(RemotePaneError::Failed(format!("ending `{want}` on `{host}`: {message}")))
        }
        Err(PaneStreamError::Link(error)) => return Err(error),
    };
    let (conn, _events) =
        Connection::connect(Box::new(stream), None, capability::ALL).map_err(|e| pane_open_error(link, e))?;
    conn.kill(Some(super::pane::HANGUP))
        .map_err(|e| RemotePaneError::Failed(format!("ending `{want}` on `{host}`: {e}")))
}

/// A split pane in a remote tab: its session runs on the tab's machine, or
/// on another of its project's that the tab's machine reaches.
/// Attach-or-spawn by name, as [`super::PaneConnector`] is locally, with
/// the spawn done by the far relay ([`ensure_pane_over`]) and the attach
/// through it ([`attach_pane_over`]). It rides the window's
/// [`RemoteSessionConnector`] for its channel, so it reconnects exactly as
/// the window's other panes do.
pub struct RemotePaneConnector {
    sessions: Arc<RemoteSessionConnector>,
    id: PaneId,
    /// The project's machine it runs on, when that isn't the tab's.
    on: Option<String>,
    /// What to spawn when the far name has no live session; `None` only
    /// attaches (a restore).
    launch: Option<PaneLaunch>,
    size: GridSize,
    /// Held while a connect decides whether to spawn; `true` once it asked
    /// the far side to (a pane that then ends stays ended until a
    /// relaunch, which is a fresh connector).
    spawned: Mutex<bool>,
    ended: AtomicBool,
}

impl RemotePaneConnector {
    /// Attach to pane `id`'s far session, or have the far side spawn
    /// `launch` under its name at `size` when there is none.
    pub fn attach_or_spawn(
        sessions: Arc<RemoteSessionConnector>,
        id: PaneId,
        launch: PaneLaunch,
        size: GridSize,
    ) -> Self {
        RemotePaneConnector {
            sessions,
            id,
            on: launch.kind.machine().map(str::to_string),
            launch: Some(launch),
            size,
            spawned: Mutex::new(false),
            ended: AtomicBool::new(false),
        }
    }

    /// Only attach to pane `id`'s far session, `on` another of the project's
    /// machines when it runs there (a restore: a gone session shows its ended
    /// card).
    pub fn attach_only(sessions: Arc<RemoteSessionConnector>, id: PaneId, on: Option<&str>) -> Self {
        RemotePaneConnector {
            sessions,
            id,
            on: on.map(str::to_string),
            launch: None,
            size: GridSize::new(80, 24),
            spawned: Mutex::new(false),
            ended: AtomicBool::new(false),
        }
    }

    /// The pane this connects.
    pub fn id(&self) -> &PaneId {
        &self.id
    }

    /// The far load menu, over the same channel. Blocking.
    pub fn menu(&self, project: &str) -> Result<FarMenu, RemotePaneError> {
        let link = self.channel()?;
        pane_menu_over(&*link, project)
    }

    /// The attach-only look at the far session (for the ended card).
    /// Blocking.
    pub fn probe(&self, project: &str) -> Result<FarProbe, RemotePaneError> {
        let link = self.channel()?;
        probe_pane_over(&*link, project, &self.id, self.on.as_deref())
    }

    /// End the far session (its pane closed): a hangup, and no later
    /// connect spawns another. A spawn already asked for is waited out
    /// first, so the session it starts is the one that ends. Blocking.
    pub fn end(&self, project: &str) -> Result<(), RemotePaneError> {
        self.ended.store(true, Ordering::SeqCst);
        let _spawning = self.spawned.lock().unwrap_or_else(|p| p.into_inner());
        let link = self.channel()?;
        end_pane_over(&*link, project, &self.id, self.on.as_deref())
    }

    fn channel(&self) -> Result<Arc<dyn RelayLink>, RemotePaneError> {
        self.sessions.pane_channel()
    }

    fn check_open(&self) -> Result<(), ConnectFailure> {
        if self.ended.load(Ordering::SeqCst) {
            return Err(ConnectFailure::Message("The pane was closed.".to_string()));
        }
        Ok(())
    }
}

impl RemoteSessionConnector {
    /// Where a shell at `place` opens on this machine's far side
    /// ([`place_shell_over`]), in `project` there. Blocking.
    pub fn place_shell(&self, project: &str, place: FarPlace) -> Result<PlacedShell, RemotePaneError> {
        let link = self.pane_channel()?;
        place_shell_over(&*link, project, place)
    }

    /// What pane `id`'s session of `project` there is doing
    /// ([`pane_activity_over`]). Blocking.
    pub fn pane_activity(&self, project: &str, id: &PaneId, on: Option<&str>) -> PaneActivity {
        self.pane_channel().map_or(PaneActivity::Unknown, |link| pane_activity_over(&*link, project, id, on))
    }

    /// End pane `id` of `project` there, whichever connector started it
    /// ([`end_pane_over`]). Blocking.
    pub fn end_pane(&self, project: &str, id: &PaneId, on: Option<&str>) -> Result<(), RemotePaneError> {
        let link = self.pane_channel()?;
        end_pane_over(&*link, project, id, on)
    }

    /// The host's channel, for a pane request.
    fn pane_channel(&self) -> Result<Arc<dyn RelayLink>, RemotePaneError> {
        self.channel().map_err(|failure| match failure {
            ConnectFailure::Unreachable(m) => RemotePaneError::Unreachable(m),
            ConnectFailure::Message(m)
            | ConnectFailure::Starting(m)
            | ConnectFailure::Awaiting(m) => RemotePaneError::Failed(m),
            ConnectFailure::Idle(info) => RemotePaneError::Failed(info.name),
        })
    }
}

impl Connector for RemotePaneConnector {
    fn connect(&self, project: &str, _target: &SessionRef) -> Result<Connected, ConnectFailure> {
        self.check_open()?;
        let link = self.sessions.channel()?;
        let mut fresh = false;
        if let Some(launch) = &self.launch {
            let mut spawned = self.spawned.lock().unwrap_or_else(|p| p.into_inner());
            // Closed while the link came up: nothing starts.
            self.check_open()?;
            if !*spawned {
                fresh = ensure_pane_over(&*link, project, &self.id, launch, self.size)
                    .map_err(RemotePaneError::into_connect_failure)?;
                *spawned = true;
            }
        }
        attach_pane_over(&*link, project, &self.id, self.on.as_deref(), fresh)
    }

    fn drop_route(&self, project: &str, _target: &SessionRef) -> DropRoute {
        self.sessions.drop_route(project, &SessionRef::pane(&self.id, self.on.as_deref()))
    }
}
