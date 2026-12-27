use super::*;

use std::ffi::OsString;

pub(super) const PROJECT: &str = "demo";
pub(super) const THREAD_ID: &str = "thread-1";

pub(super) struct HomeGuard {
    previous: Option<OsString>,
}

impl HomeGuard {
    pub(super) fn install(root: &Path) -> Self {
        let previous = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", root);
        fs::create_dir_all(shelbi_state::project_dir(PROJECT).unwrap()).unwrap();
        Self { previous }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => std::env::set_var("SHELBI_HOME", previous),
            None => std::env::remove_var("SHELBI_HOME"),
        }
    }
}

fn test_project() -> Project {
    Project { session: Default::default(),
        name: PROJECT.into(),
        label: None,
        display_name: None,
        default_branch: "main".into(),
        default_workflow: None,
        config_mode: None,
        orchestrator: shelbi_core::OrchestratorSpec::new("codex"),
        agent_runners: BTreeMap::new(),
        github_url: None,
        workspace_poll_interval_secs: 5,
        github_reconcile_interval_secs: 900,
        workspace_permissions_mode: Some("auto".into()),
        workspace_settings_template: None,
        zen: shelbi_core::ZenConfig::default(),
        heartbeat: shelbi_core::HeartbeatConfig::default(),
        git: shelbi_core::GitConfig::default(),
        review: shelbi_core::ReviewConfig::default(),
        repo: "/tmp/demo".into(),
        machines: Vec::new(),
        editor: None,
        workspaces: Vec::new(),
        runners: Default::default(),
        agents: Default::default(),
        issue_tracker: Default::default(),
        disk: shelbi_core::DiskConfig::default(),
        detected_shapes: Vec::new(),
        releases: None,
        docs: None,
        changelog: None,
        icon: None,
    }
}

fn queued_batch(from: u64, through: u64) -> QueuedBatch {
    QueuedBatch::new(
        PROJECT,
        from,
        through,
        vec![NormalizedEvent {
            cursor: through,
            offset: from,
            timestamp: Some("t".into()),
            kind: "task_transition".into(),
            raw: format!("t project={PROJECT} task=x a -> b to_category=ready"),
            metadata: BTreeMap::from([
                ("project".into(), PROJECT.into()),
                ("task".into(), "x".into()),
            ]),
        }],
    )
}

