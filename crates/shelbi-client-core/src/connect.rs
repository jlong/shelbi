//! Connect to a session and issue blocking requests.
//!
//! [`Connection::open`] opens the session's socket, exchanges [`Hello`] frames
//! (the client reports its protocol version, colors, and the additive
//! capabilities it understands; the session replies announcing the capabilities
//! it offers), spawns the background [`reader`](crate::reader), and returns the
//! connection together with the [`SessionEvent`] stream.
//!
//! The returned [`Connection`] exposes a **blocking** request API:
//! [`attach`](Connection::attach), [`detach`](Connection::detach),
//! [`input`](Connection::input), [`paste`](Connection::paste),
//! [`resize`](Connection::resize), [`snapshot`](Connection::snapshot),
//! [`info`](Connection::info), [`cwd`](Connection::cwd),
//! [`set_meta`](Connection::set_meta), and [`kill`](Connection::kill). Output
//! and pushed events do **not** come back through these methods; they are
//! delivered by the reader over the event channel, because they are a
//! continuous stream rather than a reply.
//!
//! The client records which capabilities the session announced
//! ([`Connection::supports`]) and uses an additive one only when it is present,
//! falling back to the frozen core otherwise: [`paste`](Connection::paste) sends
//! raw [`Input`](shelbi_proto::Input) when `paste` was not announced, and
//! [`detach`](Connection::detach) is a no-op the caller handles by just dropping
//! the connection, and [`cwd`](Connection::cwd) answers `None` so the caller
//! uses the spawn directory instead.

use std::io::{Read, Write};
#[cfg(feature = "local")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(feature = "local")]
use shelbi_core::platform::ipc::UnixStream;

use shelbi_proto::{
    capability, ClientColors, ClipboardOp, ClipboardReply, ClipboardRequest, Cwd, CwdData, ExtFrame, Frame, Hello, Info, Input, Kill, Resize,
    SetMeta, SizeClaim, Snapshot, SnapshotData, PROTOCOL_VERSION,
};

use crate::colors::Shown;
use crate::error::ClientError;
use crate::reader::{self, Reply, SessionEvent, SharedWrite};
#[cfg(feature = "local")]
use crate::transport::LocalTransport;
use crate::transport::Transport;

/// The receiving end of the session's output/event stream.
///
/// A plain wrapper over a channel receiver so the reader's transport stays
/// private; the caller blocks on [`recv`](SessionEvents::recv) or polls with
/// [`try_recv`](SessionEvents::try_recv).
pub struct SessionEvents {
    rx: Receiver<SessionEvent>,
}

impl SessionEvents {
    /// Block for the next event. `Err` once the reader has stopped (the child
    /// exited or the connection dropped).
    pub fn recv(&self) -> Result<SessionEvent, ClientError> {
        self.rx.recv().map_err(|_| ClientError::ReaderGone)
    }

    /// Non-blocking poll for the next event.
    pub fn try_recv(&self) -> Option<SessionEvent> {
        self.rx.try_recv().ok()
    }

    /// The underlying receiver, for callers that want to `select`/iterate it.
    pub fn into_inner(self) -> Receiver<SessionEvent> {
        self.rx
    }
}

