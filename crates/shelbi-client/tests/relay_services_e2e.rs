//! End-to-end tests of the relay protocol v2 services: a [`RelayChannel`]
//! driving [`serve_relay_with`] over an in-process stdio pipe, with the far
//! daemon's `control.sock` and `hub.sock` played by test listeners. No SSH and
//! no real daemon (and nothing here reads `$SHELBI_HOME`).
//!
//! Covers the `rw-relay-services` acceptance criteria: an end-to-end round
//! trip for each service (`query`, `control`, `changes`); a v1 relay detected
//! from its hello and never sent `OpenService`; denylisted control messages
//! (and `QuitProject` for another project) refused by the relay; and the
//! `changes` service never forwarding client bytes to `hub.sock`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shelbi_client::relay::drops::{send_drop, DropEntry, DropError, DropItem, DropKind};
use shelbi_client::relay::services::subscribe_line;
use shelbi_client::relay::{DropRouter, QueryHandler, DATA_CHUNK};
use shelbi_client::{ClientError, RelayChannel, RelayServices, RelayStream, Transport};
use shelbi_core::platform::ipc::{UnixListener, UnixStream};
use shelbi_proto::control::{
    self, ClientMsg, DetachSelector, MutationError, ServerMsg, CONTROL_PROTOCOL_VERSION,
};
use shelbi_proto::{ProtoError, RelayFrame, RelayService, SessionTarget};

/// Generous bound for a reply on a loaded hub.
const DEADLINE: Duration = Duration::from_secs(10);

/// Start `serve_relay_with` over a fresh pipe (no sessions) and return a
/// channel to it.
fn start_relay(dir: &Path, services: RelayServices) -> RelayChannel {
    let (hub, relay) = UnixStream::pair().unwrap();
    let root = dir.join("sessions");
    std::fs::create_dir_all(&root).unwrap();
    let relay_read = relay.try_clone().unwrap();
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(relay_read), Box::new(relay), &root, services);
    });
    let hub_read = hub.try_clone().unwrap();
    RelayChannel::new(Box::new(hub_read), Box::new(hub)).expect("relay channel")
}

/// A relay stream split into its halves, with a bounded read.
struct Halves {
    read: Box<dyn shelbi_client::transport::ReadTimeout + Send>,
    write: Box<dyn Write + Send>,
    _shutdown: shelbi_client::transport::ShutdownHandle,
}

fn split(stream: RelayStream) -> Halves {
    let (read, write, shutdown) = Box::new(stream).split().unwrap();
    Halves {
        read,
        write,
        _shutdown: shutdown,
    }
}

// --- query -----------------------------------------------------------------

fn echo_handler() -> QueryHandler {
    Arc::new(|req: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        let mut answer = b"answer:".to_vec();
        answer.extend_from_slice(req);
        reply(answer)
    })
}

#[test]
fn query_round_trips_requests_through_the_injected_handler() {
    let dir = tempfile::tempdir().unwrap();
    let relay = start_relay(
        dir.path(),
        RelayServices {
            query: Some(echo_handler()),
            ..RelayServices::default()
        },
    );
    assert!(relay.supports_services().unwrap());

    let mut query = relay.open_query().expect("open query");
    assert_eq!(query.call(b"{\"sidebar\":1}").unwrap(), b"answer:{\"sidebar\":1}");
    assert_eq!(query.call(b"second").unwrap(), b"answer:second");

    // An answer bigger than one Data frame arrives whole, in order.
    let big: Vec<u8> = (0..(DATA_CHUNK * 2 + 123)).map(|i| (i % 251) as u8).collect();
    let answer = query.call(&big).unwrap();
    assert_eq!(&answer[..7], b"answer:");
    assert_eq!(&answer[7..], &big[..]);

    // A second stream works side by side with the first.
    let mut other = relay.open_query().expect("open second query");
    assert_eq!(other.call(b"x").unwrap(), b"answer:x");
    assert_eq!(query.call(b"y").unwrap(), b"answer:y");
}

#[test]
fn a_query_answered_twice_arrives_as_two_replies_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let handler: QueryHandler = Arc::new(|req: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        let mut early = b"early:".to_vec();
        early.extend_from_slice(req);
        reply(early);
        let mut full = b"full:".to_vec();
        full.extend_from_slice(req);
        reply(full)
    });
    let relay = start_relay(
        dir.path(),
        RelayServices {
            query: Some(handler),
            ..RelayServices::default()
        },
    );
    let mut query = relay.open_query().unwrap();
    query.send(b"a").unwrap();
    assert_eq!(query.recv().unwrap(), b"early:a");
    assert_eq!(query.recv().unwrap(), b"full:a");
    // The next request starts clean.
    query.send(b"b").unwrap();
    assert_eq!(query.recv().unwrap(), b"early:b");
    assert_eq!(query.recv().unwrap(), b"full:b");
}

