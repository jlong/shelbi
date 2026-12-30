//! The relay-side services of relay protocol v2, opened with
//! [`RelayFrame::OpenService`].
//!
//! A remote desktop window reaches a project on another machine through one
//! `shelbi relay` over one SSH stdio channel. Besides the session streams the
//! relay already bridges, it serves three named [`RelayService`]s:
//!
//! - **`query`**: request/response reads. Each message either way is framed
//!   `[len: u32 BE][payload]` (the shape `shelbi_proto::control::encode` uses);
//!   the payloads are opaque here. A [`QueryHandler`] the far CLI injects
//!   answers each request on a per-stream worker thread, so a slow read never
//!   holds up the channel's other streams or its keepalive.
//! - **`control`**: a bridge to the far daemon's `control.sock`. The relay
//!   decodes every frame the client sends and refuses the messages a remote
//!   window may not send ([`control_refusal`]), answering them itself with
//!   [`ServerMsg::Failed`]; the rest are forwarded byte for byte. The daemon's
//!   replies and pushes come back unchanged.
//! - **`changes`**: the relay opens the far `hub.sock`, writes only its own
//!   [`subscribe_line`] for the project, and forwards the notification lines
//!   down. Nothing the client writes on the stream ever reaches `hub.sock`, so
//!   a remote client cannot inject worker events.
//!
//! - **`drop`**: the files and folders a user dropped on a terminal, for the
//!   session they were dropped on ([`super::drops`]). They are saved under
//!   [`RelayServices::drop_dir`] on the machine that session runs on, which a
//!   [`DropRouter`] the far CLI injects finds: this one, or another of the
//!   project's machines, whose own relay the stream is then bridged to. Each
//!   drop also removes old ones there ([`super::drop_cleanup`]).
//!
//! - **`session`**: a session of the far project, on whichever of its
//!   machines it runs. A [`SessionOpener`] the far CLI injects resolves the
//!   target as the far hub does (a session socket on this machine, or a
//!   stream through this side's own relay to another of the project's
//!   machines: the second hop) on a worker thread, so a slow SSH start never
//!   holds up the channel. The stream then carries the session's frames both
//!   ways unchanged, peeled whole as an `Open`ed session's are, and closes
//!   when either hop does. A failed open answers [`RelayFrame::OpenError`]
//!   with a [`SessionOpenError`] ([`SessionOpenError::to_wire`]).
//!
//! - **`pane`** (relay protocol v3): split panes of a project on this
//!   machine. Request/response, framed as `query`'s are, answered by a
//!   [`PaneHandler`] the far CLI injects on the stream's worker thread: it
//!   ensures a pane's session (resolving its launch with this machine's
//!   config and spawning it here), probes one, or reads the load menu. The
//!   payloads are opaque here (`shelbi_app::panes::remote`).
//!
//! - **`simulator`** (relay protocol v4): this machine's simulators
//!   ([`super::sims`]), or another of the project's machines', through its
//!   own relay.
//!
//! None of them starts the far daemon: `control` and `changes` connect to its
//! sockets and fail the open with [`RelayFrame::OpenError`] when it is not
//! running.

use std::io::{self, Read, Write};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use shelbi_core::platform::ipc::UnixStream;
use shelbi_proto::control::{self, ClientMsg, DetachSelector, MutationError, ServerMsg};
use shelbi_proto::{ProtoError, RelayFrame, RelayService, SessionOpenError, SessionTarget};

use super::drop_cleanup::remove_old_drops_in_background;
use super::{
    forward_to_hub, send_out, Links, Peel, RelayServices, SharedOut, DATA_CHUNK, MAX_QUERY_LEN,
};
use crate::error::ClientError;
use crate::transport::{ShutdownHandle, Transport, TransportHalves};