fn sleeping_child() -> Child {
    Command::new(shelbi_core::platform::posix_shell())
        .args(["-c", "exec sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

pub(super) fn test_bridge(
    root: &Path,
    socket_path: PathBuf,
    rpc: CodexRpcClient,
    phase: ThreadPhase,
    queue: DurableQueue,
    bootstrap_sent: bool,
) -> NativeBridge {
    let queue_path = root.join("event-queue.json");
    queue.save(&queue_path).unwrap();
    let (_event_tx, events) = mpsc::channel();
    let mut runtime = ThreadRuntime::default();
    // A running turn here is one the bridge started (it steers as before);
    // the user-turn hold tests clear it from `shelbi_turns` themselves.
    if let ThreadPhase::Active(turn_id) = &phase {
        runtime.shelbi_turns.insert(turn_id.clone());
    }
    runtime.set_phase(phase);
    NativeBridge {
        project: test_project(),
        workdir: root.to_path_buf(),
        socket_path: socket_path.clone(),
        server: AppServerProcess {
            child: sleeping_child(),
            socket_path,
        },
        tui_relay: TuiRelay {
            socket_path: root.join("unused-relay.sock"),
            events,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        },
        tui: sleeping_child(),
        transport: EventTransport::for_user_agent(rpc.user_agent()),
        rpc: Some(rpc),
        thread_id: THREAD_ID.into(),
        developer_instructions: "owned developer instructions".into(),
        runtime,
        queue,
        queue_path,
        tui_ready: true,
        tui_ready_deadline: Instant::now() + TUI_READY_TIMEOUT,
        protocol_unsupported: false,
        bootstrap_sent,
        bootstrap_prompt: crate::orch_bootstrap_prompt_base(PROJECT),
        bootstrap_blocked_generation: None,
        bootstrap_retry_not_before: Instant::now(),
        bootstrap_message_id: format!("shelbi-bootstrap/{THREAD_ID}/1"),
        blocked_generation: None,
        awaiting_nonsteerable_completion: None,
        holding_for: None,
        retry_not_before: Instant::now(),
        next_scan: Instant::now() + Duration::from_secs(60),
        next_reconnect: Instant::now(),
    }
}

pub(super) fn read_json(socket: &mut WebSocket<UnixStream>) -> Value {
    let Message::Text(text) = socket.read().unwrap() else {
        panic!("expected JSON text frame");
    };
    serde_json::from_str(text.as_str()).unwrap()
}

pub(super) fn send_json(socket: &mut WebSocket<UnixStream>, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .unwrap();
}

/// The `userAgent` the fake app-server reports: a Codex new enough for the
/// quiet `additionalContext` transport.
pub(super) const QUIET_USER_AGENT: &str = "wake-rejection-test/0.174.0 (Mac OS 26.6.2; arm64)";
/// One too old for it, which selects the inject-and-wake fallback.
pub(super) const OLD_USER_AGENT: &str = "wake-rejection-test/0.173.2 (Mac OS 26.6.2; arm64)";

fn accept_initialized(listener: &UnixListener) -> WebSocket<UnixStream> {
    accept_initialized_as(listener, QUIET_USER_AGENT)
}

pub(super) fn accept_initialized_as(
    listener: &UnixListener,
    user_agent: &str,
) -> WebSocket<UnixStream> {
    let stream = shelbi_core::platform::ipc::accept_within(listener, crate::TEST_WAIT).unwrap();
    let mut socket = accept(stream).unwrap();
    let initialize = read_json(&mut socket);
    assert_eq!(initialize["method"], "initialize");
    send_json(
        &mut socket,
        json!({"id": initialize["id"], "result": {"userAgent": user_agent}}),
    );
    assert_eq!(read_json(&mut socket), json!({"method": "initialized"}));
    socket
}

fn send_idle_resume(socket: &mut WebSocket<UnixStream>, expected_method: &str) {
    let resume = read_json(socket);
    assert_eq!(resume["method"], expected_method);
    assert_eq!(resume["params"]["threadId"], THREAD_ID);
    assert_eq!(
        resume["params"]["developerInstructions"],
        "owned developer instructions"
    );
    send_json(
        socket,
        json!({
            "id": resume["id"],
            "result": {
                "thread": {
                    "id": THREAD_ID,
                    "status": {"type": "idle"},
                    "turns": []
                }
            }
        }),
    );
}

#[test]
fn native_first_launch_sends_contextual_prompt_with_stable_message_id() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = match UnixListener::bind(&socket_path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("skipping: sandbox does not permit Unix sockets");
            return;
        }
        Err(error) => panic!("bind test socket: {error}"),
    };
    let (release_tx, release_rx) = mpsc::channel();

    let server = thread::spawn(move || {
        let mut socket = accept_initialized(&listener);
        let start = read_json(&mut socket);
        assert_eq!(start["method"], "turn/start");
        assert_eq!(
            start["params"]["clientUserMessageId"],
            "shelbi-first-launch/demo/thread-1"
        );
        // A resumed thread may still hold the last batch's sticky context.
        assert_eq!(start["params"]["additionalContext"], json!({}));
        let prompt = start["params"]["input"][0]["text"].as_str().unwrap();
        assert!(prompt.contains("[SHELBI_FIRST_PROJECT_GREETING]"));
        assert!(prompt.contains("Welcome to demo"));
        assert!(prompt.contains("write it up as a task and dispatch it"));
        send_json(
            &mut socket,
            json!({"id": start["id"], "result": {"turn": {"id": "first-opening"}}}),
        );
        release_rx
            .recv_timeout(RPC_TIMEOUT)
            .expect("client should release the fixture socket");
    });

    let rpc = CodexRpcClient::connect(
        &socket_path,
        "wake-rejection-test",
        env!("CARGO_PKG_VERSION"),
        RPC_TIMEOUT,
    )
    .unwrap();
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::new(),
        },
        false,
    );
    bridge.bootstrap_prompt = crate::orchestrator_bootstrap_prompt(
        PROJECT,
        Path::new("/tmp/demo"),
        true,
        crate::EventDelivery::SelfDrain,
    );
    bridge.bootstrap_message_id = bootstrap_message_id(PROJECT, THREAD_ID, 7, true);

    bridge.maybe_send_bootstrap().unwrap();
    release_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(
        bridge.bootstrap_sent,
        "bootstrap was not sent: rpc_connected={} phase={:?} generation={} blocked={:?} \
         awaiting_nonsteerable={:?}",
        bridge.rpc.is_some(),
        bridge.runtime.phase,
        bridge.runtime.generation,
        bridge.bootstrap_blocked_generation,
        bridge.awaiting_nonsteerable_completion,
    );
    assert_eq!(
        bridge.runtime.phase,
        ThreadPhase::Active("first-opening".into())
    );
}