#[test]
fn a_panicking_query_handler_closes_the_stream_not_the_channel() {
    let dir = tempfile::tempdir().unwrap();
    let handler: QueryHandler = Arc::new(|req: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        if req == b"boom" {
            panic!("reader blew up");
        }
        reply(req.to_vec())
    });
    let relay = start_relay(
        dir.path(),
        RelayServices {
            query: Some(handler),
            ..RelayServices::default()
        },
    );
    let mut query = relay.open_query().unwrap();
    assert!(matches!(query.call(b"boom"), Err(ClientError::UnexpectedEof)));
    assert!(relay.is_reachable());
    assert_eq!(relay.open_query().unwrap().call(b"ok").unwrap(), b"ok");
}

#[test]
fn a_service_the_relay_lacks_fails_the_open_and_keeps_the_channel() {
    let dir = tempfile::tempdir().unwrap();
    // No services configured, and a control socket nobody listens on.
    let relay = start_relay(
        dir.path(),
        RelayServices {
            control_socket: Some(dir.path().join("control.sock")),
            ..RelayServices::default()
        },
    );
    let err = relay.open_query().err().expect("no query service");
    assert!(matches!(&err, ClientError::Relay(m) if m.contains("query")), "{err:?}");
    let err = relay
        .open_service(RelayService::Control { project: "p".into() })
        .err()
        .expect("daemon not running");
    assert!(matches!(&err, ClientError::Relay(m) if m.contains("isn't running")), "{err:?}");
    let err = relay
        .open_service(RelayService::Changes { project: "p".into() })
        .err()
        .expect("no hub socket");
    assert!(matches!(&err, ClientError::Relay(m) if m.contains("changes")), "{err:?}");
    let err = relay.open_service(RelayService::Unknown).err().expect("unknown service");
    assert!(matches!(&err, ClientError::Relay(m) if m.contains("unknown")), "{err:?}");
    // The channel is still up.
    assert_eq!(relay.list_sessions().unwrap(), vec![]);
}

// --- control ---------------------------------------------------------------

/// A fake far daemon on `control.sock`: records every message it receives and
/// answers the ones the test sends through.
fn fake_daemon(path: &Path) -> Receiver<ClientMsg> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match control::decode::<ClientMsg>(&buf) {
                Ok((msg, n)) => {
                    buf.drain(..n);
                    let reply = match &msg {
                        ClientMsg::Hello { .. } => Some(ServerMsg::Hello {
                            protocol: CONTROL_PROTOCOL_VERSION,
                            daemon_version: "9.9.9".into(),
                        }),
                        ClientMsg::QuitProject { request_id, .. } => Some(ServerMsg::Done {
                            request_id: *request_id,
                            state: None,
                            id: None,
                        }),
                        ClientMsg::ListClients { request_id } => Some(ServerMsg::ClientList {
                            request_id: *request_id,
                            clients: vec![],
                        }),
                        _ => None,
                    };
                    let _ = tx.send(msg);
                    if let Some(reply) = reply {
                        conn.write_all(&control::encode(&reply).unwrap()).unwrap();
                    }
                    continue;
                }
                Err(ProtoError::Incomplete { .. }) => {}
                Err(e) => panic!("fake daemon got a bad frame: {e}"),
            }
            match conn.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    rx
}

