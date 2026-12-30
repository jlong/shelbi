//! End-to-end tests of the relay's `simulator` service (`sim-relay`): a
//! [`RelayChannel`] driving [`serve_relay_with`] over an in-process pipe, with
//! a simulator's host played by a test socket. No SSH, no simulator, and
//! nothing here reads `$SHELBI_HOME`.
//!
//! Covers: requests answered by the injected handler, for the stream's
//! project; an attach bridged to the host, with input reaching it while
//! video is held back; video paced by what the client says it has had; and a
//! relay with no simulators saying so.
//!
//! Unix only: the fake host is a Unix socket, and simulators run on a Mac.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_client::{
    LocalTransport, QueryStream, RelayChannel, RelayServices, RelayStream, SimServices, Transport,
};
use shelbi_core::platform::ipc::UnixStream;
use shelbi_proto::sim::{
    decode, ClientMessage, Codec, HostMessage, Picture, SimFrame, SimStatus, SIM_PROTOCOL_VERSION,
};
use shelbi_proto::RelayService;

const DEADLINE: Duration = Duration::from_secs(10);

fn start_relay(services: RelayServices) -> (RelayChannel, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (hub, relay) = UnixStream::pair().unwrap();
    let root = dir.path().join("sessions");
    std::fs::create_dir_all(&root).unwrap();
    let relay_read = relay.try_clone().unwrap();
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(relay_read), Box::new(relay), &root, services);
    });
    let hub_read = hub.try_clone().unwrap();
    (RelayChannel::new(Box::new(hub_read), Box::new(hub)).expect("relay channel"), dir)
}

/// What the fake host heard, in order.
type Heard = Arc<Mutex<Vec<ClientMessage>>>;

/// A host that says hello, answers each input, and on the first watch sends
/// `pictures` pictures of `size` bytes as fast as it can, the first a
/// keyframe.
fn fake_host(pictures: usize, size: usize) -> (SimServices, Heard) {
    let heard: Heard = Arc::default();
    let keep = heard.clone();
    let host: shelbi_client::SimHost = Arc::new(move |project: &str, id: &str| {
        assert_eq!((project, id), ("demo", "s3"));
        let (ours, theirs) = StdUnixStream::pair().map_err(|e| e.to_string())?;
        let heard = keep.clone();
        std::thread::spawn(move || serve_host(ours, heard, pictures, size));
        Ok(Box::new(LocalTransport(theirs)) as Box<dyn Transport>)
    });
    let answer: shelbi_client::SimHandler = Arc::new(|project: &str, payload: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        let mut out = format!("{project}:").into_bytes();
        out.extend_from_slice(payload);
        reply(out)
    });
    (SimServices { answer, host, route: None }, heard)
}

fn serve_host(conn: StdUnixStream, heard: Heard, pictures: usize, size: usize) {
    let mut write = conn.try_clone().unwrap();
    let mut read = conn;
    let (mut buf, mut more, mut sent) = (Vec::new(), vec![0u8; 64 * 1024], false);
    let send = |w: &mut StdUnixStream, f: SimFrame| w.write_all(&f.encode().unwrap()).is_ok();
    loop {
        let n = match read.read(&mut more) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&more[..n]);
        while let Ok(Some((frame, taken))) = decode(&buf) {
            buf.drain(..taken);
            let Some(SimFrame::Client(message)) = frame else { continue };
            heard.lock().unwrap().push(message.clone());
            match message {
                ClientMessage::Hello { .. } => {
                    let status = SimStatus { id: "s3".into(), ..Default::default() };
                    send(&mut write, SimFrame::Host(HostMessage::Hello { version: SIM_PROTOCOL_VERSION, status }));
                }
                ClientMessage::Input { seq, .. } => {
                    send(&mut write, SimFrame::Host(HostMessage::Done { seq, skipped: String::new() }));
                }
                ClientMessage::Watch { .. } if !sent => {
                    sent = true;
                    let mut w = write.try_clone().unwrap();
                    std::thread::spawn(move || {
                        for n in 0..pictures {
                            let picture =
                                Picture { codec: Codec::H264, keyframe: n == 0, millis: n as u64, bytes: vec![7; size] };
                            if !send(&mut w, SimFrame::Picture(picture)) {
                                return;
                            }
                        }
                    });
                }
                _ => {}
            }
        }
    }
}

/// The client end of an attach: what it writes, and the frames it reads, on
/// a thread of its own.
struct Client {
    write: Box<dyn Write + Send>,
    frames: Receiver<SimFrame>,
    _shutdown: shelbi_client::transport::ShutdownHandle,
}

fn client(stream: RelayStream) -> Client {
    let (mut read, write, shutdown) = Box::new(stream).split().unwrap();
    let (tx, frames) = channel();
    std::thread::spawn(move || {
        let (mut buf, mut more) = (Vec::new(), vec![0u8; 64 * 1024]);
        loop {
            let n = match read.read(&mut more) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&more[..n]);
            while let Ok(Some((frame, taken))) = decode(&buf) {
                buf.drain(..taken);
                if let Some(frame) = frame {
                    if tx.send(frame).is_err() {
                        return;
                    }
                }
            }
        }
    });
    Client { write, frames, _shutdown: shutdown }
}