#[test]
fn bootstrap_rejection_without_notification_rehydrates_and_retries_exact_thread() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let (release_tx, release_rx) = mpsc::channel();

    let server = thread::spawn(move || {
        let mut first = accept_initialized(&listener);
        let start = read_json(&mut first);
        assert_eq!(start["method"], "turn/start");
        assert_eq!(start["params"]["threadId"], THREAD_ID);
        assert_eq!(
            start["params"]["input"][0]["text"],
            crate::orch_bootstrap_prompt_base(PROJECT)
        );
        assert!(!start["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("SHELBI_FIRST_PROJECT_GREETING"));
        send_json(
            &mut first,
            json!({
                "id": start["id"],
                "error": {"code": -32600, "message": "thread is busy"}
            }),
        );

        let mut second = accept_initialized(&listener);
        send_idle_resume(&mut second, "thread/resume");
        let retry = read_json(&mut second);
        assert_eq!(retry["method"], "turn/start");
        assert_eq!(retry["params"]["threadId"], THREAD_ID);
        assert_eq!(
            retry["params"]["clientUserMessageId"],
            format!("shelbi-bootstrap/{THREAD_ID}/1")
        );
        send_json(
            &mut second,
            json!({"id": retry["id"], "result": {"turn": {"id": "bootstrap-retry"}}}),
        );
        let _ = release_rx.recv();
    });

    let rpc = CodexRpcClient::connect(
        &socket_path,
        "wake-rejection-test",
        env!("CARGO_PKG_VERSION"),
        RPC_TIMEOUT,
    )
    .unwrap();
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::new(),
        },
        false,
    );

    bridge.maybe_send_bootstrap().unwrap();
    assert!(bridge.rpc.is_none());
    assert!(!bridge.bootstrap_sent);
    assert_eq!(
        bridge.bootstrap_blocked_generation,
        Some(bridge.runtime.generation)
    );

    bridge.next_reconnect = Instant::now();
    bridge.maybe_reconnect();
    assert!(bridge.rpc.is_some());
    assert_eq!(bridge.runtime.phase, ThreadPhase::Idle);
    assert_eq!(bridge.bootstrap_blocked_generation, None);

    bridge.maybe_send_bootstrap().unwrap();
    assert!(bridge.bootstrap_sent);
    assert_eq!(
        bridge.runtime.phase,
        ThreadPhase::Active("bootstrap-retry".into())
    );
    release_tx.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn stale_steer_rejection_without_notification_rehydrates_idle_and_flushes_oldest() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let oldest = queued_batch(4, 42);
    let oldest_id = oldest.message_id.clone();
    // Already handed to Codex once (say to a thread that went away), so a
    // catch-up never folds it into the oldest batch: the two stay FIFO.
    let mut newer = queued_batch(42, 84);
    newer.attempted = true;
    let (release_tx, release_rx) = mpsc::channel();

    let expected_oldest_id = oldest_id.clone();
    let server = thread::spawn(move || {
        let mut first = accept_initialized(&listener);
        let steer = read_json(&mut first);
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["threadId"], THREAD_ID);
        assert_eq!(steer["params"]["expectedTurnId"], "stale-turn");
        assert_eq!(steer["params"]["clientUserMessageId"], expected_oldest_id);
        send_json(
            &mut first,
            json!({
                "id": steer["id"],
                "error": {"code": -32600, "message": "expected turn id is stale"}
            }),
        );

        let mut second = accept_initialized(&listener);
        send_idle_resume(&mut second, "thread/resume");
        let retry = read_json(&mut second);
        assert_eq!(retry["method"], "turn/start");
        assert_eq!(retry["params"]["threadId"], THREAD_ID);
        assert!(retry["params"].get("expectedTurnId").is_none());
        assert_eq!(retry["params"]["clientUserMessageId"], expected_oldest_id);
        send_json(
            &mut second,
            json!({"id": retry["id"], "result": {"turn": {"id": "event-retry"}}}),
        );
        let _ = release_rx.recv();
    });

    let rpc = CodexRpcClient::connect(
        &socket_path,
        "wake-rejection-test",
        env!("CARGO_PKG_VERSION"),
        RPC_TIMEOUT,
    )
    .unwrap();
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Active("stale-turn".into()),
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([oldest, newer]),
        },
        true,
    );

    bridge.maybe_deliver_event().unwrap();
    assert!(bridge.rpc.is_none());
    assert_eq!(bridge.queue.next_pending(), Some(0));
    assert_eq!(bridge.blocked_generation, Some(bridge.runtime.generation));

    bridge.next_reconnect = Instant::now();
    bridge.maybe_reconnect();
    assert!(bridge.rpc.is_some());
    assert_eq!(bridge.runtime.phase, ThreadPhase::Idle);
    assert_eq!(bridge.blocked_generation, None);

    bridge.maybe_deliver_event().unwrap();
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Delivered {
            thread_id: THREAD_ID.into()
        }
    );
    assert_eq!(bridge.queue.batches[0].message_id, oldest_id);
    assert_eq!(bridge.queue.batches[1].status, DeliveryStatus::Pending);
    assert_eq!(
        bridge.runtime.phase,
        ThreadPhase::Active("event-retry".into())
    );
    release_tx.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn nonsteerable_rejection_ignores_stale_completion_then_flushes_fifo_after_cursor_advance() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let oldest = queued_batch(4, 42);
    let oldest_id = oldest.message_id.clone();
    // Already handed to Codex once (say to a thread that went away), so a
    // catch-up never folds it into the oldest batch: the two stay FIFO.
    let mut newer = queued_batch(42, 84);
    newer.attempted = true;
    let newer_id = newer.message_id.clone();
    let (no_retry_tx, no_retry_rx) = mpsc::channel();
    let (first_completion_tx, first_completion_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let expected_oldest_id = oldest_id.clone();
    let expected_newer_id = newer_id.clone();
    let server = thread::spawn(move || {
        let mut first = accept_initialized(&listener);
        let start = read_json(&mut first);
        assert_eq!(start["method"], "turn/start");
        assert_eq!(
            start["params"]["clientUserMessageId"],
            expected_oldest_id
        );
        // A completion for the turn that lost the idle race can already be
        // queued ahead of the review turn's start. It must not clear a gate
        // whose rejected turn id is not known yet.
        send_json(
            &mut first,
            json!({
                "method": "turn/completed",
                "params": {
                    "threadId": THREAD_ID,
                    "turn": {"id": "preceding-turn", "status": "completed", "items": []}
                }
            }),
        );
        // This queued start must bind the authoritative review id to the gate,
        // not advance a generic generation gate and authorize another request.
        send_json(
            &mut first,
            json!({
                "method": "turn/started",
                "params": {
                    "threadId": THREAD_ID,
                    "turn": {"id": "review-turn", "status": "inProgress", "items": []}
                }
            }),
        );
        send_json(
            &mut first,
            json!({
                "id": start["id"],
                "error": {
                    "code": -32602,
                    "message": "active turn cannot accept steering",
                    "data": {
                        "codexErrorInfo": {
                            "activeTurnNotSteerable": {"turnKind": "review"}
                        }
                    }
                }
            }),
        );

        let mut second = accept_initialized(&listener);
        let resume = read_json(&mut second);
        assert_eq!(resume["method"], "thread/resume");
        send_json(
            &mut second,
            json!({
                "id": resume["id"],
                "result": {
                    "thread": {
                        "id": THREAD_ID,
                        "status": {"type": "active"},
                        "turns": [{
                            "id": "review-turn",
                            "status": "inProgress",
                            "items": []
                        }]
                    }
                }
            }),
        );

        second
            .get_mut()
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        match second.read() {
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            other => panic!("non-steerable turn was retried before completion: {other:?}"),
        }
        second
            .get_mut()
            .set_read_timeout(Some(RPC_TIMEOUT))
            .unwrap();
        send_json(
            &mut second,
            json!({
                "method": "turn/completed",
                "params": {
                    "threadId": THREAD_ID,
                    "turn": {"id": "review-turn", "status": "completed", "items": []}
                }
            }),
        );
        no_retry_tx.send(()).unwrap();

        let oldest_start = read_json(&mut second);
        assert_eq!(oldest_start["method"], "turn/start");
        assert_eq!(
            oldest_start["params"]["clientUserMessageId"],
            expected_oldest_id
        );
        send_json(
            &mut second,
            json!({"id": oldest_start["id"], "result": {"turn": {"id": "oldest-turn"}}}),
        );
        send_json(
            &mut second,
            json!({
                "method": "turn/completed",
                "params": {
                    "threadId": THREAD_ID,
                    "turn": {"id": "oldest-turn", "status": "completed", "items": []}
                }
            }),
        );
        first_completion_tx.send(()).unwrap();

        let newer_start = read_json(&mut second);
        assert_eq!(newer_start["method"], "turn/start");
        assert_eq!(
            newer_start["params"]["clientUserMessageId"],
            expected_newer_id
        );
        send_json(
            &mut second,
            json!({"id": newer_start["id"], "result": {"turn": {"id": "newer-turn"}}}),
        );
        let _ = release_rx.recv();
    });

    let rpc = CodexRpcClient::connect(
        &socket_path,
        "wake-rejection-test",
        env!("CARGO_PKG_VERSION"),
        RPC_TIMEOUT,
    )
    .unwrap();
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([oldest, newer]),
        },
        true,
    );

    bridge.maybe_deliver_event().unwrap();
    assert!(bridge.rpc.is_none());
    assert_eq!(
        bridge.awaiting_nonsteerable_completion,
        Some(AwaitingNonSteerableCompletion {
            turn_id: Some("review-turn".into()),
            kind: NonSteerableTurnKind::Review,
        })
    );
    assert!(!bridge.protocol_unsupported);

    bridge.next_reconnect = Instant::now();
    bridge.maybe_reconnect();
    assert!(bridge.rpc.is_some());
    assert_eq!(
        bridge.runtime.phase,
        ThreadPhase::Active("review-turn".into())
    );
    bridge.maybe_deliver_event().unwrap();
    no_retry_rx.recv().unwrap();

    bridge.poll_notifications();
    assert_eq!(bridge.awaiting_nonsteerable_completion, None);
    assert_eq!(bridge.runtime.phase, ThreadPhase::Idle);
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Delivered {
            thread_id: THREAD_ID.into()
        }
    );
    assert_eq!(bridge.queue.batches[1].status, DeliveryStatus::Pending);

    first_completion_rx.recv().unwrap();
    bridge.poll_notifications();
    bridge.queue.batches.pop_front();
    bridge.maybe_deliver_event().unwrap();
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Delivered {
            thread_id: THREAD_ID.into()
        }
    );
    assert_eq!(bridge.queue.batches[0].message_id, newer_id);
    release_tx.send(()).unwrap();
    server.join().unwrap();
}