/// How long [`Connection::open`] waits for the session's hello before giving up.
/// A session that accepts the connection but never completes the handshake (a
/// wedged session, or one from an older build this client can't speak to) would
/// otherwise block the connect — and the caller's "Connecting…" view — forever
/// (`rt-review-screen-hangs-on-connecting`). Generous enough to never trip a
/// healthy local session.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a session may take to answer one request (a snapshot, its size).
/// It answers from memory, so this only runs out on a stuck one.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// A live connection to one session, past the hello handshake.
pub struct Connection {
    /// The write half, shared with the reader thread (which writes keepalive
    /// pongs). A whole frame is written under this lock, so writes never
    /// interleave mid-frame — the client-side half of input arbitration. Boxed
    /// so a local socket and a relay stream are the same type.
    write: SharedWrite,
    /// Serializes request/reply round-trips and owns the reply receiver, so only
    /// one in-flight request waits on a reply at a time.
    /// `None` once one went unanswered: what comes next would be its answer.
    replies: Mutex<Option<Receiver<Reply>>>,
    /// [`REPLY_TIMEOUT`], shorter in tests.
    reply_timeout: Duration,
    /// Capabilities the session announced in its hello.
    announced: Vec<String>,
    /// The frozen-core protocol version the session speaks (detected, not
    /// enforced: an old session is always usable, per the compatibility policy).
    session_protocol_version: u16,
    /// While attached to a session that takes color reports: what keeps it
    /// told ([`crate::colors`]).
    shown: Mutex<Option<Arc<Shown>>>,
    /// Closes the channel on [`Drop`](Connection::drop) so the reader thread
    /// stops. `Option` only so `Drop` can take the `FnOnce` out to call it.
    shutdown: Option<crate::transport::ShutdownHandle>,
    /// The reader thread. `Option` so `Drop` can `join` it after the channel is
    /// shut down; keeping the handle lets a dropped `Connection` leave no thread
    /// behind rather than detach it.
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Connection {
    /// Wind the connection down so it leaks nothing. Dropping the struct alone
    /// would not: the reader thread holds a clone of the shared write half, so
    /// the write half's teardown can't run while the reader lives, and the reader
    /// stays parked on a `read` of a channel still held open — one abandoned
    /// throwaway connect (a liveness probe, a `snapshot`/`info`/`title` poll) then
    /// leaves the reader thread and the session's per-connection handler and
    /// descriptors held forever
    /// (`rt-find-the-5s-connection-to-the-review-session`). Firing the shutdown
    /// handle closes the channel (the reader's `read` returns EOF and it exits,
    /// and the session sees the close and winds its handler down); joining the
    /// reader then guarantees the thread is gone before this returns.
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Connection {
    /// Open a connection to the session at `sock`, perform the hello handshake
    /// reporting `colors` and the additive `capabilities` this client
    /// understands, and start the reader. Returns the connection and the event
    /// stream.
    #[cfg(feature = "local")]
    pub fn open(
        sock: &Path,
        colors: Option<ClientColors>,
        capabilities: &[&str],
    ) -> Result<(Self, SessionEvents), ClientError> {
        Self::open_with_timeout(sock, colors, capabilities, HANDSHAKE_TIMEOUT)
    }

    /// Like [`open`](Connection::open) but with an explicit hello-handshake
    /// timeout. Exposed mainly so a caller (or a test) can bound the connect
    /// more tightly than the default [`HANDSHAKE_TIMEOUT`]; `open` is the normal
    /// entry point.
    #[cfg(feature = "local")]
    pub fn open_with_timeout(
        sock: &Path,
        colors: Option<ClientColors>,
        capabilities: &[&str],
        handshake_timeout: Duration,
    ) -> Result<(Self, SessionEvents), ClientError> {
        let stream = crate::transport::connect_local(sock)?;
        Self::connect_with_timeout(
            Box::new(LocalTransport(stream)),
            colors,
            capabilities,
            Some(handshake_timeout),
        )
    }

    /// Like [`open`](Connection::open) but over an already-connected Unix
    /// socket (used by tests). Equivalent to [`connect`](Connection::connect)
    /// over a [`LocalTransport`].
    #[cfg(feature = "local")]
    pub fn handshake(
        stream: UnixStream,
        colors: Option<ClientColors>,
        capabilities: &[&str],
    ) -> Result<(Self, SessionEvents), ClientError> {
        Self::connect(Box::new(LocalTransport(stream)), colors, capabilities)
    }

    /// Like [`handshake`](Connection::handshake) but with an explicit
    /// hello-handshake timeout (used by tests that connect a raw socket pair).
    #[cfg(feature = "local")]
    pub fn handshake_with_timeout(
        stream: UnixStream,
        colors: Option<ClientColors>,
        capabilities: &[&str],
        handshake_timeout: Option<Duration>,
    ) -> Result<(Self, SessionEvents), ClientError> {
        Self::connect_with_timeout(
            Box::new(LocalTransport(stream)),
            colors,
            capabilities,
            handshake_timeout,
        )
    }

    /// Open a connection over any [`Transport`] — a local socket or one logical
    /// stream of a [`RelayChannel`](crate::relay::RelayChannel). Exchanges the
    /// [`Hello`] frames, starts the reader, and returns the connection and event
    /// stream. This is the single code path both local and remote connections
    /// share.
    pub fn connect(
        transport: Box<dyn Transport>,
        colors: Option<ClientColors>,
        capabilities: &[&str],
    ) -> Result<(Self, SessionEvents), ClientError> {
        Self::connect_with_timeout(transport, colors, capabilities, Some(HANDSHAKE_TIMEOUT))
    }

    /// The shared connect path, with the hello-handshake read bounded by
    /// `handshake_timeout` (`None` leaves it unbounded — used only by callers
    /// that have their own bound). A session that accepts the connection but
    /// never answers the hello surfaces [`ClientError::HandshakeTimeout`] after
    /// the deadline instead of blocking forever
    /// (`rt-review-screen-hangs-on-connecting`).
    pub fn connect_with_timeout(
        transport: Box<dyn Transport>,
        colors: Option<ClientColors>,
        capabilities: &[&str],
        handshake_timeout: Option<Duration>,
    ) -> Result<(Self, SessionEvents), ClientError> {
        let (mut read_half, mut write_half, shutdown) = transport.split()?;

        // Send our hello.
        let hello = Frame::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            colors,
            capabilities: capabilities.iter().map(|s| s.to_string()).collect(),
        })
        .encode()?;
        write_half.write_all(&hello)?;
        write_half.flush()?;

        // Bound the hello read so a channel that accepts the connection but never
        // answers can't wedge the connect forever (the "Connecting…" hang). The
        // timeout is cleared below before the reader thread starts: steady-state
        // output reads must block until output arrives.
        if let Some(t) = handshake_timeout {
            read_half.set_read_timeout(Some(t)).map_err(ClientError::Io)?;
        }
        // Read the session's hello off the read half (frame by frame off a small
        // local buffer; any output the session sends before we attach cannot
        // arrive yet because we have not attached, so the first frame is the
        // hello).
        let hello_result = read_session_hello(&mut read_half);
        // Always clear the handshake timeout before the reader takes the half,
        // even on error (the half is dropped on the error path anyway).
        let _ = read_half.set_read_timeout(None);
        let (announced, session_protocol_version) = hello_result?;

        let write: SharedWrite = Arc::new(Mutex::new(write_half));
        let (event_tx, event_rx) = channel::<SessionEvent>();
        let (reply_tx, reply_rx) = channel::<Reply>();
        let reader = reader::spawn(read_half, write.clone(), event_tx, reply_tx);

        let conn = Connection {
            write,
            replies: Mutex::new(Some(reply_rx)),
            reply_timeout: REPLY_TIMEOUT,
            announced,
            session_protocol_version,
            shown: Mutex::new(None),
            shutdown: Some(shutdown),
            reader: Some(reader),
        };
        Ok((conn, SessionEvents { rx: event_rx }))
    }

