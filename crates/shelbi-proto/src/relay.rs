//! The **relay envelope** — the multiplexing layer for remote machines.
//!
//! NOT FROZEN, and wholly separate from the session protocol. A remote machine
//! runs one `shelbi relay` process (started by the hub over `ssh <host> shelbi
//! relay`) that bridges a **single stdio channel** to every session socket on
//! that host — one channel and not one per session, because sshd allows ten
//! sessions per multiplexed connection by default. Frames on that channel carry
//! a `stream` identifier so many logical connections share the one pipe; the
//! session-protocol frames ([`crate::Frame`] / [`crate::ExtFrame`]) ride inside
//! [`RelayFrame::Data`] **unchanged**, so the relay never has to understand
//! them and a current relay speaks the frozen core to sessions that may be
//! weeks old.
//!
//! The relay holds nothing — no PTYs, no session state. If it or the SSH
//! connection dies, the hub starts another and each client reattaches by
//! sequence number (the session, which never restarted, keeps a continuous
//! sequence counter). The channel carries its own [`RelayFrame::Ping`] /
//! [`RelayFrame::Pong`] keepalive so a dead connection is noticed quickly and
//! turned into "unreachable", never "dead".
//!
//! ## Framing
//!
//! Same length-prefix shape as the session protocol, `[len: u32 BE][type:
//! u8][payload]`, with its own one-byte type space (this is a distinct frame
//! family carried on a distinct channel, so there is no overlap with
//! [`crate::FrameType`]). Control frames carry JSON; the one high-volume frame,
//! [`RelayFrame::Data`], carries `[stream: u32 BE][session-frame bytes]` raw.
//!
//! ## Services (v2)
//!
//! Version 2 adds one frame, [`RelayFrame::OpenService`], which opens a logical
//! stream to a named [`RelayService`] rather than a session: the far project's
//! read `query` handler, a filtered bridge to the far daemon's `control.sock`,
//! a one-way `changes` subscription on the far `hub.sock`, a `drop` of files, or a
//! `session` of the far project on whichever of its machines it runs (a second
//! hop through the far side's own relay). It is answered by
//! [`RelayFrame::Opened`] / [`RelayFrame::OpenError`] exactly like
//! [`RelayFrame::Open`], and the stream's bytes then ride [`RelayFrame::Data`].
//! A v1 relay ends the channel on a frame type it does not know, so a client
//! reads the relay's [`RelayFrame::Hello`] first and sends `OpenService` only
//! when its version is at least [`RELAY_SERVICES_VERSION`].
//!
//! ## Panes (v3)
//!
//! Version 3 adds no frame. It adds the [`RelayService::Pane`] service, which
//! spawns a split pane's session on the far machine (resolved there, with the
//! far config), probes one, and reads the far load menu, and the
//! [`SessionTarget::Pane`] target, which attaches to one through the
//! `session` service. A v2 relay would answer both with an
//! [`RelayFrame::OpenError`] (it decodes them as `Unknown`), but a client
//! checks the hello first and refuses with a typed reason without asking
//! ([`RELAY_PANES_VERSION`]).
//!
//! [`SessionTarget::MachinePane`] came later without a new version: a pane is
//! started on another machine through the `pane` service first, which an older
//! relay refuses, so it is never asked to attach to one. [`RelayService::Drop`]
//! did too: an older relay answers it with [`UNKNOWN_SERVICE`], which says as
//! much as a version would.
//!
//! ## The remote API
//!
//! [`RelayService::Remote`] came without a new version, as `drop` did: an
//! older relay answers it with [`UNKNOWN_SERVICE`], and the client names the
//! far Shelbi as too old (`shelbi_remote_api::FIRST_SHELBI_VERSION`). What
//! rides it is agreed by feature, not by this version
//! (`shelbi_remote_api`).
//!
//! ## Simulators (v4)
//!
//! Version 4 adds no frame. It adds the [`RelayService::Simulator`] service:
//! the simulators Shelbi runs on the far machine (`shelbi-sim` hosts), to
//! list, start and stop, and to watch and touch one. A client checks the hello
//! and never sends it to an older relay ([`RELAY_SIMULATORS_VERSION`]), so it
//! can name the far Shelbi as too old rather than show an error it doesn't
//! explain.

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;

const LEN_PREFIX: usize = 4;

/// Version of the relay channel protocol this build speaks, exchanged in the
/// [`RelayFrame::Hello`]. The relay runs whatever binary the far host has
/// installed, which may be older than the client: a client reads the relay's
/// hello before opening a [`RelayService`] (see [`RELAY_SERVICES_VERSION`]).
/// Not a frozen core.
///
/// v2 adds [`RelayFrame::OpenService`] and the [`RelayService`]s behind it.
/// v3 adds the [`RelayService::Pane`] service and [`SessionTarget::Pane`].
/// v4 adds the [`RelayService::Simulator`] service.
pub const RELAY_PROTOCOL_VERSION: u16 = 4;

