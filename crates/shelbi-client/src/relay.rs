//! The remote transport: one relay per machine, one stdio channel for all its
//! sessions.
//!
//! A remote machine runs a single `shelbi relay` process the hub starts with
//! `ssh <host> shelbi relay`. It bridges one stdio channel to every session
//! socket on that host. The two ends live in two crates:
//!
//! - [`RelayChannel`] (hub side) is in `shelbi-client-core`, because it needs
//!   nothing but a byte stream to the relay (a phone can drive it too). It is
//!   re-exported here, so `shelbi_client::relay::RelayChannel` still names it.
//! - [`serve_relay`] (remote side) is here: the body of `shelbi relay`. It
//!   answers discovery from `~/.shelbi/sessions/`, connects a session socket
//!   per [`Open`](shelbi_proto::RelayFrame::Open), and forwards whole session
//!   frames in both directions **unchanged**, so it never has to understand
//!   the session protocol and speaks the frozen core to sessions weeks older
//!   than itself.
//!
//! **The relay holds nothing** — no PTYs, no session state. If it or the SSH
//! connection dies, the hub starts another; because the session never
//! restarted and keeps a continuous output sequence counter, a client reattach
//! (`Attach { since_seq }`) resumes with no lost or duplicated output.
//!
//! **Services (relay protocol v2).** Besides sessions, a stream can be opened
//! to a relay-side [`RelayService`](shelbi_proto::RelayService) with
//! [`RelayChannel::open_service`]: the far project's read `query` handler, a
//! filtered bridge to the far daemon's `control.sock`, and a one-way `changes`
//! subscription on the far `hub.sock` (see [`services`] for the server end and
//! its rules). The remote desktop window rides these.
//!
//! **Simulators (relay protocol v4).** The `simulator` service ([`sims`])
//! lists, starts and stops the far machine's simulators, and carries one's
//! picture down and its touches up, paced to what the link takes.
//!
//! **The remote API.** The `remote` service ([`remote`]) carries what a phone
//! reads and does on this machine's hub, agreed by feature rather than by
//! version. Like `drop`, it came without a new relay version.
//!
//! **Drops.** The `drop` service ([`drops`]) saves files for a session. It came
//! without a new version: an older relay refuses it as unknown
//! ([`shelbi_proto::UNKNOWN_SERVICE`]).
//!
//! Runtime-agnostic like the rest of the crate: plain threads and blocking
//! [`Read`]/[`Write`], no tokio.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use shelbi_proto::{frame_boundary, ProtoError, RelayFrame, RelaySession};

pub mod drop_cleanup;
pub mod drops;
pub mod remote;
pub mod services;
pub mod sims;

pub use remote::{RemoteConn, RemoteHandler, RemoteOutbox};
pub use services::{control_refusal, DropRouter, PaneHandler, QueryHandler, SessionOpener};
pub use shelbi_client_core::relay::*;
pub use sims::{SimHandler, SimHost, SimRouter, SimServices};

use crate::error::ClientError;


// ---------------------------------------------------------------------------
// Remote side: the `shelbi relay` server
// ---------------------------------------------------------------------------

/// A shared, lockable channel writer for the relay server: forwarder threads
/// and the main loop all write whole relay frames through it.
type SharedOut = Arc<Mutex<Box<dyn Write + Send>>>;

fn send_out(out: &SharedOut, frame: &RelayFrame) -> io::Result<()> {
    let bytes = frame.encode().map_err(io::Error::other)?;
    let mut w = out.lock().map_err(|_| io::Error::other("relay out poisoned"))?;
    w.write_all(&bytes)?;
    w.flush()
}

/// The open streams on the relay, by id.
type Links = Arc<Mutex<HashMap<u32, services::Link>>>;

