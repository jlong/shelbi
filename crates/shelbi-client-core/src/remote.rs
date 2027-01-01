//! The client end of the remote API (`shelbi_remote_api`): what a phone (or a
//! remote window) uses to read and act on a hub.
//!
//! [`RemoteClient::open`] opens the relay's `remote` service, says hello with
//! the features this client has, and agrees with the hub's. After that:
//!
//! - [`RemoteClient::call`] makes a read or a write. A call whose feature
//!   isn't agreed is refused here, with why ([`CallError::Missing`]), and the
//!   hub is never asked. The hub checks every request again anyway.
//! - The hub's [`ChangeNote`]s arrive as [`RemoteEvent::Changed`]: read
//!   again.
//! - When the hub sends its features again, the agreement follows
//!   ([`RemoteEvent::Features`]); [`RemoteClient::agreement`] is always the
//!   latest.
//!
//! A hub too old for the remote API is named with the version it needs
//! ([`RemoteOpenError::HubTooOld`]), and one that shares no protocol with this
//! client says which side to update ([`RemoteOpenError::Refused`]).
//!
//! Blocking, like the rest of the crate: one reader thread, replies over
//! channels, no async runtime.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shelbi_proto::{RelayService, UNKNOWN_SERVICE};
use shelbi_remote_api::{
    decode, encode, take_frame, Agreement, Answer, Call, ChangeNote, ClientHello, ClientMessage, ErrorKind,
    HubMessage, MissingFeature, Refusal, RemoteError, Request, Welcome, FIRST_SHELBI_VERSION, PROTOCOLS,
};

use crate::error::ClientError;
use crate::relay::RelayChannel;
use crate::transport::{ShutdownHandle, Transport};

/// How long the hub has to answer the hello.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a call waits for its reply by default. A review's diff or a
/// gated merge can take a while.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Why the remote API didn't open.
#[derive(Debug)]
pub enum RemoteOpenError {
    /// The hub's Shelbi has no remote API: it is older than `needs`.
    HubTooOld { needs: &'static str },
    /// The hub shares no protocol with this client: its refusal says which
    /// side to update.
    Refused(Refusal),
    /// The relay couldn't open the service (not because it is too old).
    Relay(ClientError),
    /// The hub answered with something that isn't the remote API.
    Protocol(String),
    /// The hub didn't answer the hello within [`HELLO_TIMEOUT`].
    NoAnswer,
    /// The stream closed before the hub answered.
    Closed,
}

impl RemoteOpenError {
    /// Why, as a sentence a person understands. `machine` is the hub's
    /// machine as the user knows it.
    pub fn explain(&self, machine: &str) -> String {
        match self {
            RemoteOpenError::HubTooOld { needs } => {
                format!("Shelbi on {machine} needs {needs} or later for this. Update Shelbi on {machine}.")
            }
            RemoteOpenError::Refused(refusal) => refusal.message.clone(),
            RemoteOpenError::Relay(e) => format!("Couldn't reach Shelbi on {machine}: {e}."),
            RemoteOpenError::Protocol(e) => format!("Shelbi on {machine} answered something unexpected: {e}."),
            RemoteOpenError::NoAnswer => format!("Shelbi on {machine} didn't answer."),
            RemoteOpenError::Closed => format!("Shelbi on {machine} closed the connection."),
        }
    }
}

impl std::fmt::Display for RemoteOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.explain("that machine"))
    }
}

impl std::error::Error for RemoteOpenError {}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// Its feature isn't agreed, and why. The hub wasn't asked.
    Missing(MissingFeature),
    /// The hub answered with an error.
    Remote(RemoteError),
    /// The connection is gone.
    Closed,
    /// No reply within the time given.
    NoReply,
}

impl CallError {
    /// Why, as a sentence a person understands.
    pub fn explain(&self) -> String {
        match self {
            CallError::Missing(m) => m.explain(),
            CallError::Remote(e) => e.message.clone(),
            CallError::Closed => "The connection to Shelbi was lost.".into(),
            CallError::NoReply => "Shelbi didn't answer in time.".into(),
        }
    }

    /// The hub's error kind, for one the hub sent.
    pub fn kind(&self) -> Option<ErrorKind> {
        match self {
            CallError::Remote(e) => Some(e.kind),
            _ => None,
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.explain())
    }
}

impl std::error::Error for CallError {}

/// What the hub says without being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEvent {
    /// Something changed: read it again.
    Changed(ChangeNote),
    /// The hub's features changed, and so did the agreement
    /// ([`RemoteClient::agreement`]).
    Features,
    /// The connection is gone.
    Closed,
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Result<Answer, Box<RemoteError>>>>>>;

struct Shared {
    agreement: Mutex<Agreement>,
    pending: Pending,
    closed: Mutex<bool>,
}