/// The first relay protocol version that understands
/// [`RelayFrame::OpenService`]. A relay announcing less ends the channel on
/// that frame, so a client must never send it one.
pub const RELAY_SERVICES_VERSION: u16 = 2;

/// The first relay protocol version with the [`RelayService::Pane`] service
/// and the [`SessionTarget::Pane`] target. A client never asks an older relay
/// for either: it refuses the split with the far Shelbi named as too old.
pub const RELAY_PANES_VERSION: u16 = 3;

/// The first relay protocol version with the [`RelayService::Simulator`]
/// service. A client never asks an older relay for it: it says the far Shelbi
/// is too old to show its simulators.
pub const RELAY_SIMULATORS_VERSION: u16 = 4;

/// The [`RelayFrame::OpenError`] a relay answers a service it doesn't know with.
/// Every v2 and later relay says it in these words, so a client can tell a far
/// Shelbi too old for a service from one that couldn't open it.
pub const UNKNOWN_SERVICE: &str = "unknown relay service";

/// The one-byte type tag leading each relay frame's payload. Its own space,
/// unrelated to [`crate::FrameType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RelayType {
    /// [`RelayFrame::Hello`] — JSON.
    Hello = 0x01,
    /// [`RelayFrame::ListSessions`] — discovery request (empty payload).
    ListSessions = 0x02,
    /// [`RelayFrame::SessionList`] — discovery reply (JSON).
    SessionList = 0x03,
    /// [`RelayFrame::Open`] — open a logical stream to a session (JSON).
    Open = 0x04,
    /// [`RelayFrame::Opened`] — stream opened (JSON).
    Opened = 0x05,
    /// [`RelayFrame::OpenError`] — open failed (JSON).
    OpenError = 0x06,
    /// [`RelayFrame::Data`] — multiplexed session bytes: `[stream BE][bytes]`.
    Data = 0x07,
    /// [`RelayFrame::Close`] — tear a logical stream down (JSON).
    Close = 0x08,
    /// [`RelayFrame::Ping`] — channel keepalive probe (empty payload).
    Ping = 0x09,
    /// [`RelayFrame::Pong`] — channel keepalive reply (empty payload).
    Pong = 0x0a,
    /// [`RelayFrame::OpenService`] — open a logical stream to a service (JSON).
    /// Protocol v2.
    OpenService = 0x0b,
}

impl RelayType {
    /// Map a wire byte to a relay type, or `None` if it is not one.
    pub fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            0x01 => Self::Hello,
            0x02 => Self::ListSessions,
            0x03 => Self::SessionList,
            0x04 => Self::Open,
            0x05 => Self::Opened,
            0x06 => Self::OpenError,
            0x07 => Self::Data,
            0x08 => Self::Close,
            0x09 => Self::Ping,
            0x0a => Self::Pong,
            0x0b => Self::OpenService,
            _ => return None,
        })
    }
}

/// One session the relay found on its machine, reported in a [`SessionList`].
/// This is the relay's projection of a discovered session directory; it carries
/// what the hub needs to decide what to [`open`](RelayFrame::Open) without a
/// second round trip.
///
/// [`SessionList`]: RelayFrame::SessionList
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySession {
    /// Short directory id (the hash under `~/.shelbi/sessions/`) — the handle to
    /// pass back in [`RelayFrame::Open`].
    pub short_id: String,
    /// Readable session name from `meta.json`.
    pub name: String,
    /// Task id this session serves, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The child command line.
    pub argv: Vec<String>,
    /// The child's working directory.
    pub cwd: String,
    /// Whether the session's lifetime lock is held (i.e. it is live).
    pub alive: bool,
    /// The frozen-core protocol version the session speaks.
    pub protocol_version: u16,
}

