//! The relay's `remote` service ([`shelbi_proto::RelayService::Remote`]): the
//! remote API, what a phone (or a remote window) reads and does on this
//! machine's hub.
//!
//! The relay only carries it. Messages both ways are framed `[len: u32
//! BE][json]`; the relay takes the client's apart and hands each whole one to
//! a [`RemoteHandler`] the far CLI injects (`shelbi_orchestrator::remote_api`),
//! which runs on a thread of its own for the stream's life and sends down
//! whenever it likes through the [`RemoteOutbox`]: replies, and change notes
//! nobody asked for. The handler returning closes the stream; the client
//! closing it ends the handler's inbox.
//!
//! It came without a new relay version: an older relay answers it
//! [`shelbi_proto::UNKNOWN_SERVICE`], which a client reads as a hub too old
//! for the remote API.

use std::io;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use shelbi_proto::RelayFrame;

use super::services::Link;
use super::{frame_message, send_out, take_message, Links, RelayServices, SharedOut, DATA_CHUNK};

/// One remote API connection, as the relay hands it to the [`RemoteHandler`].
pub struct RemoteConn {
    /// The one project the connection may touch, when it was opened for one.
    pub project: Option<String>,
    /// Each whole message the client sends, unframed, until it closes the
    /// stream (the receiver then reports a disconnect).
    pub inbox: Receiver<Vec<u8>>,
    /// Where the handler's messages go down.
    pub outbox: RemoteOutbox,
}

/// How a [`RemoteOutbox`] writes one message.
type SendFn = dyn Fn(&[u8]) -> io::Result<()> + Send + Sync;

/// Sends the handler's messages down, each framed and whole: two threads
/// sending at once never interleave their pieces. Cheap to clone.
#[derive(Clone)]
pub struct RemoteOutbox {
    send: Arc<SendFn>,
    order: Arc<Mutex<()>>,
}

impl RemoteOutbox {
    /// An outbox that hands each message's payload (unframed) to `send`: for
    /// a handler that runs without a relay (a test).
    pub fn new(send: impl Fn(&[u8]) -> io::Result<()> + Send + Sync + 'static) -> Self {
        RemoteOutbox {
            send: Arc::new(send),
            order: Arc::new(Mutex::new(())),
        }
    }

    /// Send one message's payload (its JSON). `Err` once the stream is gone.
    pub fn send(&self, payload: &[u8]) -> io::Result<()> {
        let _order = self.order.lock().unwrap_or_else(|p| p.into_inner());
        (self.send)(payload)
    }

    /// The outbox of relay stream `stream`: framed, then cut into `Data`
    /// frames.
    fn over_relay(stream: u32, out: SharedOut) -> Self {
        RemoteOutbox::new(move |payload| {
            let framed = frame_message(payload).map_err(io::Error::other)?;
            for piece in framed.chunks(DATA_CHUNK) {
                send_out(
                    &out,
                    &RelayFrame::Data {
                        stream,
                        bytes: piece.to_vec(),
                    },
                )?;
            }
            Ok(())
        })
    }
}

/// Serves one remote API connection, blocking, on a thread of its own, until
/// the client goes (its inbox disconnects) or it is done. The far CLI
/// injects one backed by `shelbi_orchestrator::remote_api`.
pub type RemoteHandler = Arc<dyn Fn(RemoteConn) + Send + Sync>;

/// Open a `remote` stream: answer `Opened`, then take the client's messages
/// apart on one thread and serve them on another.
pub(super) fn open(stream: u32, project: Option<String>, services: &RelayServices, out: &SharedOut, links: &Links) {
    let Some(handler) = services.remote.clone() else {
        let _ = send_out(
            out,
            &RelayFrame::OpenError {
                stream,
                error: "the remote service isn't available on this relay".into(),
            },
        );
        return;
    };
    let (raw_tx, raw_rx) = channel::<Vec<u8>>();
    let (msg_tx, msg_rx) = channel::<Vec<u8>>();
    links.lock().unwrap().insert(stream, Link::Query(raw_tx));
    if send_out(out, &RelayFrame::Opened { stream }).is_err() {
        links.lock().unwrap().remove(&stream);
        return;
    }
    // The client's bytes, taken apart into whole messages. A message past the
    // limit can't be trusted to end anywhere: it ends the stream.
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        'stream: while let Ok(bytes) = raw_rx.recv() {
            buf.extend_from_slice(&bytes);
            loop {
                match take_message(&mut buf) {
                    Ok(Some(message)) => {
                        if msg_tx.send(message).is_err() {
                            break 'stream;
                        }
                    }
                    Ok(None) => break,
                    Err(()) => break 'stream,
                }
            }
        }
    });
    let conn = RemoteConn {
        project,
        inbox: msg_rx,
        outbox: RemoteOutbox::over_relay(stream, out.clone()),
    };
    let (out, links) = (out.clone(), links.clone());
    std::thread::spawn(move || {
        // A panicking handler must not leave the client waiting: the stream
        // closes instead.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(conn)));
        if links.lock().unwrap().remove(&stream).is_some() {
            let _ = send_out(&out, &RelayFrame::Close { stream });
        }
    });
}
