//! Records what this build's hub answers on the remote API, into
//! `crates/shelbi-remote-api/recorded/current/`: the welcome, one reply per
//! method, a changed feature list, a change note, a refusal and the errors a
//! client has to read; and what this build's client sends, the hello and one
//! request per method. Each release keeps a copy under its version
//! (`scripts/release/record-remote-api.sh`). `shelbi-client-core`'s
//! `remote_recorded` test reads every copy's answers with the current client,
//! and [`every_releases_recorded_requests_read_with_the_current_hub`] here
//! sends every copy's requests to the current hub: once the app is in a store,
//! an older phone talks to newer hubs.
//!
//! This test fails when the recording is out of date. Record again with:
//!
//! ```sh
//! SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_api_recorded
//! ```
//!
//! An added field or method changes `current/` and nothing else. A change to
//! an older release's folder is never right: it means an old client would
//! read this build differently.

mod remote_api_support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use remote_api_support::*;
use shelbi_orchestrator::remote_api::FeaturePolicy;
use shelbi_remote_api::features::*;
use shelbi_remote_api::*;

fn folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shelbi-remote-api/recorded/current")
}

fn method_of(call: &Call) -> String {
    serde_json::to_value(call).unwrap()["method"].as_str().unwrap().to_string()
}

fn request(id: u64, call: &Call) -> String {
    serde_json::to_string(&ClientMessage::Request(Request { id, call: call.clone() })).unwrap()
}

fn pretty<T: serde::Serialize>(message: &T) -> String {
    serde_json::to_string_pretty(message).unwrap() + "\n"
}

fn hello_json() -> String {
    pretty(&ClientMessage::Hello(ClientHello::new("recorded client", "0.19.0", ALL)))
}

