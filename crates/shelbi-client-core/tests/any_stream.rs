//! The phone's path, with no socket and no `local` feature: a [`Connection`]
//! over a plain in-memory byte stream, and the same through a
//! [`RelayChannel`] whose channel is just a pair of `Read`/`Write` halves (on a
//! phone, an SSH channel an SSH library opened).

use std::io::{self, Read, Write};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::Duration;

use shelbi_client_core::transport::{ReadTimeout, ShutdownHandle, TransportHalves};
use shelbi_client_core::{ClientError, Connection, RelayChannel, SessionEvent, Transport};
use shelbi_proto::{capability, frame_boundary, Frame, Hello, Output, ProtoError, RelayFrame, PROTOCOL_VERSION};

const WAIT: Duration = Duration::from_secs(10);

/// One direction of an in-memory pipe. `None` is end of stream.
type Chunk = Option<Vec<u8>>;

struct PipeReader {
    rx: Receiver<Chunk>,
    pending: Vec<u8>,
    eof: bool,
    timeout: Mutex<Option<Duration>>,
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pending.is_empty() && !self.eof {
            let timeout = *self.timeout.lock().unwrap();
            let next = match timeout {
                Some(t) => self.rx.recv_timeout(t).map_err(|e| match e {
                    RecvTimeoutError::Timeout => io::Error::from(io::ErrorKind::TimedOut),
                    RecvTimeoutError::Disconnected => io::Error::from(io::ErrorKind::UnexpectedEof),
                }),
                None => self.rx.recv().map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof)),
            };
            match next {
                Ok(Some(bytes)) => self.pending = bytes,
                Ok(None) => self.eof = true,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => self.eof = true,
                Err(e) => return Err(e),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

impl ReadTimeout for PipeReader {
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        *self.timeout.lock().unwrap() = dur;
        Ok(())
    }
}

struct PipeWriter(Sender<Chunk>);

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .send(Some(buf.to_vec()))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// One end of an in-memory duplex: what it reads, what it writes, and a way
/// to end its own reads (what a socket's `shutdown` does).
struct End {
    read: PipeReader,
    write: PipeWriter,
    close_own_read: Sender<Chunk>,
}

fn duplex() -> (End, End) {
    let (a_tx, a_rx) = channel();
    let (b_tx, b_rx) = channel();
    let end = |rx, tx: Sender<Chunk>, own: Sender<Chunk>| End {
        read: PipeReader { rx, pending: Vec::new(), eof: false, timeout: Mutex::new(None) },
        write: PipeWriter(tx),
        close_own_read: own,
    };
    (end(a_rx, b_tx.clone(), a_tx.clone()), end(b_rx, a_tx, b_tx))
}

/// The client's end as a [`Transport`]: nothing but bytes.
impl Transport for End {
    fn split(self: Box<Self>) -> Result<TransportHalves, ClientError> {
        let End { read, write, close_own_read } = *self;
        let shutdown: ShutdownHandle = Box::new(move || {
            let _ = close_own_read.send(None);
        });
        Ok((Box::new(read), Box::new(write), shutdown))
    }
}