/// A service a client can open a stream to with [`RelayFrame::OpenService`]
/// (protocol v2). Each runs inside the far `shelbi relay`:
///
/// - [`Query`](RelayService::Query): request/response reads, each message
///   framed `[len: u32 BE][json]`, answered by a handler the far CLI injects.
/// - [`Control`](RelayService::Control): a bridge to the far daemon's
///   `control.sock`. The relay decodes every client frame and refuses the
///   ones a remote window may not send (quitting Shelbi, reloading or
///   detaching every client, quitting another project); `project` is the
///   window's own project.
/// - [`Changes`](RelayService::Changes): the relay subscribes to the far
///   `hub.sock` for `project` itself and forwards the notification lines
///   down. One way: nothing the client writes reaches `hub.sock`.
/// - [`Drop`](RelayService::Drop): the files and folders the user dropped on a
///   session's terminal. The relay saves them on the machine the session runs
///   on, passing them on through its own relay when that's another of the
///   project's machines, and answers their paths there. The messages are
///   `shelbi_client::relay::drops`'.
/// - [`Session`](RelayService::Session): a session of `project`, wherever the
///   far project runs it. The far relay resolves `target` as the far hub
///   would (`shelbi_orchestrator::session_connect`): a session on the far
///   machine itself, or one on another of the far project's machines, reached
///   through the far side's own relay to it (a second hop). The stream then
///   carries that session's frames both ways unchanged, like an
///   [`Open`](RelayFrame::Open)ed one, so the client speaks the session
///   protocol end to end. A failed open answers [`RelayFrame::OpenError`]
///   whose `error` is a [`SessionOpenError`] ([`SessionOpenError::to_wire`]).
/// - [`Simulator`](RelayService::Simulator) (protocol v4): the simulators
///   of `project` on the far machine, or with `machine` on another of the far
///   project's machines (a second hop through the far side's own relay).
///   Without `attach` it is request/response like `query`
///   (`shelbi_app::sim_remote`'s messages); with it, the stream carries the
///   simulator protocol (`crate::sim`) to and from that simulator's host,
///   the relay pacing its pictures to what the link takes.
/// - [`Pane`](RelayService::Pane) (protocol v3): split panes of `project`
///   on the far machine. Request/response like `query` (each message framed
///   `[len: u32 BE][json]`), answered by a handler the far CLI injects:
///   ensure a pane's session (resolve its launch with the far config and
///   spawn it there), probe one, or read the far load menu. The messages are
///   `shelbi_app::panes::remote`'s; the relay doesn't look inside them. The
///   session itself is then attached through
///   [`Session`](RelayService::Session) with [`SessionTarget::Pane`].
/// - [`Remote`](RelayService::Remote): the remote API, what a phone (or a
///   remote window) reads and does on this machine's hub. Messages both ways,
///   framed `[len: u32 BE][json]`, agreed by feature and not by version
///   (`shelbi_remote_api`). With `project`, the connection may touch only
///   that project.
///
/// On the wire it is `{"name": "<service>", ...}`. A name this build does not
/// know decodes as [`Unknown`](RelayService::Unknown), which the relay answers
/// with [`RelayFrame::OpenError`] rather than ending the channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum RelayService {
    /// The far project's read queries.
    Query,
    /// The far daemon's control socket, filtered.
    Control {
        /// The project the remote window shows.
        project: String,
    },
    /// The far hub's change notifications for `project`, one way.
    Changes {
        /// The project to subscribe to.
        project: String,
    },
    /// Save the files and folders the client sends where a session can read
    /// them, and answer their paths.
    Drop {
        /// The project the session belongs to (`""` for a projectless shell
        /// tab's).
        project: String,
        /// The session they're for. `None` saves them on the relay's own
        /// machine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SessionTarget>,
    },
    /// A session of `project`, on whichever of its machines it runs.
    Session {
        /// The project the session belongs to.
        project: String,
        /// Which of the project's sessions.
        target: SessionTarget,
    },
    /// Split panes of `project` on the far machine (protocol v3).
    Pane {
        /// The project the panes belong to (`""` for a projectless shell
        /// tab's).
        project: String,
    },
    /// The simulators of `project` (protocol v4).
    Simulator {
        /// The project they run for.
        project: String,
        /// Another of the far project's machines, by its name there: the far
        /// side passes the stream on to that machine's relay. `None`: the far
        /// machine itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// A simulator's id there (`s3`): the stream is that simulator's
        /// host's. `None`: requests about them all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attach: Option<String>,
    },
    /// The remote API (`shelbi_remote_api`). Came without a new relay
    /// version: an older relay answers [`UNKNOWN_SERVICE`].
    Remote {
        /// The one project the connection may touch (a remote window's).
        /// `None`: every project on the machine (a phone's).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// A service this build does not know (a newer client's).
    #[serde(other)]
    Unknown,
}

impl RelayService {
    /// The service's wire name.
    pub fn name(&self) -> &'static str {
        match self {
            RelayService::Query => "query",
            RelayService::Control { .. } => "control",
            RelayService::Changes { .. } => "changes",
            RelayService::Drop { .. } => "drop",
            RelayService::Session { .. } => "session",
            RelayService::Pane { .. } => "pane",
            RelayService::Simulator { .. } => "simulator",
            RelayService::Remote { .. } => "remote",
            RelayService::Unknown => "unknown",
        }
    }
}