fn read_server_msg(halves: &mut Halves, buf: &mut Vec<u8>) -> ServerMsg {
    let mut chunk = [0u8; 4096];
    loop {
        match control::decode::<ServerMsg>(buf) {
            Ok((msg, n)) => {
                buf.drain(..n);
                return msg;
            }
            Err(ProtoError::Incomplete { .. }) => {}
            Err(e) => panic!("bad control frame from the relay: {e}"),
        }
        let n = halves.read.read(&mut chunk).unwrap();
        assert!(n > 0, "control stream closed early");
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn send(halves: &mut Halves, msg: &ClientMsg) {
    halves.write.write_all(&control::encode(msg).unwrap()).unwrap();
}

fn refusal(msg: ServerMsg) -> (u64, String) {
    match msg {
        ServerMsg::Failed {
            request_id,
            error: MutationError::Backend { message },
        } => (request_id, message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn control_bridges_the_daemon_and_refuses_the_denylist() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("control.sock");
    let daemon = fake_daemon(&sock);
    let relay = start_relay(
        dir.path(),
        RelayServices {
            control_socket: Some(sock),
            ..RelayServices::default()
        },
    );
    let stream = relay
        .open_service(RelayService::Control {
            project: "mine".into(),
        })
        .expect("open control");
    let mut halves = split(stream);
    let mut buf = Vec::new();

    // The handshake goes through both ways.
    send(
        &mut halves,
        &ClientMsg::Hello {
            protocol: CONTROL_PROTOCOL_VERSION,
            client_version: "9.9.9".into(),
        },
    );
    assert!(matches!(read_server_msg(&mut halves, &mut buf), ServerMsg::Hello { .. }));

    // Each denylisted message is answered by the relay itself.
    send(&mut halves, &ClientMsg::QuitShelbi { request_id: 1 });
    let (id, why) = refusal(read_server_msg(&mut halves, &mut buf));
    assert_eq!(id, 1);
    assert!(why.contains("Quitting Shelbi"), "{why}");

    send(&mut halves, &ClientMsg::ReloadClients { request_id: 2 });
    assert_eq!(refusal(read_server_msg(&mut halves, &mut buf)).0, 2);

    send(
        &mut halves,
        &ClientMsg::DetachClients {
            request_id: 3,
            selector: DetachSelector::All,
            reason: "bye".into(),
        },
    );
    assert_eq!(refusal(read_server_msg(&mut halves, &mut buf)).0, 3);

    send(
        &mut halves,
        &ClientMsg::QuitProject {
            request_id: 4,
            project: "theirs".into(),
        },
    );
    let (id, why) = refusal(read_server_msg(&mut halves, &mut buf));
    assert_eq!(id, 4);
    assert!(why.contains("theirs"), "{why}");

    // The window's own project, and harmless requests, reach the daemon.
    send(
        &mut halves,
        &ClientMsg::QuitProject {
            request_id: 5,
            project: "mine".into(),
        },
    );
    assert_eq!(
        read_server_msg(&mut halves, &mut buf),
        ServerMsg::Done {
            request_id: 5,
            state: None,
            id: None,
        }
    );
    send(&mut halves, &ClientMsg::ListClients { request_id: 6 });
    assert!(matches!(
        read_server_msg(&mut halves, &mut buf),
        ServerMsg::ClientList { request_id: 6, .. }
    ));

    // The daemon saw exactly what was allowed through, in order.
    let seen: Vec<ClientMsg> = (0..3)
        .map(|_| daemon.recv_timeout(DEADLINE).expect("daemon message"))
        .collect();
    assert!(matches!(seen[0], ClientMsg::Hello { .. }));
    assert_eq!(
        seen[1],
        ClientMsg::QuitProject {
            request_id: 5,
            project: "mine".into()
        }
    );
    assert_eq!(seen[2], ClientMsg::ListClients { request_id: 6 });
    assert!(daemon.recv_timeout(Duration::from_millis(200)).is_err(), "nothing else reached it");
}

// --- changes ---------------------------------------------------------------

/// A fake far `hub.sock`: records every byte a connection sends until it
/// closes, and after the first line writes `lines` back.
fn fake_hub(path: &Path, lines: &'static [&'static str]) -> Receiver<Vec<u8>> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (conn, _) = listener.accept().unwrap();
        let mut write = conn.try_clone().unwrap();
        let mut reader = BufReader::new(conn);
        let mut received = Vec::new();
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        received.extend_from_slice(first.as_bytes());
        for line in lines {
            write.write_all(line.as_bytes()).unwrap();
        }
        // Everything after the subscribe line, until the relay hangs up.
        let _ = reader.read_to_end(&mut received);
        let _ = tx.send(received);
    });
    rx
}

