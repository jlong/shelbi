//! Client side of the **mutation control protocol** ([`shelbi_proto::control`]).
//!
//! A [`ControlClient`] connects to the daemon's control socket, performs the
//! hello handshake, and either runs one mutation ([`ControlClient::mutate`],
//! driving a line callback and blocking until the daemon reports done/failed)
//! or subscribes to change notifications ([`ControlClient::subscribe`], a
//! blocking iterator of [`ChangeNote`]).
//!
//! Like the rest of this crate it is runtime-agnostic — a blocking Unix-socket
//! client, no tokio. Discovering the socket path and starting the daemon on
//! demand belong to the caller (they live in `shelbi-state`, which this crate
//! does not depend on); [`ControlClient::connect`] takes a ready path.

use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use shelbi_proto::control::{
    self, AppRequest, AttachedClient, ChangeNote, ClientInfo, ClientMsg, DetachSelector, ExpectedState,
    MutationRequest, ReviewSessionRequest, SaveConfigRequest, ServerMsg, StateWriteRequest, Step, Stream as OutStream,
    WorkspaceSessionRequest, CONTROL_PROTOCOL_VERSION,
};

use crate::error::ClientError;

/// A push a subscribed connection receives from the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// Another client changed an issue.
    Changed(ChangeNote),
    /// The daemon asked this client to re-exec (a TUI), or to hold its
    /// commands and re-verify the daemon once it is back (the desktop app,
    /// which prompts for relaunch only when it must). `reason` is
    /// operator-facing.
    Reexec { reason: String },
    /// The daemon asked this client to detach — stop rendering and drop its
    /// connections, leaving every session and agent running. `reason` is the
    /// one-line message to print on exit (`shelbi detach` / "Detach Other
    /// Clients").
    Detach { reason: String },
}

/// What a finished mutation reports ([`ControlClient::mutate_done`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MutationDone {
    /// The issue's `(status, revision)` right after the change, when known.
    pub state: Option<ExpectedState>,
    /// The issue the mutation acted on; for an add, the id it created.
    pub id: Option<String>,
}

/// A connection to the daemon's mutation control socket, past the hello
/// handshake.
pub struct ControlClient {
    write: Box<dyn Write + Send>,
    read: FrameReader<BufReader<Box<dyn Read + Send>>>,
    /// The daemon version from its hello, for diagnostics.
    pub daemon_version: String,
}

impl ControlClient {
    /// Connect to the control socket at `path`, send the client hello, and read
    /// the daemon's hello. Errors on a control-protocol mismatch.
    pub fn connect(path: &Path, client_version: &str) -> Result<Self, ClientError> {
        let stream = crate::transport::connect_local(path)?;
        let read_half = stream.try_clone()?;
        let (client, protocol) = Self::hello(Box::new(read_half), Box::new(stream), client_version)?;
        if protocol != CONTROL_PROTOCOL_VERSION {
            return Err(ClientError::ControlProtocolMismatch {
                daemon: protocol,
                client: CONTROL_PROTOCOL_VERSION,
            });
        }
        Ok(client)
    }

    /// [`connect`](Self::connect) to another machine's daemon, over a relay's
    /// `control` stream given as its two halves. Sends the hello and reads the
    /// daemon's.
    ///
    /// Its protocol number isn't compared: the two machines may run different
    /// releases, and they agreed on what each can be asked before the window
    /// opened (`shelbi_remote_api::window`).
    pub fn over(
        read: Box<dyn Read + Send>,
        write: Box<dyn Write + Send>,
        client_version: &str,
    ) -> Result<Self, ClientError> {
        Self::hello(read, write, client_version).map(|(client, _protocol)| client)
    }