/// Read whole session frames off `read` and hand each to `on`, until EOF or
/// `on` says stop.
fn each_frame(read: &mut impl Read, mut on: impl FnMut(Frame) -> bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        loop {
            match Frame::decode(&buf) {
                Ok((frame, used)) => {
                    buf.drain(..used);
                    if !on(frame) {
                        return;
                    }
                }
                Err(ProtoError::Incomplete { .. }) => break,
                // An additive frame this fake doesn't know: skip it whole.
                Err(_) => match frame_boundary(&buf) {
                    Ok(total) => drop(buf.drain(..total)),
                    Err(_) => return,
                },
            }
        }
        match read.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// A pretend session: answers the hello (announcing `paste`), greets an
/// attach with output, and echoes each input back as output.
fn fake_session(end: End) {
    // Let go of the way to end its own reads at once, so the client hanging
    // up is what ends them.
    let End { mut read, mut write, close_own_read } = end;
    drop(close_own_read);
    let mut seq = 0;
    each_frame(&mut read, |frame| {
        let reply = match frame {
            Frame::Hello(_) => Frame::Hello(Hello {
                protocol_version: PROTOCOL_VERSION,
                colors: None,
                capabilities: vec![capability::PASTE.to_string()],
            }),
            Frame::Attach(_) => {
                seq += 1;
                Frame::Output(Output { seq, data: b"hello".to_vec() })
            }
            Frame::Input(input) => {
                seq += 1;
                Frame::Output(Output { seq, data: input.data })
            }
            _ => return true,
        };
        write.write_all(&reply.encode().unwrap()).is_ok()
    });
}

fn next_output(events: &Receiver<SessionEvent>) -> (u64, Vec<u8>) {
    loop {
        match events.recv_timeout(WAIT).expect("an event") {
            SessionEvent::Output { seq, data } => return (seq, data),
            _ => continue,
        }
    }
}

/// Attach, read the greeting, type, read the echo, and let go.
fn drive(conn: Connection, events: Receiver<SessionEvent>) {
    assert!(conn.supports(capability::PASTE));
    assert_eq!(conn.session_protocol_version(), PROTOCOL_VERSION);
    conn.attach(None).unwrap();
    assert_eq!(next_output(&events), (1, b"hello".to_vec()));
    conn.input(b"ls\r").unwrap();
    assert_eq!(next_output(&events), (2, b"ls\r".to_vec()));
    // Dropping it ends its reader over the plain stream too.
    drop(conn);
}

#[test]
fn a_connection_runs_over_any_byte_stream() {
    let (client, session) = duplex();
    let session = std::thread::spawn(move || fake_session(session));
    let (conn, events) = Connection::connect(Box::new(client), None, capability::ALL).unwrap();
    drive(conn, events.into_inner());
    session.join().unwrap();
}

/// A pretend `shelbi relay` with one session behind it, `short`: answers the
/// relay hello and pings, opens the stream, and carries its bytes both ways,
/// one whole session frame per `Data`, as the real relay does.
fn fake_relay(end: End) {
    let End { mut read, write, close_own_read } = end;
    drop(close_own_read);
    let write = std::sync::Arc::new(Mutex::new(write));
    let send = |w: &Mutex<PipeWriter>, frame: RelayFrame| {
        w.lock().unwrap().write_all(&frame.encode().unwrap()).is_ok()
    };
    send(&write, RelayFrame::Hello { version: shelbi_proto::RELAY_PROTOCOL_VERSION });

    let mut to_session: Option<PipeWriter> = None;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        while let Ok((frame, used)) = RelayFrame::decode(&buf) {
            buf.drain(..used);
            match frame {
                RelayFrame::Ping => drop(send(&write, RelayFrame::Pong)),
                RelayFrame::Open { stream, short_id } if short_id == "short" => {
                    let (hub_side, session_side) = duplex();
                    std::thread::spawn(move || fake_session(session_side));
                    let End { read: mut from_session, write: into_session, close_own_read } = hub_side;
                    drop(close_own_read);
                    to_session = Some(into_session);
                    send(&write, RelayFrame::Opened { stream });
                    let write = write.clone();
                    std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        loop {
                            while let Ok(total) = frame_boundary(&buf) {
                                let bytes = buf.drain(..total).collect();
                                send(&write, RelayFrame::Data { stream, bytes });
                            }
                            match from_session.read(&mut chunk) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                    });
                }
                RelayFrame::Open { stream, .. } => {
                    send(&write, RelayFrame::OpenError { stream, error: "no such session".into() });
                }
                RelayFrame::Data { bytes, .. } => {
                    if let Some(w) = to_session.as_mut() {
                        let _ = w.write_all(&bytes);
                    }
                }
                RelayFrame::Close { .. } => to_session = None,
                _ => {}
            }
        }
        match read.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

#[test]
fn a_relay_channel_runs_over_any_byte_stream() {
    let (hub, relay) = duplex();
    std::thread::spawn(move || fake_relay(relay));
    let End { read, write, close_own_read } = hub;
    drop(close_own_read);
    let channel = RelayChannel::new(Box::new(read), Box::new(write)).unwrap();
    assert_eq!(channel.peer_version(WAIT).unwrap(), shelbi_proto::RELAY_PROTOCOL_VERSION);
    assert!(matches!(channel.open("nobody"), Err(ClientError::Relay(_))));

    let stream = channel.open("short").unwrap();
    let (conn, events) = Connection::connect(Box::new(stream), None, capability::ALL).unwrap();
    drive(conn, events.into_inner());
    assert!(channel.is_reachable());
}