#[test]
fn changes_forwards_hub_lines_and_never_client_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let hub_path: PathBuf = dir.path().join("hub.sock");
    let hub = fake_hub(
        &hub_path,
        &[
            "{\"project\":\"mine\",\"kind\":\"board\"}\n",
            "{\"project\":\"mine\",\"kind\":\"workspace\",\"workspace\":\"alpha\"}\n",
        ],
    );
    let relay = start_relay(
        dir.path(),
        RelayServices {
            hub_socket: Some(hub_path),
            ..RelayServices::default()
        },
    );
    let stream = relay
        .open_service(RelayService::Changes {
            project: "mine".into(),
        })
        .expect("open changes");
    let mut halves = split(stream);

    // The hub's lines come down the stream.
    let mut got = Vec::new();
    let mut chunk = [0u8; 1024];
    while got.iter().filter(|b| **b == b'\n').count() < 2 {
        let n = halves.read.read(&mut chunk).unwrap();
        assert!(n > 0, "changes stream closed early");
        got.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8(got).unwrap();
    assert!(text.contains("\"board\""), "{text}");
    assert!(text.contains("\"alpha\""), "{text}");

    // Try to inject a worker event and another subscribe through the stream.
    halves
        .write
        .write_all(b"{\"verb\":\"event\",\"project\":\"mine\",\"line\":\"workspace=x note=forged\"}\n")
        .unwrap();
    halves
        .write
        .write_all(b"{\"verb\":\"subscribe\",\"project\":\"theirs\"}\n")
        .unwrap();

    // Close the stream: the relay hangs up on hub.sock, which then reports
    // every byte it ever got. The close is sent after the writes on the same
    // ordered channel, so the relay has handled them by then.
    drop(halves);
    let received = hub.recv_timeout(DEADLINE).expect("hub connection closed");
    assert_eq!(
        String::from_utf8(received).unwrap(),
        subscribe_line("mine"),
        "hub.sock must only ever see the relay's own subscribe"
    );
    assert!(relay.is_reachable());
}

// --- old relays ------------------------------------------------------------

/// A fake v1 relay: announces version 1, records every frame it gets, and
/// answers `Open` with `OpenError` (a marker the test uses to know everything
/// sent before it has arrived).
fn fake_v1_relay() -> (RelayChannel, Arc<Mutex<Vec<RelayFrame>>>, Receiver<()>) {
    let (hub, relay) = UnixStream::pair().unwrap();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let (marker_tx, marker_rx) = channel();
    let seen = frames.clone();
    std::thread::spawn(move || {
        let mut relay = relay;
        relay
            .write_all(&RelayFrame::Hello { version: 1 }.encode().unwrap())
            .unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            while let Ok((frame, n)) = RelayFrame::decode(&buf) {
                buf.drain(..n);
                if let RelayFrame::Open { stream, .. } = &frame {
                    let reply = RelayFrame::OpenError {
                        stream: *stream,
                        error: "no such session".into(),
                    };
                    relay.write_all(&reply.encode().unwrap()).unwrap();
                    let _ = marker_tx.send(());
                }
                seen.lock().unwrap().push(frame);
            }
            match relay.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    let hub_read = hub.try_clone().unwrap();
    let channel = RelayChannel::new(Box::new(hub_read), Box::new(hub)).unwrap();
    (channel, frames, marker_rx)
}

#[test]
fn a_v1_relay_is_detected_from_its_hello_and_never_sent_open_service() {
    let (relay, frames, marker) = fake_v1_relay();
    assert_eq!(relay.peer_version(DEADLINE).unwrap(), 1);
    assert!(!relay.supports_services().unwrap());

    for service in [
        RelayService::Query,
        RelayService::Control { project: "p".into() },
        RelayService::Changes { project: "p".into() },
    ] {
        let err = relay.open_service(service).err().expect("refused locally");
        assert!(
            matches!(err, ClientError::RelayServicesUnsupported { version: 1 }),
            "{err:?}"
        );
    }
    assert!(relay.open_query().is_err());

    // Sessions still work on it, and the marker proves the relay has read
    // everything the client sent before.
    assert!(matches!(relay.open("nope"), Err(ClientError::Relay(_))));
    marker.recv_timeout(DEADLINE).expect("marker reached the fake relay");
    let frames = frames.lock().unwrap();
    assert!(
        !frames.iter().any(|f| matches!(f, RelayFrame::OpenService { .. })),
        "a v1 relay was sent OpenService: {frames:?}"
    );
    assert!(relay.is_reachable(), "the v1 relay kept the channel up");
}

// --- settings writes and drops ---------------------------------------------

#[test]
fn a_settings_write_for_another_project_is_refused_by_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("control.sock");
    let _daemon = fake_daemon(&sock);
    let relay = start_relay(
        dir.path(),
        RelayServices {
            control_socket: Some(sock),
            ..RelayServices::default()
        },
    );
    let stream = relay
        .open_service(RelayService::Control {
            project: "mine".into(),
        })
        .expect("open control");
    let mut halves = split(stream);
    let mut buf = Vec::new();
    send(
        &mut halves,
        &ClientMsg::SaveConfig(control::SaveConfigRequest {
            request_id: 7,
            project: "theirs".into(),
            surface: "workflows".into(),
            plan: serde_json::json!({}),
        }),
    );
    let (id, why) = refusal(read_server_msg(&mut halves, &mut buf));
    assert_eq!(id, 7);
    assert!(why.contains("theirs"), "{why}");
    send(
        &mut halves,
        &ClientMsg::AppRequest(control::AppRequest {
            request_id: 8,
            project: "theirs".into(),
            body: serde_json::json!({}),
        }),
    );
    assert_eq!(refusal(read_server_msg(&mut halves, &mut buf)).0, 8);
}

/// A newer window's request that this relay can't check never reaches the
/// daemon: it's answered as unknown, and the stream goes on.
#[test]
fn a_request_the_relay_doesnt_know_is_answered_and_the_stream_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("control.sock");
    let daemon = fake_daemon(&sock);
    let services = RelayServices { control_socket: Some(sock), ..RelayServices::default() };
    let relay = start_relay(dir.path(), services);
    let stream = relay.open_service(RelayService::Control { project: "mine".into() }).expect("open control");
    let mut halves = split(stream);
    let mut buf = Vec::new();
    let odd = serde_json::json!({ "Teleport": { "request_id": 9, "project": "theirs" } });
    halves.write.write_all(&control::encode(&odd).unwrap()).unwrap();
    let (id, why) = refusal(read_server_msg(&mut halves, &mut buf));
    assert_eq!((id, why.as_str()), (9, control::UNKNOWN_REQUEST));
    send(&mut halves, &ClientMsg::Hello { protocol: 99, client_version: "99.0.0".into() });
    assert!(matches!(read_server_msg(&mut halves, &mut buf), ServerMsg::Hello { .. }));
    assert!(matches!(daemon.recv_timeout(Duration::from_secs(5)).unwrap(), ClientMsg::Hello { .. }));
    assert!(daemon.try_recv().is_err(), "the daemon never saw the other");
}