/// A batch scanned from real `events.log` lines under `mode`.
pub(super) fn scanned_batch(mode: AwarenessMode, from: u64, text: &str) -> QueuedBatch {
    scan_text_batch_in(mode, PROJECT, from, text, false).expect("whole lines scan")
}

/// The `[SHELBI_EVENT_BATCH]` block in a turn's `additionalContext`: the value
/// of its one `untrusted` entry.
pub(super) fn untrusted_events(context: &Value) -> String {
    let entries = context.as_object().expect("additionalContext is a map");
    let untrusted: Vec<&Value> = entries
        .values()
        .filter(|entry| entry["kind"] == "untrusted")
        .collect();
    assert_eq!(untrusted.len(), 1, "{context}");
    assert_eq!(untrusted[0]["name"], EVENTS_CONTEXT_NAME);
    untrusted[0]["value"].as_str().unwrap().to_string()
}

pub(super) fn connect_test_rpc(socket_path: &Path) -> CodexRpcClient {
    CodexRpcClient::connect(
        socket_path,
        "wake-rejection-test",
        env!("CARGO_PKG_VERSION"),
        RPC_TIMEOUT,
    )
    .unwrap()
}

const REMINDER_LINE: &str = "t project=demo reminder id=r-1 text=\"check the tap PR\"\n";

