//! The current remote API client against what every release's hub answered
//! (`crates/shelbi-remote-api/recorded/<release>/`, and `current/` for this
//! build). A pretend hub replays one folder's messages to the real
//! [`RemoteClient`]: each must still read, agree and answer, and hold every
//! value it was recorded with once encoded again (`replay::lost`): every
//! field has a default, so a renamed one would otherwise read as empty. A
//! change that breaks an older hub's answers fails here before it ships.
//!
//! Also here: a hub too old to have the remote API at all, named with the
//! version it needs.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

use shelbi_client_core::{RelayChannel, RemoteClient, RemoteOpenError};
use shelbi_proto::{RelayFrame, UNKNOWN_SERVICE};
use shelbi_remote_api::features::{ALL, BOARD_READ, ZEN_SET};
use shelbi_remote_api::*;
use shelbi_client_core::RemoteEvent;

/// One direction of an in-memory pipe.
struct PipeRead {
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for PipeRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pending.is_empty() {
            match self.rx.recv() {
                Ok(bytes) => self.pending = bytes,
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.pending.len());
        out[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

struct PipeWrite(Sender<Vec<u8>>);

impl Write for PipeWrite {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.send(bytes.to_vec()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn pipe() -> (PipeWrite, PipeRead) {
    let (tx, rx) = channel();
    (PipeWrite(tx), PipeRead { rx, pending: Vec::new() })
}

fn recorded_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shelbi-remote-api/recorded")
}

/// One release's recording, by file name.
fn load(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap()))
        .collect()
}

/// A hub that says the recorded welcome, then answers each request with the
/// recorded reply for its method.
fn replaying_hub(recording: BTreeMap<String, String>) -> (PipeRead, PipeWrite) {
    let (to_client, client_reads) = pipe();
    let (client_writes, mut from_client) = pipe();
    std::thread::spawn(move || {
        let mut to_client = to_client;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut said_welcome = false;
        loop {
            while let Some(payload) = take_frame(&mut buf).unwrap() {
                let message: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                let answer = if !said_welcome {
                    said_welcome = true;
                    recording["welcome.json"].clone()
                } else {
                    let method = message["call"]["method"].as_str().unwrap();
                    let mut reply: serde_json::Value =
                        serde_json::from_str(&recording[&format!("reply.{method}.json")]).unwrap();
                    reply["id"] = message["id"].clone();
                    reply.to_string()
                };
                let mut framed = (answer.len() as u32).to_be_bytes().to_vec();
                framed.extend_from_slice(answer.as_bytes());
                if to_client.write_all(&framed).is_err() {
                    return;
                }
            }
            match from_client.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    (client_reads, client_writes)
}

/// Fail `release`'s `name` when this build, reading `recorded` and encoding
/// it again as `again`, lost any of it.
fn kept(release: &str, name: &str, recorded: &str, again: serde_json::Value) {
    let recorded: serde_json::Value = serde_json::from_str(recorded).unwrap();
    if let Some(lost) = replay::lost(&recorded, &again) {
        panic!("{release}: {name}: the current client loses {lost}");
    }
}

/// A call of `method`: the one the release recorded, or one the current
/// client makes for a release from before requests were recorded.
fn call_for(recording: &BTreeMap<String, String>, method: &str) -> Call {
    if let Some(text) = recording.get(&format!("request.{method}.json")) {
        if let ClientMessage::Request(request) = decode(text.as_bytes()).unwrap() {
            return request.call;
        }
    }
    made_call(method)
}

/// A call of `method`, as the current client makes it.
fn made_call(method: &str) -> Call {
    let p = || "web".to_string();
    let rev = IssueRevision::default;
    match method {
        "machine_summary" => Call::MachineSummary,
        "projects" => Call::Projects,
        "needs_you" => Call::NeedsYou { project: None },
        "board" => Call::Board { project: p() },
        "issue" => Call::Issue { project: p(), id: "web-2".into() },
        "sessions" => Call::Sessions { project: p() },
        "jobs" => Call::Jobs { project: p() },
        "review" => Call::Review { project: p(), id: "web-1".into() },
        "review_diff" => Call::ReviewDiff { project: p(), id: "web-1".into() },
        "move" => Call::Move { project: p(), id: "web-3".into(), to: "todo".into(), expected: rev() },
        "accept" => Call::Accept { project: p(), id: "web-1".into(), head: String::new(), expected: rev() },
        "send_back" => Call::SendBack { project: p(), id: "web-1".into(), reason: "r".into(), expected: rev() },
        "add" => Call::Add { project: p(), title: "t".into(), body: None, status: None, workflow: None, top: false },
        "edit" => Call::Edit {
            project: p(),
            id: "web-2".into(),
            title: Some("t".into()),
            body: None,
            expect_title: Some("s".into()),
            expect_body: None,
            expected: rev(),
        },
        "start" => Call::Start { project: p(), id: "web-3".into(), workspace: None, expected: rev() },
        "set_zen" => Call::SetZen { project: p(), to: ZenState::On, expected: ZenState::Off },
        other => panic!("a recorded method the current client can't make: {other}"),
    }
}

fn replay(dir: &Path) {
    let release = dir.file_name().unwrap().to_string_lossy().into_owned();
    let recording = load(dir);
    let welcome: HubMessage = decode(recording["welcome.json"].as_bytes()).unwrap();
    kept(&release, "welcome.json", &recording["welcome.json"], serde_json::to_value(&welcome).unwrap());
    let HubMessage::Welcome(welcome) = welcome else { panic!("{release}: welcome.json isn't a welcome") };

    let (read, write) = replaying_hub(recording.clone());
    let hello = ClientHello::new("recorded replay", env!("CARGO_PKG_VERSION"), ALL);
    let (client, _events) = RemoteClient::connect(Box::new(read), Box::new(write), hello)
        .unwrap_or_else(|e| panic!("{release}: {e:?}"));
    let agreement = client.agreement();
    for feature in welcome.features.iter().filter(|f| f.missing.is_none() && ALL.contains(&f.name.as_str())) {
        assert!(agreement.has(&feature.name), "{release}: {} not agreed", feature.name);
    }

    for name in recording.keys() {
        if let Some(method) = name.strip_prefix("reply.").and_then(|n| n.strip_suffix(".json")) {
            let call = call_for(&recording, method);
            let answer = client.call(call).unwrap_or_else(|e| panic!("{release}: {method}: {e}"));
            assert!(!matches!(answer, Answer::Unknown), "{release}: {method}'s answer didn't read");
            let recorded: serde_json::Value = serde_json::from_str(&recording[name]).unwrap();
            kept(&release, name, &recorded["ok"].to_string(), serde_json::to_value(&answer).unwrap());
        }
        if name.starts_with("error.") {
            let message: HubMessage = decode(recording[name].as_bytes()).unwrap();
            kept(&release, name, &recording[name], serde_json::to_value(&message).unwrap());
            let HubMessage::Reply(reply) = message else { panic!("{release}: {name} isn't a reply") };
            let error = reply.into_result().unwrap_err();
            assert_ne!(error.kind, ErrorKind::Other, "{release}: {name}");
            assert!(!error.message.is_empty(), "{release}: {name}");
            if error.kind == ErrorKind::FeatureMissing {
                assert!(error.missing.is_some_and(|m| m.reason != Missing::Other), "{release}: {name}");
            }
        }
    }

    for name in ["features.json", "changed.json", "refused.json", "welcome.unsettled.json"] {
        if let Some(text) = recording.get(name) {
            let message: HubMessage = decode(text.as_bytes()).unwrap();
            kept(&release, name, text, serde_json::to_value(&message).unwrap());
        }
    }
    if let Some(text) = recording.get("welcome.unsettled.json") {
        let HubMessage::Welcome(w) = decode(text.as_bytes()).unwrap() else { panic!("{release}") };
        assert!(w.notice.is_some(), "{release}: an unsettled hub says why");
        assert!(w.features.iter().all(|f| f.missing == Some(Missing::Unsettled)), "{release}");
    }
    if let Some(text) = recording.get("features.json") {
        let HubMessage::Features { features, .. } = decode(text.as_bytes()).unwrap() else { panic!("{release}") };
        let mut agreement = client.agreement();
        assert!(agreement.update(&features), "{release}: a changed list changes the agreement");
        assert!(features.iter().all(|f| f.missing != Some(Missing::Other)), "{release}");
    }
    if let Some(text) = recording.get("changed.json") {
        let HubMessage::Changed(note) = decode(text.as_bytes()).unwrap() else { panic!("{release}") };
        assert!(!note.topics.contains(&Topic::Other), "{release}");
    }
    if let Some(text) = recording.get("refused.json") {
        let HubMessage::Refused(refusal) = decode(text.as_bytes()).unwrap() else { panic!("{release}") };
        assert_ne!(refusal.update, Update::Other, "{release}");
        assert!(!refusal.message.is_empty(), "{release}");
    }
}

#[test]
fn every_releases_recorded_answers_read_with_the_current_client() {
    let mut releases: Vec<PathBuf> = std::fs::read_dir(recorded_root())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    releases.sort();
    assert!(releases.iter().any(|p| p.ends_with("current")), "the current build's recording is kept");
    for dir in releases {
        replay(&dir);
    }
}

/// A relay of an older Shelbi: its hello says `version`, and it answers any
/// service with `UNKNOWN_SERVICE` (what every relay before the remote API
/// says to `remote`).
fn older_relay(version: u16) -> RelayChannel {
    let (to_client, client_reads) = pipe();
    let (client_writes, mut from_client) = pipe();
    std::thread::spawn(move || {
        let mut to_client = to_client;
        let send = |w: &mut PipeWrite, f: RelayFrame| w.write_all(&f.encode().unwrap());
        let _ = send(&mut to_client, RelayFrame::Hello { version });
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            while let Ok((frame, used)) = RelayFrame::decode(&buf) {
                buf.drain(..used);
                let reply = match frame {
                    RelayFrame::OpenService { stream, .. } => RelayFrame::OpenError {
                        stream,
                        error: UNKNOWN_SERVICE.into(),
                    },
                    RelayFrame::Ping => RelayFrame::Pong,
                    _ => continue,
                };
                if send(&mut to_client, reply).is_err() {
                    return;
                }
            }
            match from_client.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    RelayChannel::new(Box::new(client_reads), Box::new(client_writes)).unwrap()
}

#[test]
fn an_older_hub_without_the_service_is_named_with_the_version_it_needs() {
    for version in [1, 4] {
        let relay = older_relay(version);
        let hello = ClientHello::new("t", "0.19.0", ALL);
        let err = RemoteClient::open(&relay, None, hello).unwrap_err();
        assert!(matches!(err, RemoteOpenError::HubTooOld { needs } if needs == FIRST_SHELBI_VERSION), "{err:?}");
        assert_eq!(
            err.explain("devbox"),
            format!("Shelbi on devbox needs {FIRST_SHELBI_VERSION} or later for this. Update Shelbi on devbox.")
        );
    }
}

/// A hub that welcomes with `zen.set` turned off and, at once, sends its list
/// again with it on: the list a client reads right after the welcome.
#[test]
fn a_list_sent_right_after_the_welcome_is_followed() {
    let (to_client, client_reads) = pipe();
    let (client_writes, mut from_client) = pipe();
    std::thread::spawn(move || {
        let mut to_client = to_client;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while take_frame(&mut buf).unwrap().is_none() {
            match from_client.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let welcome = HubMessage::Welcome(Welcome {
            protocol: 1,
            machine: "devbox".into(),
            features: vec![HubFeature::available(BOARD_READ), HubFeature::missing(ZEN_SET, Missing::TurnedOff)],
            ..Welcome::default()
        });
        let again = HubMessage::Features {
            features: vec![HubFeature::available(BOARD_READ), HubFeature::available(ZEN_SET)],
            notice: None,
        };
        // Both in one write: the client's reader has them before `connect`
        // has even seen the welcome.
        let mut bytes = encode(&welcome).unwrap();
        bytes.extend(encode(&again).unwrap());
        let _ = to_client.write_all(&bytes);
        // Hold the stream open until the client goes.
        let _ = from_client.read(&mut chunk);
    });
    let hello = ClientHello::new("t", "0.19.0", &[BOARD_READ, ZEN_SET]);
    let (client, events) = RemoteClient::connect(Box::new(client_reads), Box::new(client_writes), hello).unwrap();
    assert_eq!(events.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), RemoteEvent::Features);
    assert!(client.has(ZEN_SET), "the list after the welcome wasn't overwritten by it");
}