    /// The additive capabilities the session announced in its hello.
    pub fn capabilities(&self) -> &[String] {
        &self.announced
    }

    /// The frozen-core protocol version the session speaks.
    pub fn session_protocol_version(&self) -> u16 {
        self.session_protocol_version
    }

    /// Whether the session announced the additive capability `name`.
    pub fn supports(&self, name: &str) -> bool {
        self.announced.iter().any(|c| c == name)
    }

    /// Write a complete frame to the session under the write lock (whole-frame,
    /// never interleaved with another writer).
    fn send(&self, bytes: &[u8]) -> Result<(), ClientError> {
        let mut w = self.write.lock().map_err(|_| ClientError::ReaderGone)?;
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// Send a request and wait for its reply ([`REPLY_TIMEOUT`]), serialized against other requests.
    fn request(&self, bytes: &[u8]) -> Result<Reply, ClientError> {
        self.request_within(bytes, self.reply_timeout)
    }

    /// [`request`](Self::request), waiting `timeout`.
    fn request_within(&self, bytes: &[u8], timeout: Duration) -> Result<Reply, ClientError> {
        let mut replies = self.replies.lock().map_err(|_| ClientError::ReaderGone)?;
        let rx = replies.as_ref().ok_or(ClientError::ReaderGone)?;
        self.send(bytes)?;
        match rx.recv_timeout(timeout) {
            Ok(reply) => Ok(reply),
            Err(RecvTimeoutError::Disconnected) => Err(ClientError::ReaderGone),
            Err(RecvTimeoutError::Timeout) => {
                *replies = None;
                Err(ClientError::NoReply(timeout))
            }
        }
    }

    /// Subscribe to the output stream. The session replies with a full-state
    /// replay (a [`SessionEvent::Resync`] byte stream) first, then live output,
    /// all over the event channel. `since_seq` is reserved for exact reconnect;
    /// pass `None` for a full replay.
    ///
    /// From here until it detaches or drops, the session is also told the
    /// colors this process draws with ([`crate::colors::report`]), when it
    /// takes them and the process has said.
    pub fn attach(&self, since_seq: Option<u64>) -> Result<(), ClientError> {
        if self.supports(capability::COLORS) {
            let shown = Shown::begin(self.write.clone())?;
            if let Some(before) = self.shown.lock().map_err(|_| ClientError::ReaderGone)?.replace(shown) {
                before.end();
            }
        }
        self.send(&Frame::Attach(shelbi_proto::Attach { since_seq }).encode()?)
    }

    /// Unsubscribe from the output stream. Uses the `detach` capability when the
    /// session announced it; otherwise this is a no-op (the caller falls back to
    /// dropping the connection).
    pub fn detach(&self) -> Result<(), ClientError> {
        if let Some(shown) = self.shown.lock().map_err(|_| ClientError::ReaderGone)?.take() {
            shown.end();
        }
        if self.supports(capability::DETACH) {
            self.send(&ExtFrame::Detach.encode()?)
        } else {
            Ok(())
        }
    }

    /// Send raw bytes to the PTY.
    pub fn input(&self, bytes: &[u8]) -> Result<(), ClientError> {
        self.send(&Frame::Input(Input { data: bytes.to_vec() }).encode()?)
    }

    /// Paste `text`. Uses the `paste` capability (bracketed paste when the
    /// program enabled it) when the session announced it; otherwise falls back to
    /// sending the text as raw [`Input`](shelbi_proto::Input).
    pub fn paste(&self, text: &str) -> Result<(), ClientError> {
        if self.supports(capability::PASTE) {
            self.send(&ExtFrame::Paste(shelbi_proto::Paste { text: text.to_string() }).encode()?)
        } else {
            self.input(text.as_bytes())
        }
    }

    /// Ask for the clipboard of the device this pane is shown on, as a program
    /// that runs in it: copy a text there, or read it once its user agrees.
    /// Blocks until the client that controls the pane has answered, or
    /// `timeout`, which it may take a user to. Dropping the connection takes the
    /// request back.
    ///
    /// Requires the `clipboard` capability: an older session has nobody to
    /// pass the request to.
    pub fn clipboard(&self, op: ClipboardOp, timeout: Duration) -> Result<ClipboardReply, ClientError> {
        if !self.supports(capability::CLIPBOARD) {
            return Err(ClientError::Unsupported(capability::CLIPBOARD));
        }
        let request = ClipboardRequest { id: 1, op };
        match self.request_within(&ExtFrame::ClipboardRequest(request).encode()?, timeout)? {
            Reply::Clipboard(reply) => Ok(reply),
            Reply::Snapshot(_) | Reply::Info(_) | Reply::Cwd(_) => Err(ClientError::UnexpectedEof),
        }
    }

    /// Answer a [`SessionEvent::ClipboardRequest`].
    pub fn answer_clipboard(&self, reply: ClipboardReply) -> Result<(), ClientError> {
        self.send(&ExtFrame::ClipboardReply(reply).encode()?)
    }

    /// Make this client the session's active (sizing) client, so the PTY
    /// follows the viewport it last reported, without sending a key: an empty
    /// [`Input`], which the session counts as activity and writes nothing for.
    /// Every session binary treats it so (a sender of any input becomes the
    /// sizing client), so it needs no capability. A viewer sends it when it
    /// takes focus. It does nothing for a client that called
    /// [`release_size`](Self::release_size), which has
    /// [`hold_size`](Self::hold_size) instead.
    pub fn claim_size(&self) -> Result<(), ClientError> {
        self.input(&[])
    }

    /// Claim the session's size until [`release_size`](Self::release_size),
    /// a detach or a disconnect gives it back to the last client still
    /// attached, or another client takes it. What this client types no longer
    /// takes it. A session without the `size-claim` capability takes this as
    /// [`claim_size`](Self::claim_size), and gives nothing back.
    pub fn hold_size(&self) -> Result<(), ClientError> {
        if !self.supports(capability::SIZE_CLAIM) {
            return self.claim_size();
        }
        self.send(&ExtFrame::SizeClaim(SizeClaim { claim: true }).encode()?)
    }

    /// Give the session's size back, and type without taking it from here on.
    /// A client that is to leave the size alone calls this first, before
    /// [`resize`](Self::resize) and [`attach`](Self::attach); its size is then
    /// used only while no other client is attached, or while it
    /// [holds](Self::hold_size) it.
    ///
    /// Requires the `size-claim` capability: in an older session, typing takes
    /// the size and nothing can prevent it.
    pub fn release_size(&self) -> Result<(), ClientError> {
        if !self.supports(capability::SIZE_CLAIM) {
            return Err(ClientError::Unsupported(capability::SIZE_CLAIM));
        }
        self.send(&ExtFrame::SizeClaim(SizeClaim { claim: false }).encode()?)
    }

    /// Report this client's viewport size.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), ClientError> {
        self.send(&Frame::Resize(Resize { cols, rows }).encode()?)
    }