/// A relay that takes drops into `dir/drops`.
fn drop_relay(dir: &Path) -> RelayChannel {
    start_relay(dir, RelayServices { drop_dir: Some(dir.join("drops")), ..RelayServices::default() })
}

fn drop_here() -> RelayService {
    RelayService::Drop { project: String::new(), target: None }
}

fn names(path: &str) -> Vec<String> {
    path.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// An entry at `path` that is a file holding what `source` does.
fn file(path: &str, source: &Path) -> DropEntry {
    let len = std::fs::metadata(source).unwrap().len();
    DropEntry { path: names(path), kind: DropKind::File { source: source.into(), len } }
}

fn folder(path: &str) -> DropEntry {
    DropEntry { path: names(path), kind: DropKind::Dir }
}

/// What a drop saved under `dir/drops`: its items' directories.
fn staged(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("drops")).map_or(0, |d| d.count())
}

#[test]
fn a_drop_saves_files_and_folders_far_side_and_answers_their_paths() {
    let dir = tempfile::tempdir().unwrap();
    let relay = drop_relay(dir.path());
    // Several times what may be on its way at once, so it goes in turns.
    let bytes: Vec<u8> = (0..DATA_CHUNK * 3 + 4096).map(|i| (i % 251) as u8).collect();
    let (big, small, empty) = (dir.path().join("big"), dir.path().join("small"), dir.path().join("none"));
    std::fs::write(&big, &bytes).unwrap();
    std::fs::write(&small, "small").unwrap();
    std::fs::write(&empty, "").unwrap();
    let mut tree = vec![folder(""), folder("sub dir"), folder("sub dir/empty"), file("sub dir/big.bin", &big)];
    tree.push(file(".env", &small));
    #[cfg(unix)]
    tree.insert(1, DropEntry { path: names("sub dir/link"), kind: DropKind::Link { to: names(".env") } });
    // Thousands of small ones: the relay's answers never pile up unread.
    tree.push(folder("many"));
    tree.extend((0..3000).map(|i| file(&format!("many/{i}"), &small)));
    let items = [
        DropItem { name: "Screen Shot.png".into(), entries: vec![file("", &big)] },
        DropItem { name: "my src".into(), entries: tree },
        DropItem { name: "Screen Shot.png".into(), entries: vec![file("", &empty)] },
    ];

    let saved = send_drop(relay.open_service(drop_here()).unwrap(), &items).unwrap();
    let saved: Vec<PathBuf> = saved.into_iter().map(PathBuf::from).collect();
    let ends: Vec<_> = saved.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
    assert_eq!(ends, ["Screen Shot.png", "my src", "Screen Shot.png"]);
    assert!(saved.iter().all(|p| p.starts_with(dir.path().join("drops"))), "{saved:?}");
    assert_ne!(saved[0], saved[2], "two of one name never meet");
    assert!(std::fs::read(&saved[0]).unwrap() == bytes);
    assert_eq!(std::fs::read(&saved[2]).unwrap(), b"");
    let src = &saved[1];
    assert!(std::fs::read(src.join("sub dir/big.bin")).unwrap() == bytes);
    assert_eq!(std::fs::read_to_string(src.join(".env")).unwrap(), "small");
    assert!(src.join("sub dir/empty").is_dir());
    assert_eq!(std::fs::read_dir(src.join("many")).unwrap().count(), 3000);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::read_to_string(src.join("sub dir/link")).unwrap(), "small");
        let private = std::fs::metadata(src.parent().unwrap()).unwrap().permissions().mode();
        assert_eq!(private & 0o777, 0o700);
    }
}

