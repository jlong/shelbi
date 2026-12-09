//! Holding non-urgent batches while a turn a person started is running: the
//! bridge tells its own turns (bootstrap, event wakes) from the user's, keeps a
//! non-urgent batch pending (and coalescing) through a user turn, and delivers
//! it as a quiet idle wake once that turn completes. Urgent batches, turns
//! Shelbi started, and a user turn past [`USER_TURN_HOLD_CAP`] steer as before.

use super::rejection_tests::{
    accept_initialized_as, connect_test_rpc, read_json, scanned_batch, send_json, test_bridge,
    HomeGuard, PROJECT, QUIET_USER_AGENT, THREAD_ID,
};
use super::*;

const READY: &str = "t project=demo task=t-1 backlog -> ready to_category=ready\n";
const READY_2: &str = "t project=demo task=t-2 backlog -> ready to_category=ready\n";
const REMINDER: &str = "t project=demo reminder id=r-1 text=\"check the tap PR\"\n";
const USER_TURN: &str = "user-turn";

fn notification(method: &str, params: Value) -> CodexRpcNotification {
    CodexRpcNotification {
        method: method.into(),
        params: Some(params),
    }
}

fn turn_started(turn: Value) -> CodexRpcNotification {
    notification("turn/started", json!({"threadId": THREAD_ID, "turn": turn}))
}

fn turn_completed(turn_id: &str) -> CodexRpcNotification {
    notification(
        "turn/completed",
        json!({"threadId": THREAD_ID, "turn": {"id": turn_id, "status": "completed"}}),
    )
}

/// A `thread/resume` snapshot with one turn still running.
fn snapshot_running(turn: Value) -> Value {
    json!({"thread": {"id": THREAD_ID, "status": {"type": "active"}, "turns": [turn]}})
}

fn user_message(client_id: Option<&str>) -> Value {
    match client_id {
        Some(client_id) => json!({"type": "userMessage", "clientId": client_id}),
        None => json!({"type": "userMessage"}),
    }
}

/// A fake app-server that answers each request it reads with the next of
/// `results`, then checks the bridge sends nothing more before it hangs up.
/// The caller drops the bridge before joining.
fn serve(socket_path: &Path, results: Vec<Value>) -> thread::JoinHandle<Vec<Value>> {
    let listener = UnixListener::bind(socket_path).unwrap();
    thread::spawn(move || {
        let mut socket = accept_initialized_as(&listener, QUIET_USER_AGENT);
        let mut requests = Vec::new();
        for result in results {
            let request = read_json(&mut socket);
            send_json(&mut socket, json!({"id": request["id"], "result": result}));
            requests.push(request);
        }
        assert!(
            socket.read().is_err(),
            "the bridge sent a request past {requests:#?}"
        );
        requests
    })
}

/// A bridge on an idle thread holding `batches`, then a person's turn starts.
fn bridge_in_user_turn(root: &Path, socket_path: PathBuf, batches: Vec<QueuedBatch>) -> NativeBridge {
    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        root,
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: batches.into(),
        },
        true,
    );
    bridge.project.orchestrator.awareness = AwarenessMode::Awareness;
    // The TUI's own turn: its message carries no Shelbi client id (or none yet).
    bridge.observe_all(vec![turn_started(json!({"id": USER_TURN, "items": []}))]);
    assert_eq!(bridge.runtime.phase, ThreadPhase::Active(USER_TURN.into()));
    assert!(bridge.runtime.user_turn_age(Instant::now()).is_some());
    bridge
}