impl Client {
    fn send(&mut self, message: ClientMessage) {
        self.write.write_all(&SimFrame::Client(message).encode().unwrap()).unwrap();
        self.write.flush().unwrap();
    }

    fn next(&self) -> SimFrame {
        self.frames.recv_timeout(DEADLINE).expect("a frame from the host")
    }
}

fn attach(relay: &RelayChannel) -> RelayStream {
    relay
        .open_service(RelayService::Simulator { project: "demo".into(), machine: None, attach: Some("s3".into()) })
        .expect("attach")
}

#[test]
fn requests_are_answered_for_the_streams_project() {
    let (services, _) = fake_host(0, 0);
    let (relay, _dir) = start_relay(RelayServices { simulator: Some(services), ..RelayServices::default() });
    let stream = relay
        .open_service(RelayService::Simulator { project: "demo".into(), machine: None, attach: None })
        .expect("open");
    let mut query = QueryStream::new(stream).unwrap();
    assert_eq!(query.call(br#"{"op":"list"}"#).unwrap(), br#"demo:{"op":"list"}"#);
}

#[test]
fn an_attach_reaches_the_host_and_input_passes_held_back_video() {
    // Far more video than one window, and a client that never says it had
    // any: the relay holds the rest back, yet input still gets through.
    let (services, heard) = fake_host(400, 16 * 1024);
    let (relay, _dir) = start_relay(RelayServices { simulator: Some(services), ..RelayServices::default() });
    let mut c = client(attach(&relay));
    c.send(ClientMessage::Hello { version: SIM_PROTOCOL_VERSION, client: "test".into() });
    assert!(matches!(c.next(), SimFrame::Host(HostMessage::Hello { .. })));
    c.send(ClientMessage::Watch { scale: 1.0 });
    // Let the host send everything it has.
    std::thread::sleep(Duration::from_millis(500));
    let mut video = 0usize;
    while let Ok(frame) = c.frames.recv_timeout(Duration::from_millis(200)) {
        if let SimFrame::Picture(p) = frame {
            video += p.bytes.len();
        }
    }
    assert!(video > 0, "the first pictures come");
    assert!(video <= 256 * 1024, "unacknowledged video is held to a window: {video} bytes came");
    let asked = Instant::now();
    c.send(ClientMessage::Input { seq: 9, input: shelbi_proto::sim::SimInput::Text { text: "a".into() } });
    loop {
        match c.next() {
            SimFrame::Host(HostMessage::Done { seq: 9, .. }) => break,
            _ => continue,
        }
    }
    assert!(asked.elapsed() < Duration::from_secs(2), "input waited {:?}", asked.elapsed());
    let heard = heard.lock().unwrap();
    assert!(heard.iter().any(|m| matches!(m, ClientMessage::Input { seq: 9, .. })));
}

#[test]
fn video_keeps_coming_while_the_client_says_what_it_had() {
    let (services, heard) = fake_host(200, 16 * 1024);
    let (relay, _dir) = start_relay(RelayServices { simulator: Some(services), ..RelayServices::default() });
    let mut c = client(attach(&relay));
    c.send(ClientMessage::Hello { version: SIM_PROTOCOL_VERSION, client: "test".into() });
    c.send(ClientMessage::Watch { scale: 1.0 });
    let mut pictures = 0u64;
    let until = Instant::now() + DEADLINE;
    while Instant::now() < until {
        let Ok(frame) = c.frames.recv_timeout(Duration::from_millis(500)) else { break };
        if let SimFrame::Picture(_) = frame {
            pictures += 1;
            c.send(ClientMessage::Seen { pictures });
        }
    }
    assert!(pictures > 30, "an answering client keeps getting pictures: {pictures}");
    // What the client says it had is the relay's; the host never hears it.
    assert!(!heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Seen { .. })));
}

#[test]
fn a_relay_without_simulators_says_so() {
    let (relay, _dir) = start_relay(RelayServices::default());
    let refused = relay
        .open_service(RelayService::Simulator { project: "demo".into(), machine: None, attach: Some("s3".into()) })
        .map(|_| ())
        .unwrap_err();
    assert!(refused.to_string().contains("doesn't run simulators"), "{refused}");
}

#[test]
fn a_machine_that_never_answers_runs_out_of_time() {
    // The relay is there and answers its pings, but the request never gets
    // its answer: the hub's poll loop and a quit go on without it.
    let (mut services, _) = fake_host(0, 0);
    services.answer = Arc::new(|_: &str, _: &[u8], _: &mut dyn FnMut(Vec<u8>)| {
        std::thread::sleep(Duration::from_secs(60));
    });
    let (relay, _dir) = start_relay(RelayServices { simulator: Some(services), ..RelayServices::default() });
    let relay = relay.answer_within(Duration::from_millis(200));
    let stream = relay
        .open_service(RelayService::Simulator { project: "demo".into(), machine: None, attach: None })
        .expect("open");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut query = QueryStream::new(stream).unwrap();
        let _ = tx.send(query.call_within(br#"{"op":"list"}"#, Duration::from_millis(200)).map(|_| ()));
    });
    let answer = rx.recv_timeout(DEADLINE).expect("the call gives up");
    assert!(matches!(answer, Err(shelbi_client::ClientError::NoReply(_))), "{answer:?}");
}