    /// Request a text snapshot of the screen (optionally with `history_lines` of
    /// scrollback). Blocks for the reply.
    pub fn snapshot(&self, history_lines: Option<u32>) -> Result<SnapshotData, ClientError> {
        match self.request(&Frame::Snapshot(Snapshot { history_lines }).encode()?)? {
            Reply::Snapshot(s) => Ok(s),
            Reply::Info(_) | Reply::Cwd(_) | Reply::Clipboard(_) => Err(ClientError::UnexpectedEof),
        }
    }

    /// Request current session facts (title, size, mode flags, metadata, child
    /// state). Requires the `info` capability — there is no frozen-core fallback.
    pub fn info(&self) -> Result<shelbi_proto::InfoData, ClientError> {
        if !self.supports(capability::INFO) {
            return Err(ClientError::Unsupported(capability::INFO));
        }
        match self.request(&ExtFrame::Info(Info::default()).encode()?)? {
            Reply::Info(i) => Ok(i),
            Reply::Snapshot(_) | Reply::Cwd(_) | Reply::Clipboard(_) => Err(ClientError::UnexpectedEof),
        }
    }

    /// The session's live working directory and where the answer came from
    /// (the last local OSC 7, the foreground process's cwd, or the spawn cwd).
    /// Requires the `cwd` capability; most callers want [`cwd`](Self::cwd).
    pub fn cwd_data(&self) -> Result<CwdData, ClientError> {
        if !self.supports(capability::CWD) {
            return Err(ClientError::Unsupported(capability::CWD));
        }
        match self.request(&ExtFrame::Cwd(Cwd::default()).encode()?)? {
            Reply::Cwd(c) => Ok(c),
            Reply::Snapshot(_) | Reply::Info(_) | Reply::Clipboard(_) => Err(ClientError::UnexpectedEof),
        }
    }

