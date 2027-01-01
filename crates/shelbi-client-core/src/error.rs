//! The client error type.

use thiserror::Error;

/// Errors from discovering, spawning, or talking to a session.
///
/// This enum is a skeleton: variants are added as the Phase 1 subtasks fill in
/// discovery, spawn, connect, and the reader. The [`Protocol`](ClientError::Protocol)
/// and [`Io`](ClientError::Io) variants exist now because every later variant
/// builds on them.
#[derive(Debug, Error)]
pub enum ClientError {
    /// An error framing or parsing a protocol message.
    #[error("protocol error: {0}")]
    Protocol(#[from] shelbi_proto::ProtoError),

    /// An underlying I/O error (socket, spawn, directory scan).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// The peer closed the connection before sending an expected frame.
    #[error("connection closed before a reply was received")]
    UnexpectedEof,

    /// The session accepted the connection but did not send its hello within the
    /// handshake deadline — a wedged session, or one from an older build whose
    /// handshake this client can't complete. The connect surfaces this (bounded)
    /// instead of blocking forever on the hello read
    /// (`rt-review-screen-hangs-on-connecting`).
    #[error("session accepted the connection but did not answer within the handshake timeout")]
    HandshakeTimeout,

    /// The session took a request and never answered it. The connection is done
    /// for: a late answer would be taken for the next one's.
    #[error("the session did not answer within {}s", .0.as_secs())]
    NoReply(std::time::Duration),

    /// The daemon and client speak incompatible control protocols; relaunch.
    #[error("hub daemon control protocol {daemon} != client {client}; run `shelbi daemon restart`")]
    ControlProtocolMismatch { daemon: u32, client: u32 },

    /// A mutation the daemon ran (or refused) returned this failure. Carries the
    /// daemon's typed [`MutationError`](shelbi_proto::control::MutationError) so
    /// the caller can render it exactly and set the right exit code.
    #[error("{0}")]
    Mutation(shelbi_proto::control::MutationError),

    /// A request needs an additive capability the session did not announce, and
    /// there is no frozen-core fallback (e.g. `info`). A caller that can degrade
    /// should check [`Connection::supports`](crate::connect::Connection::supports)
    /// first; this is the error when it cannot.
    #[error("session does not support the `{0}` capability")]
    Unsupported(&'static str),

    /// The reader thread ended, so the connection can no longer deliver replies.
    #[error("the session connection reader has stopped")]
    ReaderGone,

    /// Spawning a session failed.
    #[error("spawning session: {0}")]
    Spawn(String),

    /// The relay refused or could not complete a channel operation (e.g. opening
    /// a stream to a session that does not exist). Carries the relay's reason.
    #[error("relay: {0}")]
    Relay(String),

    /// The relay channel went silent past the keepalive deadline: the remote is
    /// **unreachable**, not necessarily dead. The caller starts a fresh relay
    /// and reconnects by sequence number.
    #[error("relay channel is unreachable (no keepalive within the deadline)")]
    RelayUnreachable,

    /// The relay is older than relay protocol v2 and has no services (`query`,
    /// `control`, `changes`). Its hello said `version`; the client sent it
    /// nothing it would choke on.
    #[error("the remote relay speaks protocol {version}, which has no services; update Shelbi there")]
    RelayServicesUnsupported { version: u16 },

    /// The relay is older than relay protocol v3 and can't open split panes
    /// (the `pane` service, or the `session` service's pane target). Its
    /// hello said `version`; the client asked it nothing.
    #[error("the remote relay speaks protocol {version}, which can't open panes; update Shelbi there")]
    RelayPanesUnsupported { version: u16 },

    /// The relay is older than [`shelbi_proto::RELAY_SIMULATORS_VERSION`], so
    /// it has no `simulator` service: its hello said `version`; the client
    /// asked it nothing.
    #[error("the remote relay speaks protocol {version}, which can't show simulators; update Shelbi there")]
    RelaySimulatorsUnsupported { version: u16 },

    /// The two machines didn't agree on the feature this needs, so the far one
    /// wasn't asked. Carries the sentence for the user, which names the
    /// machine and the side to update.
    #[error("{0}")]
    NotAgreed(String),
}