#[test]
fn turns_the_bridge_starts_are_shelbis_and_others_are_the_users() {
    let now = Instant::now();
    let mut runtime = ThreadRuntime::default();
    runtime.set_phase(ThreadPhase::Idle);
    assert_eq!(runtime.user_turn_age(now), None, "idle: no turn to hold for");

    // The bootstrap or an event wake: the bridge's own turn/start.
    runtime.accept_started_turn(Some("wake-turn"));
    assert_eq!(runtime.user_turn_age(now), None);
    runtime.observe(&turn_started(json!({"id": "wake-turn"})), THREAD_ID);
    assert_eq!(runtime.user_turn_age(now), None, "its turn/started changes nothing");
    runtime.observe(&turn_completed("wake-turn"), THREAD_ID);
    assert!(runtime.shelbi_turns.is_empty(), "pruned once it completes");

    // A turn the bridge never started is the user's.
    runtime.observe(&turn_started(json!({"id": "typed", "items": []})), THREAD_ID);
    assert!(runtime.user_turn_age(now).is_some());
    // An urgent retry's turn/start joining it doesn't make it Shelbi's.
    runtime.accept_started_turn(Some("typed"));
    assert!(runtime.user_turn_age(now).is_some());
    runtime.observe(&turn_completed("typed"), THREAD_ID);

    // A turn/started that already lists a Shelbi message is Shelbi's, even
    // if the start response never arrived.
    let id = stable_message_id(PROJECT, 0, 10);
    runtime.observe(
        &turn_started(json!({"id": "lost-response", "items": [user_message(Some(&id))]})),
        THREAD_ID,
    );
    assert_eq!(runtime.user_turn_age(now), None);
    assert_eq!(runtime.phase, ThreadPhase::Active("lost-response".into()));

    // Unknown phase: nothing to hold for (and nothing is delivered then).
    runtime.set_phase(ThreadPhase::Unknown);
    assert_eq!(runtime.user_turn_age(now), None);
}

#[test]
fn a_restarted_bridge_reads_each_running_turns_origin_from_the_snapshot() {
    let now = Instant::now();
    let event_id = stable_message_id(PROJECT, 0, 10);
    let shelbi = [
        // An event wake that carried a line (an older Codex, or a steer retry).
        json!({"id": "t", "status": "inProgress", "items": [user_message(Some(&event_id))]}),
        // The bootstrap, either kind.
        json!({"id": "t", "status": "inProgress",
               "items": [user_message(Some(&bootstrap_message_id(PROJECT, THREAD_ID, 3, false)))]}),
        json!({"id": "t", "status": "inProgress",
               "items": [user_message(Some(&bootstrap_message_id(PROJECT, THREAD_ID, 3, true)))]}),
        // A quiet idle wake: empty input records no user message at all.
        json!({"id": "t", "status": "inProgress", "items": [{"type": "agentMessage"}]}),
    ];
    for turn in shelbi {
        let mut runtime = ThreadRuntime::default();
        runtime.hydrate(&snapshot_running(turn.clone()), THREAD_ID);
        assert_eq!(runtime.phase, ThreadPhase::Active("t".into()), "{turn}");
        assert_eq!(runtime.user_turn_age(now), None, "{turn}");
    }

    let user = [
        json!({"id": "t", "status": "inProgress", "items": [user_message(Some("tui-7"))]}),
        json!({"id": "t", "status": "inProgress", "items": [user_message(None)]}),
        // The user's turn that Shelbi later steered a line into is still theirs.
        json!({"id": "t", "status": "inProgress",
               "items": [user_message(None), user_message(Some(&event_id))]}),
        // A snapshot without items says nothing: hold rather than steer.
        json!({"id": "t", "status": "inProgress"}),
    ];
    for turn in user {
        let mut runtime = ThreadRuntime::default();
        runtime.hydrate(&snapshot_running(turn.clone()), THREAD_ID);
        assert!(runtime.user_turn_age(now).is_some(), "{turn}");
    }
}

#[test]
fn a_reconnect_keeps_the_origin_the_bridge_saw_live() {
    let now = Instant::now();
    // The bridge started this turn; the snapshot after a reconnect shows a
    // person's message first (they typed while it ran). It stays Shelbi's.
    let mut runtime = ThreadRuntime::default();
    runtime.set_phase(ThreadPhase::Idle);
    runtime.accept_started_turn(Some("t"));
    runtime.hydrate(
        &snapshot_running(json!({"id": "t", "status": "inProgress", "items": [user_message(None)]})),
        THREAD_ID,
    );
    assert_eq!(runtime.user_turn_age(now), None);

    // A user turn seen live stays the user's, and keeps its age.
    let mut runtime = ThreadRuntime::default();
    runtime.observe(&turn_started(json!({"id": "u", "items": []})), THREAD_ID);
    let seen = runtime.active_seen.clone().unwrap().1;
    runtime.set_phase(ThreadPhase::Unknown);
    runtime.hydrate(
        &snapshot_running(json!({"id": "u", "status": "inProgress", "items": [user_message(None)]})),
        THREAD_ID,
    );
    assert!(runtime.user_turn_age(now).is_some());
    assert_eq!(runtime.active_seen.as_ref().unwrap().1, seen, "age survives the reconnect");
}

