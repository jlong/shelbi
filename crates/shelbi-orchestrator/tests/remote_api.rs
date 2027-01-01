//! The remote API between sides that know different things: the hub's end
//! (`shelbi_orchestrator::remote_api::serve`) and the real client
//! (`shelbi_client::RemoteClient`), over in-memory pipes, with a pretend
//! board behind the hub.

mod remote_api_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use remote_api_support::*;
use shelbi_client::{CallError, RemoteEvent, RemoteOpenError};
use shelbi_orchestrator::remote_api::FeaturePolicy;
use shelbi_remote_api::features::*;
use shelbi_remote_api::*;

const WAIT: Duration = Duration::from_secs(10);

fn answered(answer: &Answer) -> bool {
    !matches!(answer, Answer::Unknown)
}

#[test]
fn two_versions_with_the_same_features_work_together_fully() {
    let backend = FakeBackend::new();
    let config = hub("0.19.0", ALL, Arc::default(), None);
    let (client, _events) = connect(config, backend.clone(), None, hello("0.27.3", ALL)).unwrap();
    assert_eq!(client.welcome().shelbi_version, "0.19.0");
    assert_eq!(client.agreement().available().count(), ALL.len(), "every feature agreed");
    for call in every_call(&backend).into_iter().chain(later_calls(&FakeBackend::new())) {
        // `later_calls` names a fresh board's revisions: line this one up.
        let call = match call {
            Call::Accept { project, id, head, .. } => Call::Accept { expected: backend.revision(&id), project, id, head },
            Call::Start { project, id, workspace, .. } => {
                Call::Start { expected: backend.revision(&id), project, id, workspace }
            }
            call => call,
        };
        let answer = client.call(call.clone()).unwrap_or_else(|e| panic!("{call:?}: {e}"));
        assert!(answered(&answer), "{call:?}");
    }
    assert_eq!(backend.calls().len(), 16);
}

#[test]
fn a_client_that_knows_less_than_the_hub_works() {
    // An older app: a few reads and one write. The hub knows more, including
    // a feature newer than this build.
    let backend = FakeBackend::new();
    let mut known: Vec<&str> = ALL.to_vec();
    known.push("teleport.start");
    let config = hub("0.31.0", &known, Arc::default(), None);
    let ours = [BOARD_READ, ISSUE_READ, ISSUES_MOVE];
    let (client, _events) = connect(config, backend.clone(), None, hello("0.19.0", &ours)).unwrap();
    let agreement = client.agreement();
    assert_eq!(agreement.available().collect::<Vec<_>>(), [BOARD_READ, ISSUE_READ, ISSUES_MOVE]);

    let Answer::Board(board) = client.call(Call::Board { project: PROJECT.into() }).unwrap() else { panic!() };
    let card = board.columns.iter().flat_map(|c| &c.issues).find(|c| c.id == "web-3").unwrap().clone();
    let moved = client
        .call(Call::Move { project: PROJECT.into(), id: card.id, to: "todo".into(), expected: card.revision })
        .unwrap();
    assert!(matches!(moved, Answer::Written { revision: Some(r) } if r.status == "todo"));
    // What it never said it has, it can't use, and the hub isn't asked.
    let err = client.call(Call::Jobs { project: PROJECT.into() }).unwrap_err();
    assert!(matches!(err, CallError::Missing(_)), "{err:?}");
    assert_eq!(backend.calls().len(), 2);
}