    /// The directory the session's program is in now, or `None` when the
    /// session can't say: it predates the `cwd` capability, or the request
    /// failed. The caller then falls back to the spawn directory
    /// ([`InfoData::cwd`](shelbi_proto::InfoData::cwd) or `meta.json`), as
    /// [`dir`](Self::dir) does.
    pub fn cwd(&self) -> Option<PathBuf> {
        let data = self.cwd_data().ok()?;
        (!data.path.is_empty()).then(|| PathBuf::from(data.path))
    }

    /// The best directory this connection can name for the session: its live
    /// [`cwd`](Self::cwd), else the spawn directory its `info` reports. `None`
    /// only when the session answers neither.
    pub fn dir(&self) -> Option<PathBuf> {
        self.cwd().or_else(|| {
            let spawn = self.info().ok()?.cwd;
            (!spawn.is_empty()).then(|| PathBuf::from(spawn))
        })
    }

    /// Update the session's metadata (`None` leaves a field unchanged; a `task`
    /// of `Some("")` clears it). Requires the `set-meta` capability.
    pub fn set_meta(
        &self,
        name: Option<String>,
        task: Option<String>,
    ) -> Result<(), ClientError> {
        if !self.supports(capability::SET_META) {
            return Err(ClientError::Unsupported(capability::SET_META));
        }
        self.send(&ExtFrame::SetMeta(SetMeta { name, task }).encode()?)
    }