#[test]
fn a_drop_that_fails_leaves_nothing_there() {
    let dir = tempfile::tempdir().unwrap();
    let relay = drop_relay(dir.path());
    let small = dir.path().join("small");
    std::fs::write(&small, "small").unwrap();
    let send = |entries: Vec<DropEntry>| {
        let good = DropItem { name: "good".into(), entries: vec![file("", &small)] };
        let items = [good, DropItem { name: "src".into(), entries }];
        send_drop(relay.open_service(drop_here()).unwrap(), &items).unwrap_err()
    };

    // The far side won't have it.
    let climbing = send(vec![folder(""), file("../out", &small)]);
    assert!(matches!(&climbing, DropError::Far(why) if why.contains("..")), "{climbing:?}");
    assert_eq!(staged(dir.path()), 0);

    // This side can't finish it.
    let mut longer = file("a", &small);
    longer.kind = DropKind::File { source: small.clone(), len: 6 };
    let short = send(vec![folder(""), longer]);
    assert!(matches!(&short, DropError::Read { source, .. } if *source == small), "{short:?}");
    let since = std::time::Instant::now();
    while staged(dir.path()) > 0 {
        assert!(since.elapsed() < DEADLINE, "what arrived was never removed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A drop saved under `dir/drops` that nobody used for 8 days.
#[cfg(unix)]
fn old_drop(dir: &Path) -> PathBuf {
    let drop = shelbi_client::relay::services::fresh_private_dir(&dir.join("drops"), "").unwrap();
    std::fs::create_dir(drop.join("0")).unwrap();
    std::fs::write(drop.join("0/old"), "old").unwrap();
    let then = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
    let times = std::fs::FileTimes::new().set_accessed(then).set_modified(then);
    // What is in it first: a directory's own time is set last.
    for path in [drop.join("0/old"), drop.join("0"), drop.clone()] {
        std::fs::File::open(path).unwrap().set_times(times).unwrap();
    }
    drop
}

// Setting a directory's times takes special flags on Windows.
#[cfg(unix)]
#[test]
fn a_new_drop_removes_old_ones_and_one_that_cant_be_is_logged() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (old, stuck) = (old_drop(dir.path()), old_drop(dir.path()));
    let mode = |mode| std::fs::set_permissions(stuck.join("0"), std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    let (told, logged) = channel::<String>();
    let told = Mutex::new(told);
    let relay = start_relay(
        dir.path(),
        RelayServices {
            drop_dir: Some(dir.path().join("drops")),
            drop_log: Some(Arc::new(move |why| told.lock().unwrap().send(why.to_string()).unwrap())),
            ..RelayServices::default()
        },
    );
    let small = dir.path().join("small");
    std::fs::write(&small, "small").unwrap();
    let items = [DropItem { name: "new".into(), entries: vec![file("", &small)] }];

    let saved = send_drop(relay.open_service(drop_here()).unwrap(), &items).unwrap();
    // Root can remove anything.
    if !shelbi_core::platform::is_root() {
        let why = logged.recv_timeout(DEADLINE).unwrap();
        assert!(why.contains(stuck.to_str().unwrap()), "{why}");
        assert!(stuck.join("0/old").exists());
        mode(0o700);
    }
    let since = std::time::Instant::now();
    while old.exists() {
        assert!(since.elapsed() < DEADLINE, "the old drop was never removed");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read_to_string(&saved[0]).unwrap(), "small");
}

#[test]
fn a_drop_for_a_session_elsewhere_is_passed_on_to_its_machine() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let next = Arc::new(drop_relay(there.path()));
    let router: DropRouter = Arc::new(move |project, target| match target {
        SessionTarget::Workspace { workspace } if workspace == "gamma" => {
            assert_eq!(project, "p");
            Ok(Some(Box::new(next.open_service(drop_here()).unwrap()) as Box<dyn Transport>))
        }
        SessionTarget::Workspace { .. } => Err("gpu-box is off.".into()),
        _ => Ok(None),
    });
    let relay = start_relay(
        here.path(),
        RelayServices {
            drop_dir: Some(here.path().join("drops")),
            drop: Some(router),
            ..RelayServices::default()
        },
    );
    let big = here.path().join("big");
    std::fs::write(&big, vec![7u8; DATA_CHUNK * 2 + 9]).unwrap();
    let items = [DropItem { name: "big".into(), entries: vec![file("", &big)] }];
    let open = |target| relay.open_service(RelayService::Drop { project: "p".into(), target: Some(target) });
    let workspace = |ws: &str| SessionTarget::Workspace { workspace: ws.into() };

    let far = send_drop(open(workspace("gamma")).unwrap(), &items).unwrap();
    assert!(Path::new(&far[0]).starts_with(there.path()), "{far:?}");
    assert_eq!(std::fs::metadata(&far[0]).unwrap().len(), DATA_CHUNK as u64 * 2 + 9);
    assert_eq!(staged(here.path()), 0, "nothing stays on the way");

    let near = send_drop(open(SessionTarget::Orchestrator).unwrap(), &items).unwrap();
    assert!(Path::new(&near[0]).starts_with(here.path()), "{near:?}");
    let refused = open(workspace("delta")).err();
    assert!(matches!(&refused, Some(ClientError::Relay(why)) if why == "gpu-box is off."), "{refused:?}");

    // A relay with nowhere to save them says so at open.
    let bare = start_relay(here.path(), RelayServices::default());
    let err = bare.open_service(drop_here()).err();
    assert!(matches!(&err, Some(ClientError::Relay(m)) if m.contains("no place")), "{err:?}");
}

#[test]
fn put_file_names_keep_only_a_plain_base_name() {
    use shelbi_client::relay::services::put_file_name;
    assert_eq!(put_file_name("/Users/me/Desktop/shot.png"), "shot.png");
    assert_eq!(put_file_name("..\\..\\evil.txt"), "evil.txt");
    assert_eq!(put_file_name(".."), "drop");
    assert_eq!(put_file_name(".hidden"), "hidden");
    assert_eq!(put_file_name("a\nb"), "ab");
}

// --- session (the second hop) ----------------------------------------------

/// A "third machine": a relay over its own pipe whose sessions root holds one
/// session socket, `short_id`, served by the test. Returns the channel the far
/// side holds to it, the near end of its pipe (to cut it, as an SSH drop
/// does), and the session's accepted connections.
fn third_machine(dir: &Path, short_id: &str) -> (Arc<RelayChannel>, UnixStream, Receiver<UnixStream>) {
    let root = dir.join("third-sessions");
    std::fs::create_dir_all(root.join(short_id)).unwrap();
    let listener = UnixListener::bind(root.join(short_id).join("sock")).unwrap();
    let (accepted, conns) = channel();
    std::thread::spawn(move || {
        while let Ok((conn, _)) = listener.accept() {
            if accepted.send(conn).is_err() {
                return;
            }
        }
    });
    let (far, third) = UnixStream::pair().unwrap();
    let third_read = third.try_clone().unwrap();
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay(Box::new(third_read), Box::new(third), &root);
    });
    let cut = far.try_clone().unwrap();
    let far_read = far.try_clone().unwrap();
    let channel = RelayChannel::new(Box::new(far_read), Box::new(far)).unwrap();
    (Arc::new(channel), cut, conns)
}