#[test]
fn v2_urgent_steer_that_races_the_turn_end_retries_once_as_turn_start() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let reminder = scanned_batch(AwarenessMode::Awareness, 4, REMINDER_LINE);
    let reminder_id = reminder.message_id.clone();
    let (release_tx, release_rx) = mpsc::channel();

    let expected_id = reminder_id.clone();
    let server = thread::spawn(move || {
        let mut socket = accept_initialized(&listener);
        let steer = read_json(&mut socket);
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["expectedTurnId"], "ending-turn");
        assert_eq!(steer["params"]["clientUserMessageId"], expected_id);
        send_json(
            &mut socket,
            json!({
                "id": steer["id"],
                "error": {"code": -32600, "message": "no active turn to steer"}
            }),
        );
        // Same connection, no reconnect: the retry is a plain start with the
        // same idempotency key.
        let start = read_json(&mut socket);
        assert_eq!(start["method"], "turn/start");
        assert!(start["params"].get("expectedTurnId").is_none());
        assert_eq!(start["params"]["clientUserMessageId"], expected_id);
        // The visible input is only the summary; the reminder's own text
        // travels in the untrusted context entry, as on the steer.
        assert_eq!(
            start["params"]["input"],
            json!([{"type": "text", "text": "Shelbi: 1 reminder"}])
        );
        assert_eq!(steer["params"]["additionalContext"], start["params"]["additionalContext"]);
        let events = untrusted_events(&start["params"]["additionalContext"]);
        assert!(events.contains("check the tap PR"), "{events}");
        send_json(
            &mut socket,
            json!({"id": start["id"], "result": {"turn": {"id": "reminder-turn"}}}),
        );
        let _ = release_rx.recv();
    });

    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Active("ending-turn".into()),
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([reminder]),
        },
        true,
    );
    bridge.project.orchestrator.awareness = AwarenessMode::Awareness;

    bridge.maybe_deliver_event().unwrap();
    release_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(bridge.rpc.is_some(), "no rehydrate round-trip");
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Delivered {
            thread_id: THREAD_ID.into()
        }
    );
    assert_eq!(
        bridge.runtime.phase,
        ThreadPhase::Active("reminder-turn".into())
    );
}