    /// Signal the child's process group (`None` = the session default).
    pub fn kill(&self, signal: Option<i32>) -> Result<(), ClientError> {
        self.send(&Frame::Kill(Kill { signal }).encode()?)
    }
}

/// Whether the session at an already-connected `stream` answers the hello
/// handshake within `timeout` — the round-trip a supervision liveness probe
/// needs to tell a healthy listener from a *wedged* session that accepts the
/// connection and then never replies.
///
/// A bare `connect` cannot distinguish the two: a session whose per-connection
/// handlers are all blocked still completes the TCP/Unix accept, so every connect
/// succeeds even though no client can attach
/// (`rt-review-session-wedges-after-repeated-attaches`). This sends a hello and
/// waits for the reply under a bounded read, so a silent session surfaces instead
/// of looking alive.
///
/// A **throwaway** probe: it borrows the stream, exchanges the hello, and returns
/// — it does **not** start a reader thread or build a [`Connection`]. The caller
/// drops `stream` right after, closing the probe connection so the session winds
/// its handler down. Returns `Ok(())` when the session answered,
/// [`ClientError::HandshakeTimeout`] when it stayed silent past the deadline, and
/// [`ClientError::UnexpectedEof`] when it dropped the connection before replying
/// (both of which the caller reads as "not answering").
#[cfg(feature = "local")]
pub fn probe_handshake(stream: &UnixStream, timeout: Duration) -> Result<(), ClientError> {
    stream.set_read_timeout(Some(timeout)).map_err(ClientError::Io)?;
    stream.set_write_timeout(Some(timeout)).map_err(ClientError::Io)?;
    let hello = Frame::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        colors: None,
        capabilities: Vec::new(),
    })
    .encode()?;
    {
        // `&UnixStream` is `Write`, so we can write without consuming the stream.
        let mut w: &UnixStream = stream;
        w.write_all(&hello)?;
        w.flush()?;
    }
    // `&UnixStream` is `Read`; `read_session_hello` maps a timed-out read to
    // `HandshakeTimeout` and an EOF-before-hello to `UnexpectedEof`.
    let mut r: &UnixStream = stream;
    read_session_hello(&mut r).map(|_| ())
}