/// Every message the recording holds, by file name.
fn record() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let all = serde_json::to_string(ALL).unwrap();

    // The welcome, and a reply to each method.
    let backend = FakeBackend::new();
    let raw = serve_raw(plain_hub(), backend.clone(), None);
    out.insert("hello.json".into(), hello_json());
    raw.send(&hello_json());
    out.insert("welcome.json".into(), pretty(&raw.next()));
    let mut id = 0;
    let mut ask = |raw: &Raw, call: &Call| {
        id += 1;
        raw.send(&request(id, call));
        let mut reply = raw.next();
        if let HubMessage::Reply(r) = &mut reply {
            r.id = 0;
        }
        reply
    };
    for call in every_call(&backend) {
        let request = ClientMessage::Request(Request { id: 1, call: call.clone() });
        out.insert(format!("request.{}.json", method_of(&call)), pretty(&request));
        let reply = ask(&raw, &call);
        out.insert(format!("reply.{}.json", method_of(&call)), pretty(&reply));
    }
    let fresh = FakeBackend::new();
    let later = serve_raw(plain_hub(), fresh.clone(), None);
    later.send(&format!(r#"{{"type":"hello","protocols":[1],"features":{all}}}"#));
    later.next();
    for call in later_calls(&fresh) {
        let request = ClientMessage::Request(Request { id: 1, call: call.clone() });
        out.insert(format!("request.{}.json", method_of(&call)), pretty(&request));
        let reply = ask(&later, &call);
        out.insert(format!("reply.{}.json", method_of(&call)), pretty(&reply));
    }

    // The errors a client reads.
    let stale = Call::Move {
        project: PROJECT.into(),
        id: "web-2".into(),
        to: "done".into(),
        expected: IssueRevision { status: "backlog".into(), updated_at: "2027-01-01T00:00:00+00:00".into() },
    };
    out.insert("error.stale.json".into(), pretty(&ask(&raw, &stale)));
    raw.send(r#"{"type":"request","id":0,"call":{"method":"quit_shelbi"}}"#);
    out.insert("error.unknown_method.json".into(), pretty(&raw.next()));
    raw.send(r#"{"type":"request","id":0,"call":{"method":"board"}}"#);
    out.insert("error.bad_request.json".into(), pretty(&raw.next()));
    let mut tiny = plain_hub();
    tiny.max_message = 200;
    let small = serve_raw(tiny, FakeBackend::new(), None);
    small.send(&hello_json());
    small.next();
    out.insert("error.too_large.json".into(), pretty(&ask(&small, &Call::Board { project: PROJECT.into() })));
    let broken = Arc::new(Mutex::new(FeaturePolicy::unsettled("remote.yaml doesn't read: line 3")));
    let unsettled = serve_raw(hub(env!("CARGO_PKG_VERSION"), ALL, broken, Some("phone")), FakeBackend::new(), None);
    unsettled.send(&hello_json());
    out.insert("welcome.unsettled.json".into(), pretty(&unsettled.next()));
    out.insert("error.unsettled.json".into(), pretty(&ask(&unsettled, &Call::Board { project: PROJECT.into() })));

    let policy = Arc::new(Mutex::new(FeaturePolicy {
        turned_off: [REVIEW_DIFF.to_string()].into(),
        not_allowed: [ZEN_SET.to_string()].into(),
        unsettled: None,
    }));
    let limited = serve_raw(hub(env!("CARGO_PKG_VERSION"), ALL, policy.clone(), Some("phone")), FakeBackend::new(), Some(PROJECT));
    limited.send(&format!(r#"{{"type":"hello","protocols":[1],"features":{all}}}"#));
    limited.next();
    let diff = Call::ReviewDiff { project: PROJECT.into(), id: "web-1".into() };
    out.insert("error.turned_off.json".into(), pretty(&ask(&limited, &diff)));
    let zen = Call::SetZen { project: PROJECT.into(), to: ZenState::On, expected: ZenState::Off };
    out.insert("error.not_allowed.json".into(), pretty(&ask(&limited, &zen)));
    out.insert("error.other_project.json".into(), pretty(&ask(&limited, &Call::Board { project: "theirs".into() })));

    // The list again, once the policy changes.
    policy.lock().unwrap().turned_off.insert(JOBS_LIST.into());
    out.insert("features.json".into(), pretty(&limited.next()));

    // A change note.
    out.insert(
        "changed.json".into(),
        pretty(&HubMessage::Changed(ChangeNote {
            project: Some(PROJECT.into()),
            topics: vec![Topic::Board, Topic::Sessions],
        })),
    );

    // A refusal: a client from a protocol this hub doesn't speak.
    let refusing = serve_raw(plain_hub(), FakeBackend::new(), None);
    refusing.send(r#"{"type":"hello","protocols":[99],"features":[]}"#);
    out.insert("refused.json".into(), pretty(&refusing.next()));
    out
}

#[test]
fn the_recorded_answers_of_this_build_are_current() {
    let dir = folder();
    let recorded = record();
    if std::env::var_os("SHELBI_RECORD_REMOTE").is_some() {
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in &recorded {
            std::fs::write(dir.join(name), text).unwrap();
        }
        return;
    }
    let again = "SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_api_recorded";
    let on_disk: BTreeMap<String, String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|_| panic!("no recording at {}: record it with `{again}`", dir.display()))
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&path).unwrap())
        })
        .collect();
    for (name, text) in &recorded {
        assert_eq!(
            on_disk.get(name),
            Some(text),
            "recorded/current/{name} is out of date: record it again with `{again}`"
        );
    }
    let extra: Vec<&String> = on_disk.keys().filter(|name| !recorded.contains_key(*name)).collect();
    assert!(extra.is_empty(), "recorded/current has files this build no longer records: {extra:?} (`{again}`)");
}

fn releases() -> Vec<PathBuf> {
    let mut releases: Vec<PathBuf> = std::fs::read_dir(folder().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    releases.sort();
    releases
}

/// Every release's recorded hello and requests, as this build's hub reads
/// them: each still decodes to what it said (nothing lost, `replay::lost`),
/// and the hub answers it, not refusing it as a method it doesn't know or
/// arguments it can't read.
#[test]
fn every_releases_recorded_requests_read_with_the_current_hub() {
    for dir in releases() {
        let release = dir.file_name().unwrap().to_string_lossy().into_owned();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let Some(hello) = read("hello.json") else {
            continue; // Recorded before requests were.
        };
        let decoded: ClientMessage = decode(hello.as_bytes()).unwrap();
        let recorded: serde_json::Value = serde_json::from_str(&hello).unwrap();
        assert_eq!(replay::lost(&recorded, &serde_json::to_value(&decoded).unwrap()), None, "{release}: hello");

        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("request."))
            .collect();
        names.sort();
        assert!(!names.is_empty(), "{release}: a hello but no requests");
        for name in names {
            let text = read(&name).unwrap();
            let method = name.trim_start_matches("request.").trim_end_matches(".json");
            let decoded: ClientMessage = decode(text.as_bytes()).unwrap_or_else(|e| panic!("{release}: {name}: {e}"));
            let ClientMessage::Request(request) = &decoded else { panic!("{release}: {name} isn't a request") };
            assert_eq!(method_of(&request.call), method, "{release}: {name} reads as another method");
            let recorded: serde_json::Value = serde_json::from_str(&text).unwrap();
            if let Some(lost) = replay::lost(&recorded, &serde_json::to_value(&decoded).unwrap()) {
                panic!("{release}: {name}: this hub loses {lost}");
            }

            // And the hub answers it: a fresh board each time, as recorded.
            let raw = serve_raw(plain_hub(), FakeBackend::new(), None);
            raw.send(&hello);
            assert!(matches!(raw.next(), HubMessage::Welcome(_)), "{release}");
            raw.send(&text);
            let HubMessage::Reply(reply) = raw.next() else { panic!("{release}: {name}") };
            if let Some(e) = reply.error {
                assert!(
                    !matches!(e.kind, ErrorKind::UnknownMethod | ErrorKind::BadRequest | ErrorKind::FeatureMissing),
                    "{release}: {name}: {e:?}"
                );
            }
        }
    }
}