#[test]
fn only_a_non_urgent_batch_waits_and_never_past_the_cap() {
    let ready = scanned_batch(AwarenessMode::Awareness, 0, READY);
    assert!(holds_for_user_turn(&ready, Some(Duration::ZERO)));
    assert!(holds_for_user_turn(&ready, Some(USER_TURN_HOLD_CAP - Duration::from_secs(1))));
    assert!(!holds_for_user_turn(&ready, Some(USER_TURN_HOLD_CAP)), "cap reached");
    assert!(!holds_for_user_turn(&ready, None), "idle or Shelbi's turn");
    assert_eq!(USER_TURN_HOLD_CAP, Duration::from_secs(600));

    for line in [
        REMINDER,
        "t project=demo job id=j-1 kind=command label=\"tests\" status=ok exit=0\n",
        "t project=demo job id=j-1 overdue estimate=5m elapsed=9m\n",
        "t project=demo task=t-1 overdue estimate=10m elapsed=20m workspace=alpha\n",
        "t project=demo workspace=alpha supervision=gave-up reason=crash-loop\n",
        "t question=q-1 task=t-1 project=demo kind=clarification text=\"which branch?\"\n",
    ] {
        for mode in [AwarenessMode::Awareness, AwarenessMode::Heartbeat] {
            let batch = scanned_batch(mode, 0, line);
            assert!(batch.is_urgent(), "{line}");
            assert!(!holds_for_user_turn(&batch, Some(Duration::ZERO)), "{line}");
        }
    }
    // A routine supervision line is not urgent.
    let restart = scanned_batch(
        AwarenessMode::Awareness,
        0,
        "t project=demo workspace=alpha supervision=restart reason=exit\n",
    );
    assert!(!restart.is_urgent());
}

#[test]
fn a_user_turn_holds_the_batch_coalescing_then_it_goes_out_as_a_quiet_wake() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let server = serve(&socket_path, vec![json!({"turn": {"id": "wake-turn"}})]);

    let first = scanned_batch(AwarenessMode::Awareness, 0, READY);
    let boundary = first.through;
    let mut bridge = bridge_in_user_turn(temp.path(), socket_path, vec![first]);

    // Several loop passes while the user's turn runs: nothing is sent.
    for _ in 0..3 {
        bridge.maybe_deliver_event().unwrap();
    }
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);
    assert!(!bridge.queue.batches[0].attempted);
    assert_eq!(bridge.holding_for.as_deref(), Some(USER_TURN));

    // A later batch folds into the held one, in order, one ack range.
    bridge
        .queue
        .enqueue(scanned_batch(AwarenessMode::Awareness, boundary, READY_2));
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(bridge.queue.batches.len(), 1);
    let held = bridge.queue.batches[0].clone();
    assert_eq!((held.from, held.through), (0, boundary + READY_2.len() as u64));
    let tasks: Vec<_> = held.events.iter().map(|e| e.metadata["task"].clone()).collect();
    assert_eq!(tasks, ["t-1", "t-2"]);
    assert_eq!(held.status, DeliveryStatus::Pending);

    // The user's turn completes: the very next pass wakes the idle thread.
    bridge.observe_all(vec![turn_completed(USER_TURN)]);
    assert_eq!(bridge.runtime.phase, ThreadPhase::Idle);
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(bridge.holding_for, None);
    let batch = &bridge.queue.batches[0];
    assert_eq!(batch.status, DeliveryStatus::Delivered { thread_id: THREAD_ID.into() });
    assert_eq!(batch.turn_id.as_deref(), Some("wake-turn"));
    // The wake turn is Shelbi's own: a batch behind it would steer.
    assert_eq!(bridge.runtime.user_turn_age(Instant::now()), None);

    // Acknowledged on that turn's completion, as any batch.
    bridge.observe_all(vec![turn_completed("wake-turn")]);
    assert_eq!(
        settlement(&bridge.queue.batches[0], &bridge.runtime.turns, &bridge.runtime.phase),
        Some(Settlement::Applied)
    );
    bridge.maybe_deliver_event().unwrap();

    drop(bridge);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1);
    let start = &requests[0];
    assert_eq!(start["method"], "turn/start");
    assert_eq!(start["params"]["input"], json!([]), "no user bubble");
    assert!(start["params"].get("expectedTurnId").is_none());
    assert_eq!(start["params"]["clientUserMessageId"], held.message_id);
    let events = super::rejection_tests::untrusted_events(&start["params"]["additionalContext"]);
    assert!(events.contains("task=t-1") && events.contains("task=t-2"), "{events}");
}