    /// Exchange hellos; the daemon's protocol number with the client.
    fn hello(
        read: Box<dyn Read + Send>,
        mut write: Box<dyn Write + Send>,
        client_version: &str,
    ) -> Result<(Self, u32), ClientError> {
        let mut read = FrameReader::new(BufReader::new(read));

        write.write_all(&control::encode(&ClientMsg::Hello {
            protocol: CONTROL_PROTOCOL_VERSION,
            client_version: client_version.to_string(),
        })?)?;
        write.flush()?;

        let hello: ServerMsg = read.next()?.ok_or(ClientError::UnexpectedEof)?;
        let ServerMsg::Hello { protocol, daemon_version } = hello else {
            return Err(ClientError::UnexpectedEof);
        };
        let client = Self {
            write,
            read,
            daemon_version,
        };
        Ok((client, protocol))
    }

    /// Run one mutation. `on_line` is called for each streamed output line (the
    /// daemon reproduces the in-process stdout/stderr). Blocks until the daemon
    /// reports [`ServerMsg::Done`] (returns `Ok` with the issue's post-change
    /// `(status, revision)`, when the daemon sent one) or [`ServerMsg::Failed`]
    /// (returns [`ClientError::Mutation`]). Change notifications that arrive on
    /// this connection are ignored.
    pub fn mutate(
        &mut self,
        req: &MutationRequest,
        on_line: &mut dyn FnMut(OutStream, &str),
    ) -> Result<Option<ExpectedState>, ClientError> {
        self.mutate_done(req, on_line).map(|done| done.state)
    }