/// What a relay serves besides sessions (relay protocol v2). Each is optional:
/// a stream opened to a service that is not configured is answered with
/// [`RelayFrame::OpenError`], and the channel stays up.
#[derive(Clone, Default)]
pub struct RelayServices {
    /// Answers the `query` service. The far CLI injects one backed by its
    /// readers.
    pub query: Option<QueryHandler>,
    /// The far daemon's `control.sock`, bridged (filtered) by the `control`
    /// service. Connected per stream; the relay never starts the daemon.
    pub control_socket: Option<PathBuf>,
    /// The far daemon's `hub.sock`, which the `changes` service subscribes on.
    /// Only the relay's own `subscribe` frame is ever written to it.
    pub hub_socket: Option<PathBuf>,
    /// Where the `drop` service saves what is dropped on a terminal of this
    /// machine (each drop in a fresh directory under it, removed again once
    /// it's old: [`drop_cleanup`]). `None`: it takes none.
    pub drop_dir: Option<PathBuf>,
    /// Told why old drops couldn't be removed. The drop that came in goes on.
    pub drop_log: Option<drop_cleanup::DropLog>,
    /// Finds the machine a `drop` for one of a project's sessions goes to. The
    /// far CLI injects one backed by `shelbi_orchestrator::session_connect`.
    /// `None`: only a `drop` for this machine itself is taken.
    pub drop: Option<DropRouter>,
    /// Resolves the `session` service's target to a transport to that
    /// session, wherever the far project runs it. The far CLI injects one
    /// backed by `shelbi_orchestrator::session_connect`. `None`: no `session`.
    pub session: Option<SessionOpener>,
    /// Answers the `pane` service (relay protocol v3): ensures, probes and
    /// reads the load menu of split panes on this machine. The far CLI
    /// injects one backed by `shelbi_app::panes::remote`. `None`: no `pane`.
    pub pane: Option<PaneHandler>,
    /// Answers the `simulator` service (relay protocol v4): this machine's
    /// simulators, and the way to another machine's. The far CLI injects one
    /// backed by `shelbi_orchestrator::sim_far`. `None`: no `simulator`.
    pub simulator: Option<SimServices>,
    /// Serves the `remote` service: the remote API on this machine's hub
    /// ([`remote`]). The far CLI injects one backed by
    /// `shelbi_orchestrator::remote_api`. `None`: no `remote`.
    pub remote: Option<RemoteHandler>,
    /// Refuse this machine's sessions by short id: `ListSessions` answers an
    /// empty list and `Open` an [`RelayFrame::OpenError`]. Set for a relay
    /// serving a paired device (`shelbi relay --device`), which reaches only
    /// the terminals the `session` service lets it open. `false` (the
    /// default): every local session is listed and opens, as it always has.
    pub refuse_local_sessions: bool,
}

impl std::fmt::Debug for RelayServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayServices")
            .field("query", &self.query.is_some())
            .field("control_socket", &self.control_socket)
            .field("hub_socket", &self.hub_socket)
            .field("drop_dir", &self.drop_dir)
            .field("drop_log", &self.drop_log.is_some())
            .field("drop", &self.drop.is_some())
            .field("session", &self.session.is_some())
            .field("pane", &self.pane.is_some())
            .field("simulator", &self.simulator.is_some())
            .field("remote", &self.remote.is_some())
            .field("refuse_local_sessions", &self.refuse_local_sessions)
            .finish()
    }
}

/// Run the `shelbi relay` server with sessions only: [`serve_relay_with`] and
/// no [`RelayServices`].
pub fn serve_relay(
    read: Box<dyn Read + Send>,
    write: Box<dyn Write + Send>,
    sessions_root: &Path,
) -> Result<(), ClientError> {
    serve_relay_with(read, write, sessions_root, RelayServices::default())
}