/// Which of a project's sessions a [`RelayService::Session`] stream attaches
/// to: `shelbi_app::session::SessionRef` on the wire.
///
/// On the wire it is `{"kind": "<kind>", ...}`. A kind this build does not
/// know decodes as [`Unknown`](SessionTarget::Unknown), which the relay
/// refuses with [`RelayFrame::OpenError`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionTarget {
    /// The project's orchestrator.
    Orchestrator,
    /// A workspace's agent.
    Workspace {
        /// The workspace.
        workspace: String,
    },
    /// A review slot's content session (`role` is `editor` / `diff`).
    Review {
        /// The review workspace.
        slot: String,
        /// The content role.
        role: String,
    },
    /// A dev workspace's content session (`role` is `editor` / `diff` /
    /// `shell`).
    WorkspaceContent {
        /// The dev workspace.
        workspace: String,
        /// The content role.
        role: String,
    },
    /// A split pane's session, `<project>/pane/<id>` (protocol v3). `id` is
    /// the pane's id as `shelbi_app::panes::PaneId` spells it; the far side
    /// refuses one that doesn't parse.
    Pane {
        /// The pane's id.
        id: String,
    },
    /// A split pane's session on another of the project's machines (a
    /// workspace's shell, where the workspace is): the far side reaches it
    /// through its own relay there, never on its own machine.
    MachinePane {
        /// The machine's name in the far project's config.
        machine: String,
        /// The pane's id.
        id: String,
    },
    /// A kind this build does not know (a newer client's).
    #[serde(other)]
    Unknown,
}

impl RelayService {
    /// The relay protocol version a relay must speak to be asked for this
    /// service: [`RELAY_SIMULATORS_VERSION`] for simulators,
    /// [`RELAY_PANES_VERSION`] for anything about panes,
    /// [`RELAY_SERVICES_VERSION`] for the rest.
    pub fn min_version(&self) -> u16 {
        match self {
            RelayService::Simulator { .. } => RELAY_SIMULATORS_VERSION,
            RelayService::Pane { .. }
            | RelayService::Session {
                target: SessionTarget::Pane { .. } | SessionTarget::MachinePane { .. },
                ..
            } => RELAY_PANES_VERSION,
            _ => RELAY_SERVICES_VERSION,
        }
    }
}

/// Why a [`RelayService::Session`] stream did not open. It rides the
/// [`RelayFrame::OpenError`] `error` string as JSON ([`to_wire`]), so the
/// client can tell a machine it merely can't reach (keep reconnecting) from
/// one that answered.
///
/// [`to_wire`]: SessionOpenError::to_wire
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "session_error", rename_all = "snake_case")]
pub enum SessionOpenError {
    /// The machine the session runs on couldn't be reached (the far side's
    /// relay to it won't start or died). The session may well still run.
    Unreachable {
        /// A short human-readable reason.
        message: String,
    },
    /// The machine answered and has no live session by that name. `exited`:
    /// one ran and stopped there, rather than none ever having run.
    NoSession {
        /// Whether a dead session by that name is on record.
        exited: bool,
    },
    /// Anything else.
    Failed {
        /// A short human-readable reason.
        message: String,
    },
}

impl SessionOpenError {
    /// The [`RelayFrame::OpenError`] `error` string carrying this.
    pub fn to_wire(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| self.to_string())
    }

    /// Read an [`RelayFrame::OpenError`] `error` string. One that is not a
    /// [`SessionOpenError`] (a relay that doesn't know the service, a plain
    /// reason) is [`Failed`](SessionOpenError::Failed) with it as the message.
    pub fn from_wire(error: &str) -> SessionOpenError {
        serde_json::from_str(error).unwrap_or_else(|_| SessionOpenError::Failed {
            message: error.to_string(),
        })
    }
}

impl std::fmt::Display for SessionOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionOpenError::Unreachable { message } | SessionOpenError::Failed { message } => f.write_str(message),
            SessionOpenError::NoSession { exited: true } => f.write_str("the session exited"),
            SessionOpenError::NoSession { exited: false } => f.write_str("no live session"),
        }
    }
}