    /// [`Self::mutate`], answering with everything [`ServerMsg::Done`] carries:
    /// the post-change state and the issue it acted on (for an add, the id the
    /// daemon created).
    pub fn mutate_done(
        &mut self,
        req: &MutationRequest,
        on_line: &mut dyn FnMut(OutStream, &str),
    ) -> Result<MutationDone, ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::Mutate(req.clone()))?)?;
        self.write.flush()?;

        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Line {
                    request_id,
                    stream,
                    text,
                } if request_id == req.request_id => on_line(stream, &text),
                ServerMsg::Done { request_id, state, id } if request_id == req.request_id => {
                    return Ok(MutationDone { state, id })
                }
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                // Lines/terminals for another request, or a broadcast Changed:
                // not ours — ignore and keep reading.
                _ => {}
            }
        }
    }

    /// Quit a project (Phase 4f): the daemon ends its sessions, cancels its
    /// in-flight jobs through the quit barrier, and marks it closed. Blocks
    /// until the daemon reports done.
    pub fn quit_project(&mut self, project: &str) -> Result<(), ClientError> {
        self.quit_project_with_progress(project, &mut |_| {})
    }

    /// [`quit_project`](Self::quit_project), handing each step the daemon
    /// reports ([`ServerMsg::Progress`]) to `on_step` as it arrives. A daemon of
    /// another version reports none.
    pub fn quit_project_with_progress(
        &mut self,
        project: &str,
        on_step: &mut dyn FnMut(&Step),
    ) -> Result<(), ClientError> {
        self.lifecycle(
            ClientMsg::QuitProject {
                request_id: 1,
                project: project.to_string(),
            },
            on_step,
        )
    }

    /// Quit Shelbi (Phase 4f): the daemon closes every project, ends all
    /// sessions, acknowledges, and then stops. Blocks until the acknowledgement;
    /// the daemon may close the connection as it stops, which counts as done.
    pub fn quit_shelbi(&mut self) -> Result<(), ClientError> {
        self.quit_shelbi_with_progress(&mut |_| {})
    }

    /// [`quit_shelbi`](Self::quit_shelbi), handing each step the daemon reports
    /// to `on_step` as it arrives.
    pub fn quit_shelbi_with_progress(
        &mut self,
        on_step: &mut dyn FnMut(&Step),
    ) -> Result<(), ClientError> {
        self.lifecycle(ClientMsg::QuitShelbi { request_id: 1 }, on_step)
    }

    /// Ask the daemon to tell every subscribed client to re-exec (the reload
    /// signal). Blocks until the daemon acknowledges.
    pub fn reload_clients(&mut self) -> Result<(), ClientError> {
        self.lifecycle(ClientMsg::ReloadClients { request_id: 1 }, &mut |_| {})
    }

    /// Send a lifecycle request (quit/reload) and wait for its `Done`/`Failed`.
    /// A clean EOF before either — the daemon stopping as part of the action —
    /// is treated as success, so `quit_shelbi` doesn't error on the race between
    /// the ack and the shutdown.
    fn lifecycle(
        &mut self,
        msg: ClientMsg,
        on_step: &mut dyn FnMut(&Step),
    ) -> Result<(), ClientError> {
        let request_id = match &msg {
            ClientMsg::QuitProject { request_id, .. }
            | ClientMsg::QuitShelbi { request_id }
            | ClientMsg::ReloadClients { request_id } => *request_id,
            _ => 0,
        };
        self.write.write_all(&control::encode(&msg)?)?;
        self.write.flush()?;
        loop {
            match self.read.next() {
                Ok(Some(ServerMsg::Done { request_id: id, .. })) if id == request_id => {
                    return Ok(())
                }
                Ok(Some(ServerMsg::Failed { request_id: id, error })) if id == request_id => {
                    return Err(ClientError::Mutation(error))
                }
                Ok(Some(ServerMsg::Progress { request_id: id, step })) if id == request_id => {
                    on_step(&step)
                }
                // A frame for something else (a stray broadcast) — keep reading.
                Ok(Some(_)) => {}
                // The daemon closed as it stopped: the action took effect.
                Ok(None) | Err(ClientError::UnexpectedEof) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }

    /// Ask the daemon to start or stop a review slot's editor/diff/server
    /// sessions (`rt-tui-review`). Blocks until the daemon reports
    /// [`ServerMsg::Done`] (`Ok`) or [`ServerMsg::Failed`]
    /// ([`ClientError::Mutation`]), draining any streamed lines through
    /// `on_line`. The daemon owns the sessions' lifetime, so a `Close` that
    /// returns `Ok` guarantees the editor/diff/server are gone and the port is
    /// free.
    pub fn review_session(
        &mut self,
        req: &ReviewSessionRequest,
        on_line: &mut dyn FnMut(OutStream, &str),
    ) -> Result<(), ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::ReviewSession(req.clone()))?)?;
        self.write.flush()?;

        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Line {
                    request_id,
                    stream,
                    text,
                } if request_id == req.request_id => on_line(stream, &text),
                ServerMsg::Done { request_id, .. } if request_id == req.request_id => return Ok(()),
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                _ => {}
            }
        }
    }

    /// Ask the daemon to start/stop a dev workspace's editor/diff content
    /// sessions (the workspace-sidebar task) — the dev-workspace twin of
    /// [`review_session`](Self::review_session). Blocks until the daemon replies
    /// [`ServerMsg::Done`] (`Ok`) or [`ServerMsg::Failed`], draining streamed
    /// lines through `on_line`.
    pub fn workspace_session(
        &mut self,
        req: &WorkspaceSessionRequest,
        on_line: &mut dyn FnMut(OutStream, &str),
    ) -> Result<(), ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::WorkspaceSession(req.clone()))?)?;
        self.write.flush()?;

        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Line {
                    request_id,
                    stream,
                    text,
                } if request_id == req.request_id => on_line(stream, &text),
                ServerMsg::Done { request_id, .. } if request_id == req.request_id => return Ok(()),
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                _ => {}
            }
        }
    }

    /// Ask the daemon to make one write to a project's state files (protocol
    /// v7): it is the single writer and announces the change to the other
    /// subscribers. Blocks until the daemon replies [`ServerMsg::Done`] (`Ok`)
    /// or [`ServerMsg::Failed`] ([`ClientError::Mutation`]).
    pub fn write_state(&mut self, req: &StateWriteRequest) -> Result<(), ClientError> {
        self.write_state_with_progress(req, &mut |_| {})
    }

    /// [`write_state`](Self::write_state), handing each [`ServerMsg::Line`]
    /// the daemon sends for the request to `progress` before the reply (a
    /// [`StateWrite::SwitchOrchestrator`]'s phases).
    ///
    /// [`StateWrite::SwitchOrchestrator`]: shelbi_proto::control::StateWrite::SwitchOrchestrator
    pub fn write_state_with_progress(
        &mut self,
        req: &StateWriteRequest,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::WriteState(req.clone()))?)?;
        self.write.flush()?;

        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Line { request_id, text, .. } if request_id == req.request_id => progress(&text),
                ServerMsg::Done { request_id, .. } if request_id == req.request_id => return Ok(()),
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                _ => {}
            }
        }
    }

    /// Write a config save the client planned (protocol v8). Blocks until the
    /// daemon reports [`ServerMsg::Done`] (`Ok`) or [`ServerMsg::Failed`]
    /// ([`ClientError::Mutation`]; a changed file is
    /// `MutationError::ConfigChanged`).
    pub fn save_config(&mut self, req: &SaveConfigRequest) -> Result<(), ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::SaveConfig(req.clone()))?)?;
        self.write.flush()?;
        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Done { request_id, .. } if request_id == req.request_id => return Ok(()),
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                _ => {}
            }
        }
    }

    /// Run one of the app's requests where the project lives (protocol v8)
    /// and return the daemon's [`ServerMsg::Reply`] body. Blocks.
    pub fn app_request(&mut self, req: &AppRequest) -> Result<serde_json::Value, ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::AppRequest(req.clone()))?)?;
        self.write.flush()?;
        loop {
            let msg: ServerMsg = self.read.next()?.ok_or(ClientError::UnexpectedEof)?;
            match msg {
                ServerMsg::Reply { request_id, body } if request_id == req.request_id => return Ok(body),
                ServerMsg::Failed { request_id, error } if request_id == req.request_id => {
                    return Err(ClientError::Mutation(error))
                }
                _ => {}
            }
        }
    }

    /// Subscribe this connection to change / re-exec / detach notifications and
    /// return a blocking iterator of [`Notice`]s, without registering as a
    /// listable attached client (an internal watcher). The iterator ends when the
    /// daemon closes the connection.
    pub fn subscribe(self) -> Result<Subscription, ClientError> {
        self.subscribe_inner(None)
    }

    /// Subscribe and register this connection as an **attached UI client**
    /// ([`ClientInfo`]), so `shelbi detach` can list and detach it. Otherwise
    /// identical to [`subscribe`](Self::subscribe).
    pub fn subscribe_as(self, info: ClientInfo) -> Result<Subscription, ClientError> {
        self.subscribe_inner(Some(info))
    }

    fn subscribe_inner(mut self, info: Option<ClientInfo>) -> Result<Subscription, ClientError> {
        self.write
            .write_all(&control::encode(&ClientMsg::Subscribe { info })?)?;
        self.write.flush()?;
        Ok(Subscription {
            read: self.read,
            _write: self.write,
        })
    }

    /// List the attached UI clients (`shelbi detach --list`). Blocks until the
    /// daemon's [`ServerMsg::ClientList`] reply.
    pub fn list_clients(&mut self) -> Result<Vec<AttachedClient>, ClientError> {
        let request_id = 1;
        self.write
            .write_all(&control::encode(&ClientMsg::ListClients { request_id })?)?;
        self.write.flush()?;
        loop {
            match self.read.next()? {
                Some(ServerMsg::ClientList { request_id: id, clients }) if id == request_id => {
                    return Ok(clients)
                }
                Some(_) => {} // stray broadcast — keep reading
                None => return Err(ClientError::UnexpectedEof),
            }
        }
    }

    /// Detach the attached clients matching `selector`, carrying the one-line
    /// `reason` each detached client prints on exit. Blocks until the daemon's
    /// [`ServerMsg::Detached`] reply and returns how many clients were detached.
    pub fn detach_clients(
        &mut self,
        selector: DetachSelector,
        reason: &str,
    ) -> Result<u32, ClientError> {
        let request_id = 1;
        self.write.write_all(&control::encode(&ClientMsg::DetachClients {
            request_id,
            selector,
            reason: reason.to_string(),
        })?)?;
        self.write.flush()?;
        loop {
            match self.read.next()? {
                Some(ServerMsg::Detached { request_id: id, count }) if id == request_id => {
                    return Ok(count)
                }
                Some(_) => {}
                None => return Err(ClientError::UnexpectedEof),
            }
        }
    }

    /// Whether the daemon this client connected to runs a different version than
    /// `client_version` — i.e. this client is out of date and should re-exec /
    /// relaunch rather than send mutations.
    pub fn is_out_of_date(&self, client_version: &str) -> bool {
        self.daemon_version != client_version
    }
}