/// Answers one `query` request payload with one or more response payloads,
/// each handed to the reply callback in order as soon as it is ready (an
/// early answer, then the full one). Runs on the stream's worker thread on
/// the far machine. The relay does not look inside the payloads;
/// `shelbi_app::source::wire` defines them, including which reply is the
/// last.
pub type QueryHandler = Arc<dyn Fn(&[u8], &mut dyn FnMut(Vec<u8>)) + Send + Sync>;

/// Resolves a [`RelayService::Session`] stream's `project` and `target` to a
/// transport to that session (a socket on this machine, or a stream through
/// this side's own relay to another machine). Blocking; runs on the stream's
/// worker thread on the far machine. The relay does not look inside the
/// session's frames.
pub type SessionOpener =
    Arc<dyn Fn(&str, &SessionTarget) -> Result<Box<dyn Transport>, SessionOpenError> + Send + Sync>;

/// Answers one [`RelayService::Pane`] request payload for `project` (the
/// stream's), as a [`QueryHandler`] answers a `query`. Runs on the stream's
/// worker thread on the far machine; may spawn a session there.
pub type PaneHandler = Arc<dyn Fn(&str, &[u8], &mut dyn FnMut(Vec<u8>)) + Send + Sync>;

/// Finds the machine a [`RelayService::Drop`] for `target` of `project` goes to:
/// `None` for this one, else a `drop` stream to the machine's own relay. `Err`
/// is a sentence for the user. Blocking; runs on the stream's worker thread.
pub type DropRouter = Arc<dyn Fn(&str, &SessionTarget) -> Result<Option<Box<dyn Transport>>, String> + Send + Sync>;

/// Why the relay refuses a control message from a remote window, or `None`
/// when it may be forwarded to the far daemon. `project` is the window's own
/// project (the [`RelayService::Control`] it opened).
///
/// Refused (maintainer decision, remote-window plan section 7): quitting Shelbi
/// on the far machine, reloading every far client, detaching every far client,
/// and quitting, or writing the state of, any project but the window's own.
/// Every refused message carries a request id, which the refusal answers.
pub fn control_refusal(msg: &ClientMsg, project: &str) -> Option<(u64, String)> {
    let why = |what: &str| format!("{what} isn't allowed from a remote window");
    match msg {
        ClientMsg::QuitShelbi { request_id } => Some((*request_id, why("Quitting Shelbi"))),
        ClientMsg::ReloadClients { request_id } => Some((*request_id, why("Reloading every client"))),
        ClientMsg::DetachClients {
            request_id,
            selector: DetachSelector::All,
            ..
        } => Some((*request_id, why("Detaching every client"))),
        ClientMsg::QuitProject {
            request_id,
            project: other,
        } if other != project => Some((
            *request_id,
            why(&format!("Quitting project `{other}` from a window on `{project}`")),
        )),
        ClientMsg::WriteState(req) if req.project != project => Some((
            req.request_id,
            why(&format!("Changing project `{}` from a window on `{project}`", req.project)),
        )),
        // Settings writes and the app's requests are the window's own
        // project's.
        ClientMsg::SaveConfig(r) if r.project != project => Some((
            r.request_id,
            why(&format!("Changing project `{}`'s settings from a window on `{project}`", r.project)),
        )),
        ClientMsg::AppRequest(r) if r.project != project => Some((
            r.request_id,
            why(&format!("Changing project `{}` from a window on `{project}`", r.project)),
        )),
        ClientMsg::Hello { .. }
        | ClientMsg::Subscribe { .. }
        | ClientMsg::Mutate(_)
        | ClientMsg::QuitProject { .. }
        | ClientMsg::ReviewSession(_)
        | ClientMsg::WorkspaceSession(_)
        | ClientMsg::ListClients { .. }
        | ClientMsg::DetachClients { .. }
        | ClientMsg::WriteState(_)
        | ClientMsg::SaveConfig(_)
        | ClientMsg::AppRequest(_) => None,
    }
}

/// The one line the `changes` service writes to the far `hub.sock`: the
/// `subscribe` verb for `project`. Shared with the local subscriber
/// (`shelbi_app::changes`) so both speak the same frame.
pub fn subscribe_line(project: &str) -> String {
    let project = serde_json::to_string(project).expect("a string serializes");
    format!("{{\"verb\":\"subscribe\",\"project\":{project}}}\n")
}