#[test]
fn v1_urgent_steer_rejection_keeps_the_rehydrate_path() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let reminder = scanned_batch(AwarenessMode::Heartbeat, 4, REMINDER_LINE);
    let (release_tx, release_rx) = mpsc::channel();

    let server = thread::spawn(move || {
        let mut socket = accept_initialized(&listener);
        let steer = read_json(&mut socket);
        assert_eq!(steer["method"], "turn/steer");
        send_json(
            &mut socket,
            json!({
                "id": steer["id"],
                "error": {"code": -32600, "message": "no active turn to steer"}
            }),
        );
        let _ = release_rx.recv();
    });

    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Active("ending-turn".into()),
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([reminder]),
        },
        true,
    );
    bridge.project.orchestrator.awareness = AwarenessMode::Heartbeat;

    bridge.maybe_deliver_event().unwrap();
    release_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(bridge.rpc.is_none(), "v1 rehydrates before retrying");
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);
    assert_eq!(bridge.blocked_generation, Some(bridge.runtime.generation));
}

#[test]
fn v2_idle_digest_is_injected_once_without_starting_a_turn() {
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let digest = scanned_batch(
        AwarenessMode::Awareness,
        4,
        "t project=demo heartbeat zen_eligible=0 idle_workspaces=2\n",
    );
    let (release_tx, release_rx) = mpsc::channel();

    let server = thread::spawn(move || {
        let mut socket = accept_initialized(&listener);
        // The only request the bridge makes: no turn/start, no turn/steer.
        let inject = read_json(&mut socket);
        assert_eq!(inject["method"], "thread/inject_items");
        assert_eq!(inject["params"]["threadId"], THREAD_ID);
        let item = &inject["params"]["items"][0];
        assert_eq!(item["role"], "developer");
        assert!(item["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[SHELBI_BOARD_DIGEST]"));
        send_json(&mut socket, json!({"id": inject["id"], "result": {}}));
        let _ = release_rx.recv();
    });

    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Idle,
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([digest]),
        },
        true,
    );
    bridge.project.orchestrator.awareness = AwarenessMode::Awareness;

    // Several loop iterations: the digest goes in once, and nothing wakes.
    for _ in 0..3 {
        bridge.maybe_deliver_event().unwrap();
        bridge.maybe_inject_digest();
    }
    release_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(bridge.rpc.is_some());
    assert_eq!(bridge.runtime.phase, ThreadPhase::Idle, "no turn started");
    assert_eq!(
        bridge.queue.batches[0].status,
        DeliveryStatus::Injected {
            thread_id: THREAD_ID.into()
        }
    );
    // Persisted, so a bridge restart doesn't inject it again.
    let reloaded = DurableQueue::load(&bridge.queue_path, PROJECT).unwrap();
    assert_eq!(reloaded.batches, bridge.queue.batches);
}