/// A blocking stream of [`Notice`]s from a subscribed connection.
pub struct Subscription {
    read: FrameReader<BufReader<Box<dyn Read + Send>>>,
    /// The write half, held so the connection stays open: over a relay
    /// stream, dropping it closes the stream.
    _write: Box<dyn Write + Send>,
}

impl Subscription {
    /// Block for the next notification (a change or a re-exec push). `Ok(None)`
    /// when the daemon closed the connection.
    pub fn recv(&mut self) -> Result<Option<Notice>, ClientError> {
        loop {
            match self.read.next()? {
                Some(ServerMsg::Changed(note)) => return Ok(Some(Notice::Changed(note))),
                Some(ServerMsg::Reexec { reason }) => return Ok(Some(Notice::Reexec { reason })),
                Some(ServerMsg::Detach { reason }) => return Ok(Some(Notice::Detach { reason })),
                Some(_) => continue, // ignore mutation-stream traffic
                None => return Ok(None),
            }
        }
    }
}

/// How long [`retry_through_drain`] waits between attempts.
const DRAIN_RETRY_PAUSE: Duration = Duration::from_millis(200);

/// Send one request, riding out a daemon that is shutting down: while `refused`
/// says the answer was the daemon's "shutting down, nothing ran" refusal
/// ([`MutationError::ShuttingDown`](shelbi_proto::control::MutationError::ShuttingDown)),
/// connect and send again, for up to `window` from the first refusal.
///
/// Only that refusal resends the request, because it alone promises the request
/// didn't run. Any other answer, including losing the connection partway, is
/// the caller's result. A failed *connect* is retried only after a refusal: the
/// daemon that refused is on its way out and the next one may not be up yet.
pub fn retry_through_drain<C, T, E>(
    window: Duration,
    mut connect: impl FnMut() -> Result<C, E>,
    mut send: impl FnMut(&mut C) -> Result<T, E>,
    mut refused: impl FnMut(&E) -> bool,
) -> Result<T, E> {
    let mut deadline: Option<Instant> = None;
    loop {
        let error = match connect() {
            Ok(mut client) => match send(&mut client) {
                Err(e) if refused(&e) => {
                    deadline.get_or_insert_with(|| Instant::now() + window);
                    e
                }
                answer => return answer,
            },
            Err(e) if deadline.is_some() => e,
            Err(e) => return Err(e),
        };
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(error);
        }
        std::thread::sleep(DRAIN_RETRY_PAUSE);
    }
}