/// A decoded relay-channel frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayFrame {
    /// Protocol hello, sent by both ends first. The relay's tells the client
    /// whether it may send [`OpenService`](RelayFrame::OpenService); the
    /// client's is diagnostic.
    Hello {
        /// The sender's [`RELAY_PROTOCOL_VERSION`].
        version: u16,
    },
    /// Ask the relay to enumerate the sessions on its machine.
    ListSessions,
    /// The relay's answer to [`ListSessions`](RelayFrame::ListSessions).
    SessionList {
        /// Every session the relay found.
        sessions: Vec<RelaySession>,
    },
    /// Open a logical stream `stream` bridged to session `short_id`.
    Open {
        /// Hub-assigned stream id, unique for the channel's lifetime.
        stream: u32,
        /// The target session's short directory id.
        short_id: String,
    },
    /// Open a logical stream `stream` to the relay-side `service` (protocol
    /// v2). Answered by [`Opened`](RelayFrame::Opened) /
    /// [`OpenError`](RelayFrame::OpenError) like [`Open`](RelayFrame::Open).
    /// Never send it to a relay whose hello announced less than
    /// [`RELAY_SERVICES_VERSION`].
    OpenService {
        /// Client-assigned stream id, unique for the channel's lifetime (shared
        /// with [`Open`](RelayFrame::Open)'s id space).
        stream: u32,
        /// The service to open.
        service: RelayService,
    },
    /// The relay connected the session socket (or service) for `stream`.
    Opened {
        /// The stream that is now open.
        stream: u32,
    },
    /// The relay could not open `stream` (no such session, dead socket, …).
    OpenError {
        /// The stream that failed to open.
        stream: u32,
        /// A short human-readable reason.
        error: String,
    },
    /// Multiplexed session bytes for one logical stream, in either direction.
    /// From the relay these are whole session frames (so a hub-side drop stays
    /// frame-aligned); toward the relay they are whatever the client wrote.
    Data {
        /// The logical stream these bytes belong to.
        stream: u32,
        /// Raw session-protocol bytes, forwarded unchanged.
        bytes: Vec<u8>,
    },
    /// Tear down a logical stream (the session socket is closed on the far end).
    Close {
        /// The stream to close.
        stream: u32,
    },
    /// Channel keepalive probe.
    Ping,
    /// Channel keepalive reply.
    Pong,
}

// JSON bodies for the control variants. Kept private; the public surface is the
// `RelayFrame` enum.
#[derive(Serialize, Deserialize)]
struct HelloBody {
    version: u16,
}
#[derive(Serialize, Deserialize)]
struct SessionListBody {
    sessions: Vec<RelaySession>,
}
#[derive(Serialize, Deserialize)]
struct OpenBody {
    stream: u32,
    short_id: String,
}
#[derive(Serialize, Deserialize)]
struct OpenServiceBody {
    stream: u32,
    service: RelayService,
}
#[derive(Serialize, Deserialize)]
struct StreamBody {
    stream: u32,
}
#[derive(Serialize, Deserialize)]
struct OpenErrorBody {
    stream: u32,
    error: String,
}

impl RelayFrame {
    /// The wire type byte for this frame.
    pub fn relay_type(&self) -> RelayType {
        match self {
            RelayFrame::Hello { .. } => RelayType::Hello,
            RelayFrame::ListSessions => RelayType::ListSessions,
            RelayFrame::SessionList { .. } => RelayType::SessionList,
            RelayFrame::Open { .. } => RelayType::Open,
            RelayFrame::OpenService { .. } => RelayType::OpenService,
            RelayFrame::Opened { .. } => RelayType::Opened,
            RelayFrame::OpenError { .. } => RelayType::OpenError,
            RelayFrame::Data { .. } => RelayType::Data,
            RelayFrame::Close { .. } => RelayType::Close,
            RelayFrame::Ping => RelayType::Ping,
            RelayFrame::Pong => RelayType::Pong,
        }
    }

    fn encode_payload(&self) -> Result<Vec<u8>, ProtoError> {
        Ok(match self {
            RelayFrame::Hello { version } => serde_json::to_vec(&HelloBody { version: *version })?,
            RelayFrame::ListSessions | RelayFrame::Ping | RelayFrame::Pong => Vec::new(),
            RelayFrame::SessionList { sessions } => serde_json::to_vec(&SessionListBody {
                sessions: sessions.clone(),
            })?,
            RelayFrame::Open { stream, short_id } => serde_json::to_vec(&OpenBody {
                stream: *stream,
                short_id: short_id.clone(),
            })?,
            RelayFrame::OpenService { stream, service } => serde_json::to_vec(&OpenServiceBody {
                stream: *stream,
                service: service.clone(),
            })?,
            RelayFrame::Opened { stream } => serde_json::to_vec(&StreamBody { stream: *stream })?,
            RelayFrame::OpenError { stream, error } => serde_json::to_vec(&OpenErrorBody {
                stream: *stream,
                error: error.clone(),
            })?,
            RelayFrame::Close { stream } => serde_json::to_vec(&StreamBody { stream: *stream })?,
            RelayFrame::Data { stream, bytes } => {
                let mut buf = Vec::with_capacity(4 + bytes.len());
                buf.extend_from_slice(&stream.to_be_bytes());
                buf.extend_from_slice(bytes);
                buf
            }
        })
    }