/// Run the `shelbi relay` server: bridge the stdio channel (`read`/`write`) to
/// every session socket under `sessions_root` (`~/.shelbi/sessions/`), and to
/// the configured `services`.
///
/// It answers discovery, connects a session socket per `Open`, and forwards
/// whole frames both ways unchanged; an `OpenService` opens one of `services`
/// (see [`services`]). Returns when the channel closes (the SSH connection
/// dropped, EOF on `read`); the hub then starts a fresh relay. The relay holds
/// no session state, so there is nothing to clean up but the in-flight socket
/// connections, which close with it.
pub fn serve_relay_with(
    read: Box<dyn Read + Send>,
    write: Box<dyn Write + Send>,
    sessions_root: &Path,
    services: RelayServices,
) -> Result<(), ClientError> {
    let out: SharedOut = Arc::new(Mutex::new(write));
    let links: Links = Arc::new(Mutex::new(HashMap::new()));
    let sessions_root = sessions_root.to_path_buf();

    // Announce ourselves: the client reads this to know it may open services.
    send_out(
        &out,
        &RelayFrame::Hello {
            version: shelbi_proto::RELAY_PROTOCOL_VERSION,
        },
    )?;

    let mut read = read;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        loop {
            match RelayFrame::decode(&buf) {
                Ok((frame, consumed)) => {
                    buf.drain(..consumed);
                    handle_server_frame(frame, &out, &links, &sessions_root, &services);
                }
                Err(ProtoError::Incomplete { .. }) => break,
                Err(_) => {
                    shutdown_links(&links);
                    return Ok(());
                }
            }
        }
        match read.read(&mut chunk) {
            Ok(0) | Err(_) => {
                shutdown_links(&links);
                return Ok(());
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// Why an `Open` by short id is refused on a relay for a paired device.
pub const LOCAL_SESSIONS_REFUSED: &str =
    "this device can't open a session by id: it opens the agents the remote API names";

fn handle_server_frame(
    frame: RelayFrame,
    out: &SharedOut,
    links: &Links,
    sessions_root: &Path,
    services: &RelayServices,
) {
    match frame {
        RelayFrame::Hello { .. } => {}
        RelayFrame::ListSessions => {
            let sessions = if services.refuse_local_sessions {
                Vec::new()
            } else {
                discover_sessions(sessions_root)
            };
            let _ = send_out(out, &RelayFrame::SessionList { sessions });
        }
        RelayFrame::Open { stream, .. } if services.refuse_local_sessions => {
            let _ = send_out(
                out,
                &RelayFrame::OpenError {
                    stream,
                    error: LOCAL_SESSIONS_REFUSED.into(),
                },
            );
        }
        RelayFrame::Open { stream, short_id } => {
            open_session_stream(stream, &short_id, out, links, sessions_root);
        }
        RelayFrame::OpenService { stream, service } => {
            services::open(stream, service, services, out, links);
        }
        RelayFrame::Data { stream, bytes } => {
            // hub → far end: the stream's link decides where the bytes go (a
            // session socket gets them straight; a service filters or drops
            // them). A link that fails is dropped and the hub told.
            let mut guard = links.lock().unwrap();
            let drop_it = match guard.get_mut(&stream) {
                Some(link) => link.accept(stream, &bytes, out).is_err(),
                None => false,
            };
            if drop_it {
                if let Some(link) = guard.remove(&stream) {
                    link.shutdown();
                }
                drop(guard);
                let _ = send_out(out, &RelayFrame::Close { stream });
            }
        }
        RelayFrame::Close { stream } => {
            if let Some(link) = links.lock().unwrap().remove(&stream) {
                link.shutdown();
            }
        }
        RelayFrame::Ping => {
            let _ = send_out(out, &RelayFrame::Pong);
        }
        RelayFrame::Pong | RelayFrame::SessionList { .. } | RelayFrame::Opened { .. }
        | RelayFrame::OpenError { .. } => {}
    }
}

/// Connect the session socket for `short_id` and start forwarding it to the
/// hub as `stream`.
fn open_session_stream(
    stream: u32,
    short_id: &str,
    out: &SharedOut,
    links: &Links,
    sessions_root: &Path,
) {
    let sock = sessions_root.join(short_id).join("sock");
    let conn = match crate::transport::connect_local(&sock) {
        Ok(c) => c,
        Err(e) => {
            let _ = send_out(
                out,
                &RelayFrame::OpenError {
                    stream,
                    error: format!("connect {}: {e}", sock.display()),
                },
            );
            return;
        }
    };
    let read_half = match conn.try_clone() {
        Ok(r) => r,
        Err(e) => {
            let _ = send_out(
                out,
                &RelayFrame::OpenError {
                    stream,
                    error: format!("clone socket: {e}"),
                },
            );
            return;
        }
    };
    links
        .lock()
        .unwrap()
        .insert(stream, services::Link::Session(conn));
    let _ = send_out(out, &RelayFrame::Opened { stream });

    // Forward session → hub: peel whole frames (by the length prefix alone, so
    // an additive-capability frame we cannot decode still forwards whole) and
    // wrap each in a `Data`.
    let out = out.clone();
    let links = links.clone();
    std::thread::spawn(move || forward_to_hub(stream, read_half, Peel::SessionFrames, out, links));
}

/// How [`forward_to_hub`] cuts what it reads into `Data` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peel {
    /// Whole session frames, one per `Data`: the hub-side demux's drop-to-replay
    /// needs each `Data` to start at a frame boundary.
    SessionFrames,
    /// Bytes as they arrive (a service stream, read as a byte stream).
    Raw,
}

fn forward_to_hub(
    stream: u32,
    mut sock_read: impl Read,
    peel: Peel,
    out: SharedOut,
    links: Links,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    'outer: loop {
        if peel == Peel::SessionFrames {
            loop {
                match frame_boundary(&buf) {
                    Ok(total) => {
                        let frame: Vec<u8> = buf.drain(..total).collect();
                        if send_out(&out, &RelayFrame::Data { stream, bytes: frame }).is_err() {
                            break 'outer;
                        }
                    }
                    Err(ProtoError::Incomplete { .. }) => break,
                    Err(_) => break 'outer, // malformed from the session: stop
                }
            }
        }
        match sock_read.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) if peel == Peel::Raw => {
                let bytes = chunk[..n].to_vec();
                if send_out(&out, &RelayFrame::Data { stream, bytes }).is_err() {
                    break;
                }
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    // The far end closed (or we stopped): tell the hub and forget the link. A
    // stream the hub already closed is gone from `links`; it needs no `Close`.
    let known = links.lock().unwrap().remove(&stream);
    if let Some(link) = known {
        link.shutdown();
        let _ = send_out(&out, &RelayFrame::Close { stream });
    }
}

fn shutdown_links(links: &Links) {
    for (_, link) in links.lock().unwrap().drain() {
        link.shutdown();
    }
}

/// Enumerate the machine's sessions as [`RelaySession`]s, skipping any that
/// cannot be read. A missing root means no session has ever started.
fn discover_sessions(root: &Path) -> Vec<RelaySession> {
    match crate::discovery::list(root) {
        Ok(found) => found
            .into_iter()
            .map(|s| RelaySession {
                short_id: s.short_id,
                name: s.meta.name,
                task: s.meta.task,
                argv: s.meta.argv,
                cwd: s.meta.cwd.to_string_lossy().into_owned(),
                alive: s.alive,
                protocol_version: s.meta.protocol_version,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}