/// This host's name, for a [`ClientInfo::host`] / a detach reason. Best-effort:
/// falls back to `"localhost"` if the lookup fails. Trimmed of a trailing dot
/// and kept whole (not split on `.`), so a fully-qualified name is preserved.
pub fn hostname() -> String {
    let Some(name) = shelbi_core::platform::hostname() else {
        return "localhost".to_string();
    };
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() {
        "localhost".to_string()
    } else {
        name.to_string()
    }
}

/// A fresh, opaque, short client id for a [`ClientInfo::client_id`], stable for
/// the caller's process lifetime (generate it once and reuse it across
/// reconnects). Short enough to type for `shelbi detach <client-id>`; derived
/// from the pid and a high-resolution timestamp, so two concurrently attached
/// clients never collide.
pub fn fresh_client_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // Mix the pid in so two clients that start in the same nanosecond on one host
    // still differ, then fold to 32 bits of base-36 (≤7 chars, lowercase+digits).
    let mix = (nanos as u64) ^ ((std::process::id() as u64) << 40);
    let mut n = (mix as u32) as u64;
    if n == 0 {
        n = 1;
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_else(|_| "client".to_string())
}

/// Reads length-prefixed control frames off a blocking reader, buffering partial
/// reads so a frame split across syscalls reassembles.
struct FrameReader<R: Read> {
    inner: R,
    buf: Vec<u8>,
    /// Offset of the first undecoded byte in `buf`.
    start: usize,
}