    /// Encode to full wire bytes (length prefix + type byte + payload).
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let payload = self.encode_payload()?;
        let body_len = 1 + payload.len();
        if body_len > crate::MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(body_len));
        }
        let mut out = Vec::with_capacity(LEN_PREFIX + body_len);
        out.extend_from_slice(&(body_len as u32).to_be_bytes());
        out.push(self.relay_type() as u8);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decode a single relay frame from the front of `buf`, returning it and the
    /// number of bytes consumed. [`ProtoError::Incomplete`] when `buf` does not
    /// yet hold a whole frame.
    pub fn decode(buf: &[u8]) -> Result<(RelayFrame, usize), ProtoError> {
        if buf.len() < LEN_PREFIX {
            return Err(ProtoError::Incomplete {
                needed: Some(LEN_PREFIX - buf.len()),
            });
        }
        let body_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if body_len == 0 {
            return Err(ProtoError::MalformedPayload { kind: "relay" });
        }
        if body_len > crate::MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(body_len));
        }
        let total = LEN_PREFIX + body_len;
        if buf.len() < total {
            return Err(ProtoError::Incomplete {
                needed: Some(total - buf.len()),
            });
        }
        let type_byte = buf[LEN_PREFIX];
        let payload = &buf[LEN_PREFIX + 1..total];
        let ty = RelayType::from_u8(type_byte).ok_or(ProtoError::UnknownFrameType(type_byte))?;
        let frame = match ty {
            RelayType::Hello => {
                let b: HelloBody = serde_json::from_slice(payload)?;
                RelayFrame::Hello { version: b.version }
            }
            RelayType::ListSessions => RelayFrame::ListSessions,
            RelayType::SessionList => {
                let b: SessionListBody = serde_json::from_slice(payload)?;
                RelayFrame::SessionList { sessions: b.sessions }
            }
            RelayType::Open => {
                let b: OpenBody = serde_json::from_slice(payload)?;
                RelayFrame::Open {
                    stream: b.stream,
                    short_id: b.short_id,
                }
            }
            RelayType::OpenService => {
                let b: OpenServiceBody = serde_json::from_slice(payload)?;
                RelayFrame::OpenService {
                    stream: b.stream,
                    service: b.service,
                }
            }
            RelayType::Opened => {
                let b: StreamBody = serde_json::from_slice(payload)?;
                RelayFrame::Opened { stream: b.stream }
            }
            RelayType::OpenError => {
                let b: OpenErrorBody = serde_json::from_slice(payload)?;
                RelayFrame::OpenError {
                    stream: b.stream,
                    error: b.error,
                }
            }
            RelayType::Data => {
                if payload.len() < 4 {
                    return Err(ProtoError::MalformedPayload { kind: "relay-data" });
                }
                let stream = u32::from_be_bytes(payload[..4].try_into().unwrap());
                RelayFrame::Data {
                    stream,
                    bytes: payload[4..].to_vec(),
                }
            }
            RelayType::Close => {
                let b: StreamBody = serde_json::from_slice(payload)?;
                RelayFrame::Close { stream: b.stream }
            }
            RelayType::Ping => RelayFrame::Ping,
            RelayType::Pong => RelayFrame::Pong,
        };
        Ok((frame, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(frame: RelayFrame) {
        let bytes = frame.encode().expect("encode");
        let (decoded, consumed) = RelayFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded, frame);
        assert_eq!(consumed, bytes.len());
    }

    #[test]
    fn every_relay_frame_round_trips() {
        roundtrip(RelayFrame::Hello {
            version: RELAY_PROTOCOL_VERSION,
        });
        roundtrip(RelayFrame::ListSessions);
        roundtrip(RelayFrame::SessionList {
            sessions: vec![
                RelaySession {
                    short_id: "abc123".into(),
                    name: "demo/ws/alpha".into(),
                    task: Some("t-1".into()),
                    argv: vec!["claude".into()],
                    cwd: "/tmp/wt".into(),
                    alive: true,
                    protocol_version: 1,
                },
                RelaySession {
                    short_id: "def456".into(),
                    name: "demo/orch".into(),
                    task: None,
                    argv: vec!["/bin/sh".into()],
                    cwd: "/".into(),
                    alive: false,
                    protocol_version: 1,
                },
            ],
        });
        roundtrip(RelayFrame::Open {
            stream: 7,
            short_id: "abc123".into(),
        });
        roundtrip(RelayFrame::OpenService {
            stream: 8,
            service: RelayService::Query,
        });
        roundtrip(RelayFrame::OpenService {
            stream: 9,
            service: RelayService::Control {
                project: "demo".into(),
            },
        });
        roundtrip(RelayFrame::OpenService {
            stream: 10,
            service: RelayService::Changes {
                project: "demo".into(),
            },
        });
        roundtrip(RelayFrame::OpenService {
            stream: 11,
            service: RelayService::Remote { project: None },
        });
        roundtrip(RelayFrame::OpenService {
            stream: 12,
            service: RelayService::Remote {
                project: Some("demo".into()),
            },
        });
        roundtrip(RelayFrame::Opened { stream: 7 });
        roundtrip(RelayFrame::OpenError {
            stream: 9,
            error: "no such session".into(),
        });
        roundtrip(RelayFrame::Data {
            stream: 3,
            bytes: b"\x00\x00\x00\x05\x01{}".to_vec(),
        });
        roundtrip(RelayFrame::Data {
            stream: u32::MAX,
            bytes: vec![],
        });
        roundtrip(RelayFrame::Close { stream: 3 });
        roundtrip(RelayFrame::Ping);
        roundtrip(RelayFrame::Pong);
    }

    #[test]
    fn services_have_a_pinned_wire_shape() {
        let json = |s: &RelayService| serde_json::to_string(s).unwrap();
        assert_eq!(json(&RelayService::Query), r#"{"name":"query"}"#);
        assert_eq!(
            json(&RelayService::Control { project: "p".into() }),
            r#"{"name":"control","project":"p"}"#
        );
        assert_eq!(
            json(&RelayService::Changes { project: "p".into() }),
            r#"{"name":"changes","project":"p"}"#
        );
        assert_eq!(
            json(&RelayService::Drop { project: String::new(), target: None }),
            r#"{"name":"drop","project":""}"#
        );
        assert_eq!(
            json(&RelayService::Drop { project: "p".into(), target: Some(SessionTarget::Orchestrator) }),
            r#"{"name":"drop","project":"p","target":{"kind":"orchestrator"}}"#
        );
        assert_eq!(
            json(&RelayService::Session {
                project: "p".into(),
                target: SessionTarget::Workspace { workspace: "gamma".into() },
            }),
            r#"{"name":"session","project":"p","target":{"kind":"workspace","workspace":"gamma"}}"#
        );
        assert_eq!(
            serde_json::to_string(&SessionTarget::WorkspaceContent {
                workspace: "gamma".into(),
                role: "shell".into(),
            })
            .unwrap(),
            r#"{"kind":"workspace_content","workspace":"gamma","role":"shell"}"#
        );
        assert_eq!(
            serde_json::to_string(&SessionTarget::Orchestrator).unwrap(),
            r#"{"kind":"orchestrator"}"#
        );
        assert_eq!(
            json(&RelayService::Pane { project: "p".into() }),
            r#"{"name":"pane","project":"p"}"#
        );
        assert_eq!(
            serde_json::to_string(&SessionTarget::Pane { id: "k3v7q2xa".into() }).unwrap(),
            r#"{"kind":"pane","id":"k3v7q2xa"}"#
        );
        assert_eq!(
            serde_json::to_string(&SessionTarget::MachinePane { machine: "mac2".into(), id: "k3v7q2xa".into() }).unwrap(),
            r#"{"kind":"machine_pane","machine":"mac2","id":"k3v7q2xa"}"#
        );
        for s in [
            RelayService::Query,
            RelayService::Control { project: "p".into() },
            RelayService::Changes { project: "p".into() },
            RelayService::Pane { project: "p".into() },
        ] {
            assert!(json(&s).contains(s.name()));
        }
    }

    #[test]
    fn a_session_open_error_round_trips_through_the_open_error_string() {
        for e in [
            SessionOpenError::Unreachable {
                message: "`gpu-box` is unreachable".into(),
            },
            SessionOpenError::NoSession { exited: false },
            SessionOpenError::NoSession { exited: true },
            SessionOpenError::Failed { message: "boom".into() },
        ] {
            assert_eq!(SessionOpenError::from_wire(&e.to_wire()), e);
        }
        assert_eq!(
            SessionOpenError::NoSession { exited: true }.to_wire(),
            r#"{"session_error":"no_session","exited":true}"#
        );
        // A relay that doesn't know the service answers a plain reason.
        assert_eq!(
            SessionOpenError::from_wire("unknown relay service"),
            SessionOpenError::Failed {
                message: "unknown relay service".into()
            }
        );
        // An unknown target kind still decodes, so the relay can refuse it.
        let target: SessionTarget = serde_json::from_str(r#"{"kind":"hologram","x":1}"#).unwrap();
        assert_eq!(target, SessionTarget::Unknown);
    }

    #[test]
    fn panes_need_a_v3_relay_and_nothing_else_does() {
        let pane = SessionTarget::Pane { id: "k3v7q2xa".into() };
        assert_eq!(RelayService::Pane { project: "p".into() }.min_version(), RELAY_PANES_VERSION);
        assert_eq!(
            RelayService::Session { project: "p".into(), target: pane }.min_version(),
            RELAY_PANES_VERSION
        );
        let elsewhere = SessionTarget::MachinePane { machine: "mac2".into(), id: "k3v7q2xa".into() };
        assert_eq!(
            RelayService::Session { project: "p".into(), target: elsewhere }.min_version(),
            RELAY_PANES_VERSION
        );
        assert_eq!(
            RelayService::Session {
                project: "p".into(),
                target: SessionTarget::Orchestrator
            }
            .min_version(),
            RELAY_SERVICES_VERSION
        );
        assert_eq!(RelayService::Query.min_version(), RELAY_SERVICES_VERSION);
        const { assert!(RELAY_PROTOCOL_VERSION >= RELAY_PANES_VERSION) };
        const { assert!(RELAY_PROTOCOL_VERSION >= RELAY_SIMULATORS_VERSION) };
        let sim = RelayService::Simulator { project: "p".into(), machine: None, attach: Some("s3".into()) };
        assert_eq!(sim.min_version(), RELAY_SIMULATORS_VERSION);
        assert_eq!(
            serde_json::to_string(&sim).unwrap(),
            r#"{"name":"simulator","project":"p","attach":"s3"}"#
        );
        // A v3 relay would read it as a service it doesn't know.
        let older: RelayService = serde_json::from_str(r#"{"name":"simulator","project":"p"}"#).unwrap();
        assert_eq!(older, RelayService::Simulator { project: "p".into(), machine: None, attach: None });
        // A v2 relay reads both as unknown and refuses rather than
        // attaching to something else.
        let v2_target: SessionTarget = serde_json::from_str(r#"{"kind":"pane","id":"k3v7q2xa"}"#).unwrap();
        assert_eq!(v2_target, SessionTarget::Pane { id: "k3v7q2xa".into() });
    }

    #[test]
    fn an_unknown_service_decodes_instead_of_failing_the_frame() {
        // A newer client's service: the frame still decodes, so the relay can
        // answer OpenError and keep the channel up.
        let payload = br#"{"stream":4,"service":{"name":"teleport","to":"mars"}}"#;
        let mut buf = ((1 + payload.len()) as u32).to_be_bytes().to_vec();
        buf.push(RelayType::OpenService as u8);
        buf.extend_from_slice(payload);
        let (frame, _) = RelayFrame::decode(&buf).unwrap();
        assert_eq!(
            frame,
            RelayFrame::OpenService {
                stream: 4,
                service: RelayService::Unknown
            }
        );
    }

    #[test]
    fn decode_reports_bytes_consumed_across_a_stream() {
        let a = RelayFrame::Ping;
        let b = RelayFrame::Data {
            stream: 1,
            bytes: b"xyz".to_vec(),
        };
        let mut stream = a.encode().unwrap();
        stream.extend(b.encode().unwrap());
        let (f1, n1) = RelayFrame::decode(&stream).unwrap();
        assert_eq!(f1, a);
        let (f2, n2) = RelayFrame::decode(&stream[n1..]).unwrap();
        assert_eq!(f2, b);
        assert_eq!(n1 + n2, stream.len());
    }

    #[test]
    fn decode_incomplete_until_whole_frame_present() {
        let bytes = RelayFrame::Open {
            stream: 1,
            short_id: "abc".into(),
        }
        .encode()
        .unwrap();
        assert!(matches!(
            RelayFrame::decode(&bytes[..2]),
            Err(ProtoError::Incomplete { .. })
        ));
        assert!(matches!(
            RelayFrame::decode(&bytes[..bytes.len() - 1]),
            Err(ProtoError::Incomplete { .. })
        ));
        assert!(RelayFrame::decode(&bytes).is_ok());
    }

    #[test]
    fn decode_rejects_truncated_data_header() {
        // body_len = 1 (type) + 3 payload bytes, too short for the 4-byte stream.
        let mut buf = 4u32.to_be_bytes().to_vec();
        buf.push(RelayType::Data as u8);
        buf.extend_from_slice(&[1, 2, 3]);
        assert!(matches!(
            RelayFrame::decode(&buf),
            Err(ProtoError::MalformedPayload { kind: "relay-data" })
        ));
    }

    #[test]
    fn decode_rejects_unknown_type() {
        let mut buf = 2u32.to_be_bytes().to_vec();
        buf.push(0x7f);
        buf.push(b'x');
        assert!(matches!(
            RelayFrame::decode(&buf),
            Err(ProtoError::UnknownFrameType(0x7f))
        ));
    }
}