#[test]
fn a_client_that_knows_more_than_the_hub_works() {
    // An older hub: no diff, no Zen, no change notes. The app knows them all,
    // and a plugin's feature, and one from the future.
    let backend = FakeBackend::new();
    let older: Vec<&str> = ALL.iter().copied().filter(|f| ![REVIEW_DIFF, ZEN_SET, CHANGES_NOTIFY].contains(f)).collect();
    let config = hub("0.19.0", &older, Arc::default(), None);
    let mut ours: Vec<String> = ALL.iter().map(|f| f.to_string()).collect();
    ours.push(plugin_feature("lint", "run"));
    ours.push("teleport.start".into());
    let ours: Vec<&str> = ours.iter().map(String::as_str).collect();
    let (client, _events) = connect(config, backend.clone(), None, hello("0.30.0", &ours)).unwrap();

    for call in every_call(&backend) {
        let feature = call.feature().unwrap();
        match client.call(call.clone()) {
            Ok(answer) => assert!(answered(&answer) && older.contains(&feature), "{call:?}"),
            Err(CallError::Missing(missing)) => {
                assert!(!older.contains(&feature), "{call:?} should have worked");
                assert_eq!(missing.reason, Missing::Unsupported);
                assert_eq!(
                    missing.explain(),
                    "Shelbi on devbox (0.19.0) can't do this yet. Update Shelbi on devbox to use it."
                );
            }
            Err(e) => panic!("{call:?}: {e}"),
        }
    }
    let missing = client.agreement().missing(&plugin_feature("lint", "run")).unwrap();
    assert_eq!(missing.reason, Missing::Unsupported);
    assert!(backend.calls().iter().all(|c| !matches!(c, Call::ReviewDiff { .. } | Call::SetZen { .. })));
}

#[test]
fn a_feature_taken_away_leaves_the_rest_working_and_says_why() {
    // Each of the three reasons, one feature each.
    let policy = Arc::new(Mutex::new(FeaturePolicy {
        turned_off: [REVIEW_DIFF.to_string()].into(),
        not_allowed: [REVIEW_ACCEPT.to_string()].into(),
        unsettled: None,
    }));
    let without_zen: Vec<&str> = ALL.iter().copied().filter(|f| *f != ZEN_SET).collect();
    let backend = FakeBackend::new();
    let config = hub("0.19.0", &without_zen, policy, Some("phone"));
    let (client, _events) = connect(config, backend.clone(), None, hello("0.19.0", ALL)).unwrap();

    let why = |call: Call| match client.call(call) {
        Err(CallError::Missing(m)) => (m.reason, m.explain()),
        other => panic!("{other:?}"),
    };
    let rev = backend.revision("web-1");
    assert_eq!(
        why(Call::ReviewDiff { project: PROJECT.into(), id: "web-1".into() }),
        (Missing::TurnedOff, "This is turned off in Shelbi on devbox.".into())
    );
    assert_eq!(
        why(Call::Accept { project: PROJECT.into(), id: "web-1".into(), head: backend.head("web-1"), expected: rev }),
        (Missing::NotAllowed, "This device isn't allowed to do this on devbox.".into())
    );
    assert_eq!(why(Call::SetZen { project: PROJECT.into(), to: ZenState::On, expected: ZenState::Off }).0, Missing::Unsupported);

    // Everything else still works.
    for call in every_call(&backend) {
        if matches!(call, Call::ReviewDiff { .. } | Call::SetZen { .. }) {
            continue;
        }
        assert!(answered(&client.call(call.clone()).unwrap_or_else(|e| panic!("{call:?}: {e}"))));
    }
}