impl<R: Read> FrameReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(4096),
            start: 0,
        }
    }

    /// Decode the next message, reading more bytes as needed. `Ok(None)` on a
    /// clean EOF at a frame boundary.
    ///
    /// A message of a kind this build doesn't know, from a newer daemon, is
    /// passed over ([`control::decode_server`]).
    fn next(&mut self) -> Result<Option<ServerMsg>, ClientError> {
        loop {
            match control::decode_server(&self.buf[self.start..]) {
                Ok((msg, consumed)) => {
                    self.start += consumed;
                    // Compact occasionally so `buf` doesn't grow unbounded.
                    if self.start > 1 << 16 {
                        self.buf.drain(..self.start);
                        self.start = 0;
                    }
                    if msg.is_some() {
                        return Ok(msg);
                    }
                }
                Err(shelbi_proto::ProtoError::Incomplete { .. }) => {
                    let mut chunk = [0u8; 4096];
                    let n = self.inner.read(&mut chunk)?;
                    if n == 0 {
                        // EOF: clean only if nothing is buffered mid-frame.
                        return if self.start == self.buf.len() {
                            Ok(None)
                        } else {
                            Err(ClientError::UnexpectedEof)
                        };
                    }
                    self.buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) => return Err(ClientError::Protocol(e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const WINDOW: Duration = Duration::from_secs(30);

    #[derive(Debug, PartialEq)]
    enum Failure {
        Refused,
        Connect,
        Other,
    }

    fn is_refusal(e: &Failure) -> bool {
        *e == Failure::Refused
    }

    #[test]
    fn a_refused_request_is_sent_again_until_the_next_daemon_answers() {
        let sends = Cell::new(0);
        let out = retry_through_drain(
            WINDOW,
            || Ok(()),
            |_| {
                sends.set(sends.get() + 1);
                if sends.get() < 3 {
                    Err(Failure::Refused)
                } else {
                    Ok("landed")
                }
            },
            is_refusal,
        );
        assert_eq!(out, Ok("landed"));
        assert_eq!(sends.get(), 3);
    }

    #[test]
    fn any_other_failure_is_final_so_a_request_that_may_have_run_is_never_resent() {
        let sends = Cell::new(0);
        let out: Result<(), _> = retry_through_drain(
            WINDOW,
            || Ok(()),
            |_| {
                sends.set(sends.get() + 1);
                Err(Failure::Other)
            },
            is_refusal,
        );
        assert_eq!(out, Err(Failure::Other));
        assert_eq!(sends.get(), 1);
    }

    #[test]
    fn a_failed_connect_is_final_until_a_daemon_has_refused() {
        let connects = Cell::new(0);
        let out: Result<(), _> = retry_through_drain(
            WINDOW,
            || {
                connects.set(connects.get() + 1);
                Err::<(), _>(Failure::Connect)
            },
            |_| Ok(()),
            is_refusal,
        );
        assert_eq!(out, Err(Failure::Connect));
        assert_eq!(connects.get(), 1);
    }

    #[test]
    fn a_failed_connect_after_a_refusal_waits_for_the_next_daemon() {
        let connects = Cell::new(0);
        let out = retry_through_drain(
            WINDOW,
            || {
                connects.set(connects.get() + 1);
                match connects.get() {
                    2 => Err(Failure::Connect),
                    n => Ok(n),
                }
            },
            |n: &mut i32| if *n == 1 { Err(Failure::Refused) } else { Ok(*n) },
            is_refusal,
        );
        assert_eq!(out, Ok(3));
    }

    #[test]
    fn a_daemon_that_keeps_refusing_is_given_up_on_after_the_window() {
        let out: Result<(), _> = retry_through_drain(
            Duration::from_millis(1),
            || Ok(()),
            |_| Err(Failure::Refused),
            is_refusal,
        );
        assert_eq!(out, Err(Failure::Refused));
    }
}