/// A remote API connection to one hub.
pub struct RemoteClient {
    shared: Arc<Shared>,
    writer: Mutex<Box<dyn Write + Send>>,
    next_id: AtomicU64,
    welcome: Welcome,
    shutdown: Mutex<Option<ShutdownHandle>>,
}

impl std::fmt::Debug for RemoteClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteClient").field("welcome", &self.welcome).finish_non_exhaustive()
    }
}

impl RemoteClient {
    /// Open the remote API on the relay's hub, for `project` only or for
    /// every project (`None`), saying `hello`.
    pub fn open(
        relay: &RelayChannel,
        project: Option<&str>,
        hello: ClientHello,
    ) -> Result<(RemoteClient, Receiver<RemoteEvent>), RemoteOpenError> {
        let service = RelayService::Remote {
            project: project.map(str::to_string),
        };
        let stream = relay.open_service(service).map_err(|e| match e {
            ClientError::Relay(reason) if reason == UNKNOWN_SERVICE => RemoteOpenError::HubTooOld {
                needs: FIRST_SHELBI_VERSION,
            },
            ClientError::RelayServicesUnsupported { .. } => RemoteOpenError::HubTooOld {
                needs: FIRST_SHELBI_VERSION,
            },
            e => RemoteOpenError::Relay(e),
        })?;
        let (read, write, shutdown) = Box::new(stream).split().map_err(RemoteOpenError::Relay)?;
        Self::connect_with(read, write, Some(shutdown), hello)
    }

    /// Say `hello` over any byte stream to a hub's remote API (a test's, or a
    /// stream opened some other way).
    pub fn connect(
        read: Box<dyn Read + Send>,
        write: Box<dyn Write + Send>,
        hello: ClientHello,
    ) -> Result<(RemoteClient, Receiver<RemoteEvent>), RemoteOpenError> {
        Self::connect_with(read, write, None, hello)
    }