#[test]
fn the_hub_refuses_a_feature_it_didnt_list_or_this_device_may_not_use() {
    let policy = Arc::new(Mutex::new(FeaturePolicy {
        turned_off: [REVIEW_DIFF.to_string()].into(),
        not_allowed: [ZEN_SET.to_string()].into(),
        unsettled: None,
    }));
    let without_jobs: Vec<&str> = ALL.iter().copied().filter(|f| *f != JOBS_LIST).collect();
    let backend = FakeBackend::new();
    let (client, _events) =
        connect(hub("0.19.0", &without_jobs, policy, Some("phone")), backend.clone(), None, hello("0.19.0", ALL))
            .unwrap();
    // The client skips its own check: the hub checks for itself.
    let refused = |call: Call| match client.call_unchecked(call) {
        Err(CallError::Remote(e)) => e,
        other => panic!("{other:?}"),
    };
    let e = refused(Call::Jobs { project: PROJECT.into() });
    assert_eq!((e.kind, e.missing.unwrap().reason), (ErrorKind::FeatureMissing, Missing::Unsupported));
    let e = refused(Call::ReviewDiff { project: PROJECT.into(), id: "web-1".into() });
    assert_eq!(e.missing.unwrap().reason, Missing::TurnedOff);
    let e = refused(Call::SetZen { project: PROJECT.into(), to: ZenState::On, expected: ZenState::Off });
    assert_eq!(e.missing.unwrap().reason, Missing::NotAllowed);
    assert!(backend.calls().is_empty(), "nothing refused reached the backend");

    // A feature the client didn't say it has isn't answered either.
    let (client, _events) =
        connect(plain_hub(), backend.clone(), None, hello("0.19.0", &[BOARD_READ])).unwrap();
    let Err(CallError::Remote(e)) = client.call_unchecked(Call::Projects) else { panic!() };
    assert_eq!(e.kind, ErrorKind::BadRequest);
    assert!(backend.calls().is_empty());
}

#[test]
fn a_list_that_changes_while_connected_reaches_the_client() {
    let policy = Arc::new(Mutex::new(FeaturePolicy::default()));
    let backend = FakeBackend::new();
    let (client, events) =
        connect(hub("0.19.0", ALL, policy.clone(), None), backend, None, hello("0.19.0", ALL)).unwrap();
    assert!(client.has(ZEN_SET));

    policy.lock().unwrap().turned_off.insert(ZEN_SET.into());
    assert_eq!(events.recv_timeout(WAIT).unwrap(), RemoteEvent::Features);
    assert_eq!(client.agreement().missing(ZEN_SET).unwrap().reason, Missing::TurnedOff);
    let err = client.call(Call::SetZen { project: PROJECT.into(), to: ZenState::On, expected: ZenState::Off }).unwrap_err();
    assert!(matches!(err, CallError::Missing(_)));

    // And back on.
    policy.lock().unwrap().turned_off.clear();
    assert_eq!(events.recv_timeout(WAIT).unwrap(), RemoteEvent::Features);
    assert!(client.has(ZEN_SET));
    assert!(client.call(Call::SetZen { project: PROJECT.into(), to: ZenState::On, expected: ZenState::Off }).is_ok());
}

#[test]
fn sides_that_share_no_protocol_are_told_which_to_update() {
    let mut newer = hello("9.0.0", ALL);
    newer.protocols = vec![7, 8];
    let Err(RemoteOpenError::Refused(r)) = connect(plain_hub(), FakeBackend::new(), None, newer) else { panic!() };
    assert_eq!(r.update, Update::Hub);
    assert!(r.message.contains("Update Shelbi on devbox"), "{}", r.message);

    let mut older = hello("0.0.1", ALL);
    older.protocols = vec![0];
    let Err(RemoteOpenError::Refused(r)) = connect(plain_hub(), FakeBackend::new(), None, older) else { panic!() };
    assert_eq!(r.update, Update::Client);
    assert!(r.message.contains("Update the app"), "{}", r.message);
}