/// Read frames from `stream` until the session's [`Hello`] arrives, returning the
/// announced capabilities and the session's protocol version.
///
/// When `stream` has a read timeout set (the handshake bound), a read that times
/// out surfaces as [`ClientError::HandshakeTimeout`] so a session that accepts
/// the connection but never answers ends the connect instead of blocking it
/// (`rt-review-screen-hangs-on-connecting`).
fn read_session_hello<R: Read + ?Sized>(stream: &mut R) -> Result<(Vec<String>, u16), ClientError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match Frame::decode(&buf) {
            Ok((Frame::Hello(h), _)) => return Ok((h.capabilities, h.protocol_version)),
            // A non-hello frame before the hello would be a protocol error.
            Ok(_) => return Err(ClientError::UnexpectedEof),
            // Not a whole frame yet: read more and retry.
            Err(shelbi_proto::ProtoError::Incomplete { .. }) => {}
            Err(e) => return Err(ClientError::Protocol(e)),
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(ClientError::UnexpectedEof),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            // A socket read timeout (the handshake bound) returns WouldBlock or
            // TimedOut depending on the platform; either means the session never
            // sent its hello in time.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(ClientError::HandshakeTimeout)
            }
            Err(e) => return Err(ClientError::Io(e)),
        }
    }
}

#[cfg(all(test, feature = "local"))]
mod tests {
    use super::*;
    use shelbi_core::platform::ipc::{accept_within, UnixListener};
    use shelbi_proto::capability;
    use std::time::Instant;

    /// A session socket that *accepts* the connection but never sends its hello
    /// (the live hang: a wedged or older-build session). The connect must give
    /// up within the handshake timeout rather than block forever.
    #[test]
    fn a_socket_that_accepts_but_never_answers_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("sock");
        let listener = UnixListener::bind(&sock).unwrap();
        // Accept on a thread and hold the connection open without ever writing,
        // so the client's hello read has nothing to decode.
        let accepted = std::thread::spawn(move || {
            let stream = accept_within(&listener, Duration::from_secs(60)).unwrap();
            // Keep the accepted end alive (and silent) past the client's bound.
            std::thread::sleep(Duration::from_secs(2));
            drop(stream);
        });

        let timeout = Duration::from_millis(150);
        let start = Instant::now();
        let result = Connection::open_with_timeout(&sock, None, capability::ALL, timeout);
        let elapsed = start.elapsed();

        match result {
            Err(ClientError::HandshakeTimeout) => {}
            Err(other) => panic!("expected HandshakeTimeout, got {other:?}"),
            Ok(_) => panic!("a silent session must not complete the connect"),
        }
        // It gave up near the deadline, not instantly and not forever. Windows'
        // socket receive timeout runs on the ~15 ms system tick and can fire a
        // tick early.
        let slack = if cfg!(windows) { Duration::from_millis(20) } else { Duration::ZERO };
        assert!(
            elapsed + slack >= timeout && elapsed < Duration::from_secs(1),
            "the connect should end right after the bound (took {elapsed:?})",
        );
        let _ = accepted.join();
    }

    /// A session that says hello and then never answers, for `held` at most.
    fn mute(held: Duration) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("sock");
        let listener = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let capabilities = capability::ALL.iter().map(|c| c.to_string()).collect();
            let hello = Hello { protocol_version: PROTOCOL_VERSION, colors: None, capabilities };
            stream.write_all(&Frame::Hello(hello).encode().unwrap()).unwrap();
            std::thread::sleep(held);
        });
        (dir, sock)
    }

    #[test]
    fn a_request_nobody_answers_ends_and_so_does_its_connection() {
        let (_dir, sock) = mute(Duration::from_secs(10));
        let (mut conn, _events) = Connection::open(&sock, None, capability::ALL).unwrap();
        conn.reply_timeout = Duration::from_millis(150);
        let start = Instant::now();
        assert!(matches!(conn.snapshot(None), Err(ClientError::NoReply(_))));
        // The next request can't be handed the late answer to this one.
        assert!(matches!(conn.info(), Err(ClientError::ReaderGone)));
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }
}