    fn connect_with(
        read: Box<dyn Read + Send>,
        mut write: Box<dyn Write + Send>,
        shutdown: Option<ShutdownHandle>,
        hello: ClientHello,
    ) -> Result<(RemoteClient, Receiver<RemoteEvent>), RemoteOpenError> {
        let ours = hello.features.clone();
        let sent = encode(&ClientMessage::Hello(hello))
            .map_err(|e| RemoteOpenError::Protocol(e.to_string()))
            .and_then(|bytes| {
                write
                    .write_all(&bytes)
                    .and_then(|_| write.flush())
                    .map_err(|_| RemoteOpenError::Closed)
            });
        let close = |shutdown: Option<ShutdownHandle>| {
            if let Some(shutdown) = shutdown {
                shutdown();
            }
        };
        if let Err(e) = sent {
            close(shutdown);
            return Err(e);
        }

        let (first_tx, first_rx) = channel::<Result<HubMessage, String>>();
        let (events_tx, events_rx) = channel();
        let shared = Arc::new(Shared {
            // The reader replaces it with the welcome's before it reads
            // anything after the welcome, so a list sent right after it is
            // agreed on top and never lost.
            agreement: Mutex::new(Agreement::new::<String>(&[], &Welcome::default())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            closed: Mutex::new(false),
        });
        let reader_shared = shared.clone();
        std::thread::Builder::new()
            .name("shelbi-remote-reader".into())
            .spawn(move || read_loop(read, ours, first_tx, reader_shared, events_tx))
            .map_err(|e| RemoteOpenError::Protocol(format!("start the reader: {e}")))?;

        let welcome = match first_rx.recv_timeout(HELLO_TIMEOUT) {
            Ok(Ok(HubMessage::Welcome(welcome))) => welcome,
            Ok(Ok(HubMessage::Refused(refusal))) => {
                close(shutdown);
                return Err(RemoteOpenError::Refused(refusal));
            }
            Ok(Ok(other)) => {
                close(shutdown);
                return Err(RemoteOpenError::Protocol(format!("expected a welcome, got {other:?}")));
            }
            Ok(Err(e)) => {
                close(shutdown);
                return Err(RemoteOpenError::Protocol(e));
            }
            Err(RecvTimeoutError::Timeout) => {
                close(shutdown);
                return Err(RemoteOpenError::NoAnswer);
            }
            Err(RecvTimeoutError::Disconnected) => {
                close(shutdown);
                return Err(RemoteOpenError::Closed);
            }
        };
        if !PROTOCOLS.contains(&welcome.protocol) {
            close(shutdown);
            return Err(RemoteOpenError::Protocol(format!(
                "the hub chose protocol {}, which this client doesn't speak",
                welcome.protocol
            )));
        }
        Ok((
            RemoteClient {
                shared,
                writer: Mutex::new(write),
                next_id: AtomicU64::new(1),
                welcome,
                shutdown: Mutex::new(shutdown),
            },
            events_rx,
        ))
    }

    /// The hub's welcome: its version, machine, and the project this
    /// connection is for.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// What both sides have, as of the hub's latest list.
    pub fn agreement(&self) -> Agreement {
        self.shared.agreement.lock().unwrap().clone()
    }

    /// Whether both sides have `feature` now.
    pub fn has(&self, feature: &str) -> bool {
        self.shared.agreement.lock().unwrap().has(feature)
    }

    /// Make `call`, waiting up to [`CALL_TIMEOUT`] for its reply.
    pub fn call(&self, call: Call) -> Result<Answer, CallError> {
        self.call_within(call, CALL_TIMEOUT)
    }

    /// Make `call`, waiting up to `timeout` for its reply.
    pub fn call_within(&self, call: Call, timeout: Duration) -> Result<Answer, CallError> {
        let Some(feature) = call.feature() else {
            return Err(CallError::Remote(RemoteError::new(
                ErrorKind::UnknownMethod,
                "This isn't something Shelbi can be asked.",
            )));
        };
        self.shared.agreement.lock().unwrap().check(feature).map_err(CallError::Missing)?;
        self.send_call(call, timeout)
    }

    /// Send `call` whatever the agreement says: for testing that the hub
    /// checks for itself.
    #[doc(hidden)]
    pub fn call_unchecked(&self, call: Call) -> Result<Answer, CallError> {
        self.send_call(call, CALL_TIMEOUT)
    }

    fn send_call(&self, call: Call, timeout: Duration) -> Result<Answer, CallError> {
        if *self.shared.closed.lock().unwrap() {
            return Err(CallError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.shared.pending.lock().unwrap().insert(id, tx);
        let bytes = encode(&ClientMessage::Request(Request { id, call })).map_err(|e| {
            self.shared.pending.lock().unwrap().remove(&id);
            CallError::Remote(RemoteError::new(ErrorKind::BadRequest, e.to_string()))
        })?;
        let written = {
            let mut writer = self.writer.lock().unwrap();
            writer.write_all(&bytes).and_then(|_| writer.flush())
        };
        if written.is_err() {
            self.shared.pending.lock().unwrap().remove(&id);
            return Err(CallError::Closed);
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result.map_err(|e| CallError::Remote(*e)),
            Err(RecvTimeoutError::Timeout) => {
                self.shared.pending.lock().unwrap().remove(&id);
                Err(CallError::NoReply)
            }
            Err(RecvTimeoutError::Disconnected) => Err(CallError::Closed),
        }
    }
}

impl Drop for RemoteClient {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.lock().unwrap().take() {
            shutdown();
        }
    }
}

/// The reader: the first message goes to `first` (a welcome agreed with
/// `ours` first, so what follows it builds on that agreement), then replies to
/// their callers and everything else to `events`.
fn read_loop(
    mut read: Box<dyn Read + Send>,
    ours: Vec<String>,
    first: Sender<Result<HubMessage, String>>,
    shared: Arc<Shared>,
    events: Sender<RemoteEvent>,
) {
    let mut first = Some(first);
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    'stream: loop {
        loop {
            let payload = match take_frame(&mut buf) {
                Ok(Some(payload)) => payload,
                Ok(None) => break,
                Err(e) => {
                    if let Some(first) = first.take() {
                        let _ = first.send(Err(e.to_string()));
                    }
                    break 'stream;
                }
            };
            let message: HubMessage = match decode(&payload) {
                Ok(message) => message,
                // A message that doesn't read is skipped, as an unknown kind
                // is: a newer hub may send what this build can't shape.
                Err(e) => {
                    if let Some(first) = first.take() {
                        let _ = first.send(Err(e.to_string()));
                        break 'stream;
                    }
                    continue;
                }
            };
            if let Some(first) = first.take() {
                if let HubMessage::Welcome(welcome) = &message {
                    *shared.agreement.lock().unwrap() = Agreement::new(&ours, welcome);
                }
                let _ = first.send(Ok(message));
                continue;
            }
            match message {
                HubMessage::Reply(reply) => {
                    if let Some(tx) = shared.pending.lock().unwrap().remove(&reply.id) {
                        let _ = tx.send(reply.into_result());
                    }
                }
                HubMessage::Features { features, notice } => {
                    let changed = {
                        let mut agreement = shared.agreement.lock().unwrap();
                        let notice_changed = agreement.notice != notice;
                        agreement.notice = notice;
                        agreement.update(&features) || notice_changed
                    };
                    if changed {
                        let _ = events.send(RemoteEvent::Features);
                    }
                }
                HubMessage::Changed(note) => {
                    let _ = events.send(RemoteEvent::Changed(note));
                }
                HubMessage::Welcome(_) | HubMessage::Refused(_) | HubMessage::Unknown => {}
            }
        }
        match read.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    *shared.closed.lock().unwrap() = true;
    // Every caller still waiting hears the connection is gone.
    shared.pending.lock().unwrap().clear();
    let _ = events.send(RemoteEvent::Closed);
}