#[test]
fn a_stale_write_is_refused_with_a_reason_a_person_understands() {
    let backend = FakeBackend::new();
    let (client, _events) = connect(plain_hub(), backend.clone(), None, hello("0.19.0", ALL)).unwrap();
    let seen = backend.revision("web-2");
    // Someone else moves it first.
    client
        .call(Call::Move { project: PROJECT.into(), id: "web-2".into(), to: "review".into(), expected: seen.clone() })
        .unwrap();
    let Err(CallError::Remote(e)) =
        client.call(Call::Move { project: PROJECT.into(), id: "web-2".into(), to: "done".into(), expected: seen })
    else {
        panic!()
    };
    assert_eq!(e.kind, ErrorKind::Stale);
    assert_eq!(
        e.message,
        "web-2 moved to review since you last looked (you saw it in in-progress). Nothing was changed: refresh and try again."
    );
    assert_eq!(backend.state.lock().unwrap().issues["web-2"].status, "review", "nothing was changed");

    // Zen is off; this client saw it on and asks for paused.
    let Err(CallError::Remote(e)) =
        client.call(Call::SetZen { project: PROJECT.into(), to: ZenState::Paused, expected: ZenState::On })
    else {
        panic!()
    };
    assert_eq!(e.kind, ErrorKind::Stale);
    assert!(e.message.contains("Nothing was changed"));

    // An accept of a branch that moved since it was reviewed.
    let reviewed = backend.head("web-1");
    backend.state.lock().unwrap().issues.get_mut("web-1").unwrap().head = "f".repeat(40);
    let Err(CallError::Remote(e)) = client.call(Call::Accept {
        project: PROJECT.into(),
        id: "web-1".into(),
        head: reviewed,
        expected: backend.revision("web-1"),
    }) else {
        panic!()
    };
    assert_eq!(e.kind, ErrorKind::Stale);
    assert!(e.message.starts_with("web-1 has new commits since you reviewed it"), "{}", e.message);
    assert_eq!(backend.state.lock().unwrap().issues["web-1"].status, "review", "nothing was merged");

    // An edit over text that changed since it was read.
    let Err(CallError::Remote(e)) = client.call(Call::Edit {
        project: PROJECT.into(),
        id: "web-3".into(),
        title: None,
        body: Some("Mine.".into()),
        expect_title: None,
        expect_body: Some("What I read.".into()),
        expected: backend.revision("web-3"),
    }) else {
        panic!()
    };
    assert_eq!(e.kind, ErrorKind::Stale);
}