#[test]
fn an_urgent_batch_steers_into_the_users_turn_at_once() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let server = serve(&socket_path, vec![json!({"turnId": USER_TURN})]);

    // A held transition, then a reminder lands behind it: the catch-up folds
    // the reminder in and the whole batch goes now, in order.
    let ready = scanned_batch(AwarenessMode::Awareness, 0, READY);
    let boundary = ready.through;
    let mut bridge = bridge_in_user_turn(temp.path(), socket_path, vec![ready]);
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);
    bridge
        .queue
        .enqueue(scanned_batch(AwarenessMode::Awareness, boundary, REMINDER));
    bridge.maybe_deliver_event().unwrap();
    let batch = &bridge.queue.batches[0];
    assert_eq!(batch.status, DeliveryStatus::Delivered { thread_id: THREAD_ID.into() });
    assert_eq!(batch.turn_id.as_deref(), Some(USER_TURN));
    assert_eq!(bridge.holding_for, None);

    drop(bridge);
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["method"], "turn/steer");
    assert_eq!(requests[0]["params"]["expectedTurnId"], USER_TURN);
    let events = super::rejection_tests::untrusted_events(&requests[0]["params"]["additionalContext"]);
    assert!(events.find("task=t-1") < events.find("reminder id=r-1"), "{events}");
}

#[test]
fn a_turn_shelbi_started_is_steered_as_before() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let server = serve(&socket_path, vec![json!({"turnId": "bootstrap-turn"})]);

    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([scanned_batch(AwarenessMode::Awareness, 0, READY)]),
        },
        true,
    );
    // The bootstrap's turn/start, as `maybe_send_bootstrap` records it.
    bridge.runtime.accept_started_turn(Some("bootstrap-turn"));
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Delivered { thread_id: THREAD_ID.into() }
    );

    drop(bridge);
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["method"], "turn/steer");
    assert_eq!(requests[0]["params"]["expectedTurnId"], "bootstrap-turn");
}

#[test]
fn a_user_turn_past_the_cap_gets_the_held_batch_steered_in_once() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let server = serve(&socket_path, vec![json!({"turnId": USER_TURN})]);

    let ready = scanned_batch(AwarenessMode::Awareness, 0, READY);
    let message_id = ready.message_id.clone();
    let mut bridge = bridge_in_user_turn(temp.path(), socket_path, vec![ready]);
    let started = bridge.runtime.active_seen.as_ref().unwrap().1;

    bridge
        .maybe_deliver_event_at(started + USER_TURN_HOLD_CAP - Duration::from_secs(1))
        .unwrap();
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);

    bridge.maybe_deliver_event_at(started + USER_TURN_HOLD_CAP).unwrap();
    let batch = &bridge.queue.batches[0];
    assert_eq!(batch.status, DeliveryStatus::Delivered { thread_id: THREAD_ID.into() });
    assert_eq!(batch.turn_id.as_deref(), Some(USER_TURN));

    // Later passes, during the turn and after it ends, send nothing more:
    // the batch waits for its ack instead of going out again as a wake.
    bridge
        .maybe_deliver_event_at(started + USER_TURN_HOLD_CAP * 2)
        .unwrap();
    bridge.observe_all(vec![turn_completed(USER_TURN)]);
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(
        settlement(&bridge.queue.batches[0], &bridge.runtime.turns, &bridge.runtime.phase),
        Some(Settlement::Applied)
    );

    drop(bridge);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "turn/steer");
    assert_eq!(requests[0]["params"]["expectedTurnId"], USER_TURN);
    assert_eq!(requests[0]["params"]["clientUserMessageId"], message_id);
}