/// Read until `buf` holds `want` bytes (or the deadline passes).
fn read_exactly(read: &mut dyn Read, want: usize) -> Vec<u8> {
    let mut buf = vec![0u8; want];
    let mut got = 0;
    while got < want {
        match read.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) => panic!("reading the session: {e}"),
        }
    }
    buf.truncate(got);
    buf
}

#[test]
fn session_bridges_a_second_hop_both_ways_and_closes_with_it() {
    use shelbi_proto::{Frame, Output, SessionTarget};
    let dir = tempfile::tempdir().unwrap();
    let (third, cut, conns) = third_machine(dir.path(), "gammaagent0");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let opener: shelbi_client::SessionOpener = {
        let (third, asked) = (third.clone(), asked.clone());
        Arc::new(move |project: &str, target: &SessionTarget| {
            asked.lock().unwrap().push((project.to_string(), target.clone()));
            let stream = third.open("gammaagent0").map_err(|e| shelbi_proto::SessionOpenError::Unreachable {
                message: e.to_string(),
            })?;
            Ok(Box::new(stream) as Box<dyn Transport>)
        })
    };
    let relay = start_relay(
        dir.path(),
        RelayServices {
            session: Some(opener),
            ..RelayServices::default()
        },
    );
    let target = SessionTarget::Workspace {
        workspace: "gamma".into(),
    };
    let stream = relay
        .open_service(RelayService::Session {
            project: "demo".into(),
            target: target.clone(),
        })
        .expect("the far side opens the second hop");
    assert_eq!(*asked.lock().unwrap(), vec![("demo".to_string(), target)]);
    let mut session = conns.recv_timeout(DEADLINE).expect("the session on the third machine is connected");
    session.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut near = split(stream);

    // Client to session, unchanged.
    near.write.write_all(b"typed").unwrap();
    near.write.flush().unwrap();
    assert_eq!(read_exactly(&mut session, 5), b"typed");

    // Session to client: whole session frames, unchanged.
    let frame = Frame::Output(Output {
        seq: 7,
        data: b"from gamma".to_vec(),
    })
    .encode()
    .unwrap();
    session.write_all(&frame).unwrap();
    assert_eq!(read_exactly(&mut *near.read, frame.len()), frame);

    // The second hop drops: the client's stream ends (EOF), the channel stays.
    cut.shutdown(std::net::Shutdown::Both).unwrap();
    let mut rest = Vec::new();
    near.read.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "{rest:?}");
    assert!(relay.is_reachable(), "only the stream closes, not the channel");
}