#[test]
fn what_a_remote_window_may_not_do_is_refused_here_too() {
    let backend = FakeBackend::new();
    let (client, _events) =
        connect(plain_hub(), backend.clone(), Some(PROJECT), hello("0.19.0", ALL)).unwrap();
    assert_eq!(client.welcome().project.as_deref(), Some(PROJECT));
    let refused = |call: Call| match client.call(call) {
        Err(CallError::Remote(e)) => e.kind,
        other => panic!("{other:?}"),
    };
    // Another project, or the whole machine.
    assert_eq!(refused(Call::Board { project: "theirs".into() }), ErrorKind::NotAllowed);
    assert_eq!(refused(Call::SetZen { project: "theirs".into(), to: ZenState::On, expected: ZenState::Off }), ErrorKind::NotAllowed);
    assert_eq!(refused(Call::Projects), ErrorKind::NotAllowed);
    assert_eq!(refused(Call::NeedsYou { project: None }), ErrorKind::NotAllowed);
    assert!(client.call(Call::Board { project: PROJECT.into() }).is_ok(), "its own project is fine");

    // Quitting Shelbi or detaching everyone isn't a method at all.
    let raw = serve_raw(plain_hub(), backend.clone(), Some(PROJECT));
    raw.send(r#"{"type":"hello","protocols":[1],"features":["board.read"]}"#);
    assert!(matches!(raw.next(), HubMessage::Welcome(_)));
    for (id, method) in [(1, "quit_shelbi"), (2, "detach_clients"), (3, "quit_project")] {
        raw.send(&format!(r#"{{"type":"request","id":{id},"call":{{"method":"{method}","all":true}}}}"#));
        let HubMessage::Reply(reply) = raw.next() else { panic!() };
        assert_eq!(reply.id, id);
        assert_eq!(reply.error.unwrap().kind, ErrorKind::UnknownMethod);
    }
    assert_eq!(backend.calls(), [Call::Board { project: PROJECT.into() }]);
}

#[test]
fn change_notes_reach_a_client_that_has_them_and_only_its_own_project() {
    let backend = FakeBackend::new();
    let (_client, events) =
        connect(plain_hub(), backend.clone(), Some(PROJECT), hello("0.19.0", ALL)).unwrap();
    // The hub starts watching once the welcome is out.
    std::thread::sleep(Duration::from_millis(100));
    let note = |project: &str| ChangeNote { project: Some(project.into()), topics: vec![Topic::Board] };
    backend.change(note("theirs"));
    backend.change(note(PROJECT));
    assert_eq!(events.recv_timeout(WAIT).unwrap(), RemoteEvent::Changed(note(PROJECT)));

    // A client without `changes.notify` is sent none.
    let (_quiet, quiet_events) = connect(plain_hub(), backend.clone(), None, hello("0.19.0", &[BOARD_READ])).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    backend.change(note(PROJECT));
    assert!(quiet_events.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn unknown_messages_are_ignored_and_the_connection_carries_on() {
    let raw = serve_raw(plain_hub(), FakeBackend::new(), None);
    raw.send(r#"{"type":"hello","protocols":[1,5],"features":["projects.list"],"mood":"good"}"#);
    let HubMessage::Welcome(w) = raw.next() else { panic!() };
    assert_eq!(w.protocol, 1);
    raw.send(r#"{"type":"wave","at":"you"}"#);
    raw.send(r#"{"type":"request","id":9,"call":{"method":"projects","sort":"recent"}}"#);
    let HubMessage::Reply(reply) = raw.next() else { panic!() };
    assert_eq!(reply.id, 9);
    assert!(matches!(reply.ok.as_deref(), Some(Answer::Projects { .. })));
}

/// A real relay serving the remote API over a socket pair, and the client's
/// channel to it.
fn through_relay(remote: Option<shelbi_client::RemoteHandler>) -> shelbi_client::RelayChannel {
    use shelbi_core::platform::ipc::UnixStream;
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let services = shelbi_client::RelayServices { remote, ..Default::default() };
    let root = std::env::temp_dir().join(format!("remote-api-{}-no-sessions", std::process::id()));
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
    });
    let near_read = near.try_clone().unwrap();
    shelbi_client::RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap()
}

#[test]
fn the_remote_service_works_through_a_real_relay() {
    let backend = FakeBackend::new();
    let served = backend.clone();
    let handler: shelbi_client::RemoteHandler = Arc::new(move |conn| {
        let backend: Arc<dyn shelbi_orchestrator::remote_api::RemoteBackend> = Arc::new(served.clone());
        shelbi_orchestrator::remote_api::serve(conn, plain_hub(), backend)
    });
    let relay = through_relay(Some(handler));
    let (client, events) =
        shelbi_client::RemoteClient::open(&relay, Some(PROJECT), hello("0.19.0", ALL)).unwrap();
    assert_eq!(client.welcome().machine, "devbox");
    let Answer::ReviewDiff(diff) =
        client.call(Call::ReviewDiff { project: PROJECT.into(), id: "web-1".into() }).unwrap()
    else {
        panic!()
    };
    assert_eq!(diff.files[0].hunks[0].lines.len(), 3);
    std::thread::sleep(Duration::from_millis(100));
    let note = ChangeNote { project: Some(PROJECT.into()), topics: vec![Topic::Jobs] };
    backend.change(note.clone());
    assert_eq!(events.recv_timeout(WAIT).unwrap(), RemoteEvent::Changed(note));

    // A relay without the service says so plainly; it isn't a hub too old.
    let bare = through_relay(None);
    let err = shelbi_client::RemoteClient::open(&bare, None, hello("0.19.0", ALL)).unwrap_err();
    assert!(matches!(err, RemoteOpenError::Relay(_)), "{err:?}");
}

#[test]
fn a_reply_past_the_limit_is_cut_short_or_refused_never_lost() {
    let backend = FakeBackend::new();
    backend.state.lock().unwrap().diff_files = 60;
    let mut config = plain_hub();
    config.max_message = 4_000;
    let (client, _events) = connect(config, backend.clone(), None, hello("0.19.0", ALL)).unwrap();

    // A diff too large to send whole comes cut short, and says so.
    let Answer::ReviewDiff(diff) =
        client.call(Call::ReviewDiff { project: PROJECT.into(), id: "web-1".into() }).unwrap()
    else {
        panic!()
    };
    assert!(!diff.files.is_empty() && diff.files.len() < 60, "{} files", diff.files.len());
    assert_eq!(diff.files.len() + diff.omitted.len(), 60, "every file is sent or named");
    assert_eq!(diff.files[0].file.path, "src/find.rs", "files are left off the end");
    let note = diff.note.unwrap();
    assert!(note.starts_with("This diff is too large to send whole:"), "{note}");
    assert!(serde_json::to_vec(&HubMessage::Reply(Reply::ok(1, Answer::ReviewDiff(ReviewDiff::default())))).unwrap().len() < 4_000);

    // Anything else that large is an error at once, not a wait.
    let mut tiny = plain_hub();
    tiny.max_message = 200;
    let (client, _events) = connect(tiny, backend, None, hello("0.19.0", ALL)).unwrap();
    let started = std::time::Instant::now();
    let Err(CallError::Remote(e)) = client.call(Call::Board { project: PROJECT.into() }) else { panic!() };
    assert_eq!(e.kind, ErrorKind::TooLarge);
    assert!(e.message.starts_with("Shelbi's answer is too large to send"), "{}", e.message);
    assert!(started.elapsed() < WAIT);
}

#[test]
fn a_known_method_with_bad_arguments_is_a_bad_request() {
    let raw = serve_raw(plain_hub(), FakeBackend::new(), None);
    raw.send(&format!(r#"{{"type":"hello","protocols":[1],"features":{}}}"#, serde_json::to_string(ALL).unwrap()));
    assert!(matches!(raw.next(), HubMessage::Welcome(_)));
    raw.send(r#"{"type":"request","id":1,"call":{"method":"board"}}"#);
    let HubMessage::Reply(reply) = raw.next() else { panic!() };
    let e = reply.error.unwrap();
    assert_eq!(e.kind, ErrorKind::BadRequest);
    assert!(e.message.contains("`board`") && e.message.contains("project"), "{}", e.message);
    raw.send(r#"{"type":"request","id":2,"call":{"method":"set_zen","project":"web","to":true}}"#);
    let HubMessage::Reply(reply) = raw.next() else { panic!() };
    assert_eq!(reply.error.unwrap().kind, ErrorKind::BadRequest);
    raw.send(r#"{"type":"request","id":3,"call":{"method":"teleport","to":[1,2]}}"#);
    let HubMessage::Reply(reply) = raw.next() else { panic!() };
    assert_eq!(reply.error.unwrap().kind, ErrorKind::UnknownMethod);
}

#[test]
fn a_policy_that_cant_be_read_offers_nothing_and_says_why() {
    let policy = Arc::new(Mutex::new(FeaturePolicy::unsettled("remote.yaml doesn't read: line 3")));
    let backend = FakeBackend::new();
    let (client, events) =
        connect(hub("0.19.0", ALL, policy.clone(), Some("phone")), backend.clone(), None, hello("0.19.0", ALL))
            .unwrap();
    assert_eq!(client.welcome().notice.as_deref(), Some("remote.yaml doesn't read: line 3"));
    assert_eq!(client.agreement().available().count(), 0);
    let Err(CallError::Missing(m)) = client.call(Call::Board { project: PROJECT.into() }) else { panic!() };
    assert_eq!(m.reason, Missing::Unsettled);
    let Err(CallError::Remote(e)) = client.call_unchecked(Call::Board { project: PROJECT.into() }) else { panic!() };
    assert_eq!(e.missing.unwrap().reason, Missing::Unsettled, "the hub refuses it too");
    assert!(backend.calls().is_empty());

    // Fixed: the list comes back, and the notice goes.
    *policy.lock().unwrap() = FeaturePolicy::default();
    assert_eq!(events.recv_timeout(WAIT).unwrap(), RemoteEvent::Features);
    assert!(client.has(BOARD_READ));
    assert_eq!(client.agreement().notice, None);
}