/// Frame one query message: `[len: u32 BE][payload]`.
pub(crate) fn frame_message(payload: &[u8]) -> Result<Vec<u8>, ClientError> {
    if payload.len() > MAX_QUERY_LEN {
        return Err(ProtoError::FrameTooLarge(payload.len()).into());
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Read one framed query message from `reader`; `None` on a clean EOF before
/// its first byte.
pub(crate) fn read_message(reader: &mut impl Read) -> Result<Option<Vec<u8>>, ClientError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        match reader.read(&mut len[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(ClientError::UnexpectedEof),
            n => got += n,
        }
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_QUERY_LEN {
        return Err(ProtoError::FrameTooLarge(len).into());
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ClientError::UnexpectedEof,
        _ => ClientError::Io(e),
    })?;
    Ok(Some(payload))
}

/// Take one whole framed message off the front of `buf`, if it holds one.
/// `Err` for a length past [`MAX_QUERY_LEN`].
pub(super) fn take_message(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, ()> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_QUERY_LEN {
        return Err(());
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let payload = buf[4..4 + len].to_vec();
    buf.drain(..4 + len);
    Ok(Some(payload))
}

/// One open stream on the relay: where the client's bytes for it go.
pub(crate) enum Link {
    /// A session socket: bytes go straight in (the session reassembles frames).
    Session(UnixStream),
    /// The far `control.sock`, behind the denylist.
    Control(ControlLink),
    /// The far `hub.sock` subscription. Held only to shut it down; the
    /// client's bytes are dropped.
    Changes(UnixStream),
    /// The query (or pane) worker's inbox.
    Query(Sender<Vec<u8>>),
    /// The `drop` worker's inbox.
    Drop(Sender<Vec<u8>>),
    /// A simulator's host, paced ([`super::sims`]): the pacer's inbox for
    /// what the client sends, and what closes the host's socket.
    Sim {
        inbox: Sender<Vec<u8>>,
        shutdown: ShutdownHandle,
    },
    /// A `session` stream, or a `drop` for another machine: the write half of
    /// the transport the [`SessionOpener`] or [`DropRouter`] gave (bytes go
    /// straight in, as for [`Link::Session`]), and what closes it.
    Bridge {
        write: Box<dyn Write + Send>,
        shutdown: ShutdownHandle,
    },
}

impl Link {
    /// Hand `bytes` the client sent on `stream` to this link. `Err` means the
    /// link is broken and the stream should be closed.
    pub(crate) fn accept(&mut self, stream: u32, bytes: &[u8], out: &SharedOut) -> io::Result<()> {
        match self {
            Link::Session(sock) => sock.write_all(bytes),
            Link::Bridge { write, .. } => {
                write.write_all(bytes)?;
                write.flush()
            }
            Link::Control(link) => link.accept(stream, bytes, out),
            // One way: the client never writes to hub.sock.
            Link::Changes(_) => Ok(()),
            Link::Query(inbox) | Link::Drop(inbox) | Link::Sim { inbox, .. } => inbox
                .send(bytes.to_vec())
                .map_err(|_| io::Error::other("worker stopped")),
        }
    }

    /// Close the link's far end. A query worker stops when its inbox drops.
    pub(crate) fn shutdown(self) {
        match self {
            Link::Session(sock) | Link::Changes(sock) => {
                let _ = sock.shutdown(std::net::Shutdown::Both);
            }
            Link::Control(link) => {
                let _ = link.sock.shutdown(std::net::Shutdown::Both);
            }
            Link::Bridge { shutdown, .. } | Link::Sim { shutdown, .. } => shutdown(),
            Link::Query(_) | Link::Drop(_) => {}
        }
    }
}

/// The `control` service's client-to-daemon half: reassembles the client's
/// control frames, refuses denylisted ones, forwards the rest unchanged.
pub(crate) struct ControlLink {
    sock: UnixStream,
    /// The window's own project, for the `QuitProject` rule.
    project: String,
    /// Client bytes not yet making a whole frame.
    buf: Vec<u8>,
}

impl ControlLink {
    fn accept(&mut self, stream: u32, bytes: &[u8], out: &SharedOut) -> io::Result<()> {
        self.buf.extend_from_slice(bytes);
        loop {
            let (msg, consumed) = match control::decode::<ClientMsg>(&self.buf) {
                Ok(decoded) => decoded,
                Err(ProtoError::Incomplete { .. }) => return Ok(()),
                // A frame the far binary can't read can't be checked, so it is
                // never forwarded: the stream closes instead.
                Err(e) => return Err(io::Error::other(format!("control frame: {e}"))),
            };
            let frame: Vec<u8> = self.buf.drain(..consumed).collect();
            match control_refusal(&msg, &self.project) {
                None => self.sock.write_all(&frame)?,
                Some((request_id, message)) => {
                    let reply = control::encode(&ServerMsg::Failed {
                        request_id,
                        error: MutationError::Backend { message },
                    })
                    .map_err(io::Error::other)?;
                    send_out(out, &RelayFrame::Data { stream, bytes: reply })?;
                }
            }
        }
    }
}

/// Open `service` as `stream`: connect its far end, register its [`Link`],
/// answer `Opened` (or `OpenError`), and start its far-to-client forwarder.
pub(crate) fn open(
    stream: u32,
    service: RelayService,
    services: &RelayServices,
    out: &SharedOut,
    links: &Links,
) {
    let opened = match service {
        RelayService::Query => open_query(stream, services, out, links),
        RelayService::Control { project } => open_control(stream, project, services, links),
        RelayService::Changes { project } => open_changes(stream, &project, services, links),
        RelayService::Drop { project, target } => {
            open_drop(stream, project, target, services, out, links);
            return;
        }
        RelayService::Session { project, target } => {
            open_session(stream, project, target, services, out, links);
            return;
        }
        RelayService::Pane { project } => open_pane(stream, project, services, out, links),
        RelayService::Simulator { project, machine, attach } => {
            super::sims::open(stream, project, machine, attach, services.simulator.clone(), out, links);
            return;
        }
        RelayService::Unknown => Err(shelbi_proto::UNKNOWN_SERVICE.to_string()),
    };
    match opened {
        Ok(forward) => {
            let _ = send_out(out, &RelayFrame::Opened { stream });
            // Start forwarding only after `Opened`, so the client never sees a
            // `Data` for a stream it doesn't know is open yet.
            if let Some(sock) = forward {
                let out = out.clone();
                let links = links.clone();
                std::thread::spawn(move || forward_to_hub(stream, sock, Peel::Raw, out, links));
            }
        }
        Err(error) => {
            let _ = send_out(out, &RelayFrame::OpenError { stream, error });
        }
    }
}

/// A connected far socket and its read half for the forwarder.
fn connect(path: Option<&std::path::Path>, what: &str) -> Result<(UnixStream, UnixStream), String> {
    let path = path.ok_or_else(|| format!("the {what} service isn't available on this relay"))?;
    let sock = crate::transport::connect_local(path)
        .map_err(|e| format!("the daemon isn't running (connect {}: {e})", path.display()))?;
    let read = sock.try_clone().map_err(|e| format!("clone socket: {e}"))?;
    Ok((sock, read))
}

fn open_control(
    stream: u32,
    project: String,
    services: &RelayServices,
    links: &Links,
) -> Result<Option<UnixStream>, String> {
    let (sock, read) = connect(services.control_socket.as_deref(), "control")?;
    let link = ControlLink {
        sock,
        project,
        buf: Vec::new(),
    };
    links.lock().unwrap().insert(stream, Link::Control(link));
    Ok(Some(read))
}

fn open_changes(
    stream: u32,
    project: &str,
    services: &RelayServices,
    links: &Links,
) -> Result<Option<UnixStream>, String> {
    let (mut sock, read) = connect(services.hub_socket.as_deref(), "changes")?;
    // The only bytes this stream ever writes to hub.sock.
    sock.write_all(subscribe_line(project).as_bytes())
        .map_err(|e| format!("subscribe: {e}"))?;
    links.lock().unwrap().insert(stream, Link::Changes(sock));
    Ok(Some(read))
}

/// A name a file from another machine may be saved as: `file`'s last component, with
/// nothing that could climb or hide it; `drop` when nothing is left.
pub fn put_file_name(file: &str) -> String {
    let base = file.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() {
        "drop".to_string()
    } else {
        clean
    }
}

/// A `DirBuilder` for owner-only directories (mode 0700). On Windows a new
/// directory inherits the per-user ACL of its parent, which is already private.
pub(super) fn private_dir_builder() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
}

/// A fresh, private directory under `root` for files from another machine, its
/// name starting with `prefix`.
pub fn fresh_private_dir(root: &std::path::Path, prefix: &str) -> io::Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    private_dir_builder().recursive(true).create(root)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir = root.join(format!(
        "{prefix}{:x}-{:x}-{}",
        std::process::id(),
        nanos,
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    private_dir_builder().create(&dir)?;
    Ok(dir)
}

/// Open a `drop` stream: find the machine it goes to on a worker thread (the
/// second hop may start an SSH connection), then save it here, or bridge it to
/// that machine's relay. The client sends nothing on the stream before
/// `Opened`.
fn open_drop(
    stream: u32,
    project: String,
    target: Option<SessionTarget>,
    services: &RelayServices,
    out: &SharedOut,
    links: &Links,
) {
    let (router, root, log) = (services.drop.clone(), services.drop_dir.clone(), services.drop_log.clone());
    let (out, links) = (out.clone(), links.clone());
    std::thread::spawn(move || {
        let unavailable = || "That machine's Shelbi has no place for dropped files.".to_string();
        let elsewhere = match &target {
            None => Ok(None),
            Some(target) => router.ok_or_else(unavailable).and_then(|route| route(&project, target)),
        };
        let opened = elsewhere.and_then(|elsewhere| match elsewhere {
            Some(transport) => transport.split().map(Err).map_err(|e| format!("Couldn't pass the files on: {e}.")),
            None => root.ok_or_else(unavailable).map(Ok),
        });
        match opened {
            Ok(Ok(root)) => {
                let (inbox, chunks) = channel();
                links.lock().unwrap().insert(stream, Link::Drop(inbox));
                if send_out(&out, &RelayFrame::Opened { stream }).is_ok() {
                    remove_old_drops_in_background(root.clone(), log);
                    super::drops::receive(stream, &root, chunks, &out);
                }
                if links.lock().unwrap().remove(&stream).is_some() {
                    let _ = send_out(&out, &RelayFrame::Close { stream });
                }
            }
            Ok(Err(halves)) => bridge(stream, halves, Peel::Raw, out, links),
            Err(error) => {
                let _ = send_out(&out, &RelayFrame::OpenError { stream, error });
            }
        }
    });
}

/// Register `halves`, the far end of `stream`, as its [`Link::Bridge`], answer
/// `Opened`, and forward what comes from it down until either side closes.
/// Runs on the stream's worker thread.
pub(super) fn bridge(stream: u32, halves: TransportHalves, peel: Peel, out: SharedOut, links: Links) {
    let (read, write, shutdown) = halves;
    links.lock().unwrap().insert(stream, Link::Bridge { write, shutdown });
    if send_out(&out, &RelayFrame::Opened { stream }).is_err() {
        if let Some(link) = links.lock().unwrap().remove(&stream) {
            link.shutdown();
        }
        return;
    }
    forward_to_hub(stream, read, peel, out, links);
}

/// Open a `session` stream: resolve it on a worker thread (the second hop
/// may start an SSH connection), then register its [`Link::Bridge`], answer
/// `Opened` and forward the session's frames down whole; or answer the
/// [`SessionOpenError`]. The client sends nothing on the stream before
/// `Opened`, so no byte arrives before the link is there to take it.
fn open_session(
    stream: u32,
    project: String,
    target: SessionTarget,
    services: &RelayServices,
    out: &SharedOut,
    links: &Links,
) {
    let refuse = |error: SessionOpenError| {
        let _ = send_out(
            out,
            &RelayFrame::OpenError {
                stream,
                error: error.to_wire(),
            },
        );
    };
    let Some(opener) = services.session.clone() else {
        return refuse(SessionOpenError::Failed {
            message: "the session service isn't available on this relay".into(),
        });
    };
    if target == SessionTarget::Unknown {
        return refuse(SessionOpenError::Failed {
            message: "unknown session target".into(),
        });
    }
    let (out, links) = (out.clone(), links.clone());
    std::thread::spawn(move || {
        let halves = opener(&project, &target).and_then(|transport| {
            transport.split().map_err(|e| SessionOpenError::Failed {
                message: format!("opening the session: {e}"),
            })
        });
        match halves {
            // The session's frames, whole, until it or its hop closes; then the
            // client is told the stream is gone and reconnects.
            Ok(halves) => bridge(stream, halves, Peel::SessionFrames, out, links),
            Err(error) => {
                let _ = send_out(
                    &out,
                    &RelayFrame::OpenError {
                        stream,
                        error: error.to_wire(),
                    },
                );
            }
        }
    });
}

fn open_query(
    stream: u32,
    services: &RelayServices,
    out: &SharedOut,
    links: &Links,
) -> Result<Option<UnixStream>, String> {
    let handler = services
        .query
        .clone()
        .ok_or_else(|| "the query service isn't available on this relay".to_string())?;
    serve_requests(stream, handler, out, links);
    Ok(None)
}

/// Open a `pane` stream: its requests are answered for `project` by the
/// injected [`PaneHandler`], as `query`'s are.
fn open_pane(
    stream: u32,
    project: String,
    services: &RelayServices,
    out: &SharedOut,
    links: &Links,
) -> Result<Option<UnixStream>, String> {
    let handler = services
        .pane
        .clone()
        .ok_or_else(|| "the pane service isn't available on this relay".to_string())?;
    let answer: QueryHandler = Arc::new(move |payload, reply| handler(&project, payload, reply));
    serve_requests(stream, answer, out, links);
    Ok(None)
}

/// Register `stream` as a request/response stream answered by `handler` on
/// a worker thread of its own: each framed request in, its framed replies
/// out, in order.
pub(super) fn serve_requests(stream: u32, handler: QueryHandler, out: &SharedOut, links: &Links) {
    let (inbox, requests) = channel::<Vec<u8>>();
    let out = out.clone();
    let worker_links = links.clone();
    std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        'stream: while let Ok(bytes) = requests.recv() {
            buf.extend_from_slice(&bytes);
            loop {
                let payload = match take_message(&mut buf) {
                    Ok(Some(payload)) => payload,
                    Ok(None) => break,
                    Err(()) => break 'stream,
                };
                // Each reply goes out as soon as the handler gives it. A reply
                // that can't be framed or sent ends the stream.
                let mut sent = true;
                let mut reply = |answer: Vec<u8>| {
                    if !sent {
                        return;
                    }
                    let Ok(framed) = frame_message(&answer) else {
                        sent = false;
                        return;
                    };
                    for piece in framed.chunks(DATA_CHUNK) {
                        let data = RelayFrame::Data {
                            stream,
                            bytes: piece.to_vec(),
                        };
                        if send_out(&out, &data).is_err() {
                            sent = false;
                            return;
                        }
                    }
                };
                // A panicking handler must not leave the client waiting
                // forever: it closes the stream instead.
                let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handler(&payload, &mut reply)
                }));
                if answered.is_err() || !sent {
                    break 'stream;
                }
            }
        }
        // Ended by the client (its Close dropped our inbox: nothing to say) or
        // by a bad request (tell the client the stream is gone).
        if worker_links.lock().unwrap().remove(&stream).is_some() {
            let _ = send_out(&out, &RelayFrame::Close { stream });
        }
    });
    links.lock().unwrap().insert(stream, Link::Query(inbox));
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_proto::control::{
        ClientInfo, ClientKind, MutationKind, MutationRequest, StateWrite, StateWriteRequest,
    };

    fn write_state(project: &str) -> ClientMsg {
        ClientMsg::WriteState(StateWriteRequest {
            request_id: 5,
            project: project.into(),
            write: StateWrite::ToggleZen {
                source: "user:palette".into(),
            },
        })
    }

    fn refused(msg: ClientMsg) -> bool {
        control_refusal(&msg, "mine").is_some()
    }

    #[test]
    fn the_denylist_refuses_far_wide_actions_and_other_projects() {
        assert!(refused(ClientMsg::QuitShelbi { request_id: 1 }));
        assert!(refused(ClientMsg::ReloadClients { request_id: 2 }));
        assert!(refused(ClientMsg::DetachClients {
            request_id: 3,
            selector: DetachSelector::All,
            reason: "x".into(),
        }));
        assert!(refused(ClientMsg::QuitProject {
            request_id: 4,
            project: "theirs".into(),
        }));
        assert!(refused(write_state("theirs")), "another project's state is off limits");
        let (id, why) = control_refusal(&ClientMsg::QuitShelbi { request_id: 9 }, "mine").unwrap();
        assert_eq!(id, 9);
        assert!(why.contains("remote window"), "{why}");
    }

    #[test]
    fn the_denylist_lets_the_windows_own_work_through() {
        assert!(!refused(ClientMsg::Hello {
            protocol: 6,
            client_version: "0".into(),
        }));
        assert!(!refused(ClientMsg::QuitProject {
            request_id: 1,
            project: "mine".into(),
        }));
        assert!(!refused(ClientMsg::ListClients { request_id: 2 }));
        assert!(!refused(ClientMsg::DetachClients {
            request_id: 3,
            selector: DetachSelector::One {
                client_id: "c".into(),
            },
            reason: "x".into(),
        }));
        assert!(!refused(ClientMsg::Subscribe {
            info: Some(ClientInfo {
                client_id: "c".into(),
                kind: ClientKind::Remote,
                host: "h".into(),
                pid: None,
                project: Some("mine".into()),
            }),
        }));
        assert!(!refused(ClientMsg::Mutate(MutationRequest {
            request_id: 4,
            project: "mine".into(),
            id: "t-1".into(),
            expected: None,
            kind: MutationKind::Unassign,
        })));
        assert!(!refused(write_state("mine")), "the window's own project state is its to write");
    }

    #[test]
    fn the_subscribe_line_escapes_the_project() {
        assert_eq!(subscribe_line("demo"), "{\"verb\":\"subscribe\",\"project\":\"demo\"}\n");
        assert_eq!(
            subscribe_line("a\"b"),
            "{\"verb\":\"subscribe\",\"project\":\"a\\\"b\"}\n"
        );
    }

    #[test]
    fn query_messages_frame_and_unframe() {
        let framed = frame_message(b"{\"q\":1}").unwrap();
        let mut buf = framed.clone();
        buf.extend_from_slice(&framed[..3]);
        assert_eq!(take_message(&mut buf), Ok(Some(b"{\"q\":1}".to_vec())));
        assert_eq!(take_message(&mut buf), Ok(None));
        let mut reader = io::Cursor::new(framed);
        assert_eq!(read_message(&mut reader).unwrap(), Some(b"{\"q\":1}".to_vec()));
        assert_eq!(read_message(&mut reader).unwrap(), None);
        let mut huge = ((MAX_QUERY_LEN + 1) as u32).to_be_bytes().to_vec();
        assert_eq!(take_message(&mut huge), Err(()));
    }
}