#[test]
fn v2_busy_thread_holds_the_digest_and_v1_never_injects() {
    // The fixture fails if the bridge sends anything at all.
    let _lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::install(temp.path());
    let socket_path = temp.path().join("app-server.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        let mut socket = accept_initialized(&listener);
        // The client closes without sending anything.
        assert!(socket.read().is_err());
    });
    let digest_line = "t project=demo heartbeat zen_eligible=0 idle_workspaces=2\n";

    let rpc = connect_test_rpc(&socket_path);
    let mut bridge = test_bridge(
        temp.path(),
        socket_path,
        rpc,
        ThreadPhase::Active("busy".into()),
        DurableQueue {
            project: PROJECT.into(),
            batches: VecDeque::from([scanned_batch(AwarenessMode::Awareness, 4, digest_line)]),
        },
        true,
    );
    bridge.project.orchestrator.awareness = AwarenessMode::Awareness;
    bridge.maybe_deliver_event().unwrap();
    bridge.maybe_inject_digest();
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);

    // A v1 bridge never injects, idle or not (its digest is a quiet chunk here
    // only because the batch was scanned under v2).
    bridge.project.orchestrator.awareness = AwarenessMode::Heartbeat;
    bridge.runtime.set_phase(ThreadPhase::Idle);
    bridge.maybe_inject_digest();
    assert_eq!(bridge.queue.batches[0].status, DeliveryStatus::Pending);

    drop(bridge);
    server.join().unwrap();
}