#[test]
fn a_session_that_cant_be_opened_says_why_and_keeps_the_channel() {
    use shelbi_proto::{SessionOpenError, SessionTarget};
    let dir = tempfile::tempdir().unwrap();
    let opener: shelbi_client::SessionOpener = Arc::new(|_: &str, target: &SessionTarget| {
        Err(match target {
            SessionTarget::Orchestrator => SessionOpenError::NoSession { exited: true },
            _ => SessionOpenError::Unreachable {
                message: "`gpu-box` is unreachable".into(),
            },
        })
    });
    let relay = start_relay(
        dir.path(),
        RelayServices {
            session: Some(opener),
            ..RelayServices::default()
        },
    );
    let open = |target: SessionTarget| {
        match relay.open_service(RelayService::Session {
            project: "demo".into(),
            target,
        }) {
            Err(ClientError::Relay(error)) => SessionOpenError::from_wire(&error),
            other => panic!("expected an open error, got {:?}", other.map(|_| ())),
        }
    };
    assert_eq!(
        open(SessionTarget::Workspace {
            workspace: "gamma".into()
        }),
        SessionOpenError::Unreachable {
            message: "`gpu-box` is unreachable".into()
        }
    );
    assert_eq!(open(SessionTarget::Orchestrator), SessionOpenError::NoSession { exited: true });
    assert!(matches!(open(SessionTarget::Unknown), SessionOpenError::Failed { .. }));
    assert!(relay.is_reachable());

    // A relay with no session service says so at open.
    let bare = start_relay(dir.path(), RelayServices::default());
    match bare.open_service(RelayService::Session {
        project: "demo".into(),
        target: SessionTarget::Orchestrator,
    }) {
        Err(ClientError::Relay(error)) => assert!(
            matches!(SessionOpenError::from_wire(&error), SessionOpenError::Failed { ref message } if message.contains("session")),
            "{error}"
        ),
        other => panic!("expected an open error, got {:?}", other.map(|_| ())),
    }
}
