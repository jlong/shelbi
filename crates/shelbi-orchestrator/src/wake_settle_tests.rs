//! The bridge settles a delivered batch itself, by the turn that carried it
//! (`codex-ack-on-turn-complete`): a completed turn acknowledges it, an
//! unfinished one earns a single redelivery and then a release, and a batch
//! delivered to a thread that went away goes to the new one. Also the stall
//! detector the daemon poller runs over the same queue.

use super::*;

use std::ffi::OsString;

const PROJECT: &str = "demo";
const THREAD: &str = "thread-1";
const READY_A: &str = "2026-12-07T14:21:00Z project=demo task=a backlog -> ready to_category=ready\n";
const READY_B: &str = "2026-12-07T14:30:00Z project=demo task=b backlog -> ready to_category=ready\n";

pub(super) struct Home {
    _lock: std::sync::MutexGuard<'static, ()>,
    _temp: tempfile::TempDir,
    previous: Option<OsString>,
}

impl Drop for Home {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => std::env::set_var("SHELBI_HOME", previous),
            None => std::env::remove_var("SHELBI_HOME"),
        }
    }
}

/// An isolated home (a throwaway `SHELBI_HOME`; the test build ignores any
/// inherited hub socket) whose `events.log` holds `log`, with the applied
/// cursor at 0.
pub(super) fn home_with_log(log: &str) -> Home {
    let lock = crate::test_lock::acquire();
    let temp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("SHELBI_HOME");
    std::env::set_var("SHELBI_HOME", temp.path());
    fs::create_dir_all(shelbi_state::project_dir(PROJECT).unwrap()).unwrap();
    fs::write(shelbi_state::events_log_path().unwrap(), log).unwrap();
    shelbi_state::write_event_cursor(PROJECT, 0).unwrap();
    Home {
        _lock: lock,
        _temp: temp,
        previous,
    }
}

/// An isolated home whose `events.log` holds two ready transitions, the
/// applied cursor at 0, and a queue of one batch per line.
fn home_with_two_batches() -> (Home, DurableQueue, u64, u64) {
    let home = home_with_log(&format!("{READY_A}{READY_B}"));
    let a = READY_A.len() as u64;
    let b = a + READY_B.len() as u64;
    let queue = DurableQueue {
        project: PROJECT.into(),
        batches: VecDeque::from([
            batch_of(0, a, READY_A),
            batch_of(a, b, READY_B),
        ]),
    };
    (home, queue, a, b)
}

fn batch_of(from: u64, through: u64, line: &str) -> QueuedBatch {
    let raw = line.trim_end();
    let parsed = ParsedLine::parse(raw);
    QueuedBatch::new(
        PROJECT,
        from,
        through,
        vec![NormalizedEvent {
            cursor: through,
            offset: from,
            timestamp: parsed.timestamp.clone(),
            kind: event_kind(&parsed),
            raw: raw.into(),
            metadata: parsed.fields.clone(),
        }],
    )
}

pub(super) fn project() -> Project {
    Project {
        session: Default::default(),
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

pub(super) fn deliver(queue: &mut DurableQueue, index: usize, thread: &str, turn: Option<&str>) {
    let batch = &mut queue.batches[index];
    batch.attempted = true;
    batch.status = DeliveryStatus::Delivered {
        thread_id: thread.into(),
    };
    batch.turn_id = turn.map(str::to_string);
}

pub(super) fn ended(turns: &mut TurnLedger, turn: &str, status: &str) {
    turns.record_ended(&json!({"id": turn, "status": status}));
}

pub(super) fn cursor() -> u64 {
    shelbi_state::read_or_initialize_event_cursor(PROJECT).unwrap()
}

pub(super) fn events_log() -> String {
    fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap()
}

#[test]
fn a_completed_turn_acknowledges_its_batch_and_the_next_one_flows() {
    let (_home, mut queue, a, _) = home_with_two_batches();
    deliver(&mut queue, 0, THREAD, Some("turn-1"));
    let mut turns = TurnLedger::default();
    ended(&mut turns, "turn-1", "completed");

    // The model never ran `drain`, and a user turn is running now: the
    // carrying turn completed, so the bridge acknowledges the batch anyway.
    let released = queue
        .refresh(&project(), THREAD, &ThreadPhase::Active("turn-2".into()), &turns)
        .unwrap();
    assert!(released.is_empty());
    assert_eq!(cursor(), a, "the cursor moved past the acknowledged batch");
    assert_eq!(queue.batches.front().unwrap().from, a);
    assert_eq!(queue.next_pending(), Some(0), "the batch behind it flows");
}

#[test]
fn a_running_turn_holds_the_batch_without_replaying_it() {
    let (_home, mut queue, _, _) = home_with_two_batches();
    deliver(&mut queue, 0, THREAD, Some("turn-1"));
    let released = queue
        .refresh(&project(), THREAD, &ThreadPhase::Active("turn-1".into()), &TurnLedger::default())
        .unwrap();
    assert!(released.is_empty());
    assert_eq!(cursor(), 0);
    assert!(matches!(queue.batches[0].status, DeliveryStatus::Delivered { .. }));
    assert_eq!(queue.next_pending(), None);
}

#[test]
fn an_unfinished_turn_redelivers_once_then_releases_and_later_batches_flow() {
    let (_home, mut queue, a, _) = home_with_two_batches();
    let mut turns = TurnLedger::default();

    // First delivery: the turn was interrupted. One redelivery.
    deliver(&mut queue, 0, THREAD, Some("turn-1"));
    ended(&mut turns, "turn-1", "interrupted");
    let released = queue
        .refresh(&project(), THREAD, &ThreadPhase::Idle, &turns)
        .unwrap();
    assert!(released.is_empty());
    assert_eq!(cursor(), 0);
    assert_eq!(queue.batches[0].status, DeliveryStatus::Pending);
    assert_eq!(queue.batches[0].redeliveries, 1);
    assert_eq!(queue.next_pending(), Some(0));

    // Second delivery fails too: released, never a third replay.
    deliver(&mut queue, 0, THREAD, Some("turn-2"));
    ended(&mut turns, "turn-2", "failed");
    let message_id = queue.batches[0].message_id.clone();
    let released = queue
        .refresh(&project(), THREAD, &ThreadPhase::Idle, &turns)
        .unwrap();
    assert_eq!(
        released,
        vec![ReleasedBatch {
            message_id: message_id.clone(),
            reason: "turn-failed".into()
        }]
    );
    assert_eq!(cursor(), a);
    assert_eq!(queue.batches.front().unwrap().from, a);
    assert_eq!(queue.next_pending(), Some(0));
    let log = events_log();
    assert!(
        log.contains(&format!(
            "project=demo event-queue action=released batch={message_id} redeliveries=1 reason=turn-failed"
        )),
        "{log}"
    );
}

#[test]
fn an_idle_thread_that_never_reported_the_turn_releases_after_one_redelivery() {
    // The 2026-12-07 wedge: a batch delivered before the bridge tracked turns
    // (no turn id), and a thread idle every time the queue looks. It used to
    // flip back to pending and replay forever.
    let (_home, mut queue, a, _) = home_with_two_batches();
    deliver(&mut queue, 0, THREAD, None);
    queue
        .refresh(&project(), THREAD, &ThreadPhase::Idle, &TurnLedger::default())
        .unwrap();
    assert_eq!(queue.batches[0].redeliveries, 1);
    assert_eq!(queue.next_pending(), Some(0));

    deliver(&mut queue, 0, THREAD, None);
    let released = queue
        .refresh(&project(), THREAD, &ThreadPhase::Idle, &TurnLedger::default())
        .unwrap();
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].reason, "turn-ended-unobserved");
    assert_eq!(cursor(), a);
}

#[test]
fn a_batch_delivered_to_a_thread_that_went_away_goes_to_the_new_thread() {
    let (_home, mut queue, a, b) = home_with_two_batches();
    deliver(&mut queue, 0, "crashed-thread", Some("old-turn"));

    // The bridge reopened on a new thread: the batch is handed over again.
    queue.reconcile_thread("thread-2", &HashSet::new(), &TurnLedger::default());
    assert_eq!(queue.batches[0].status, DeliveryStatus::Pending);
    assert_eq!(queue.batches[0].turn_id, None);
    assert_eq!(queue.next_pending(), Some(0));

    // Delivered there and completed: acknowledged, and so is the next one.
    let mut turns = TurnLedger::default();
    deliver(&mut queue, 0, "thread-2", Some("new-turn"));
    ended(&mut turns, "new-turn", "completed");
    queue.refresh(&project(), "thread-2", &ThreadPhase::Idle, &turns).unwrap();
    assert_eq!(cursor(), a);
    deliver(&mut queue, 0, "thread-2", Some("next-turn"));
    ended(&mut turns, "next-turn", "completed");
    queue.refresh(&project(), "thread-2", &ThreadPhase::Idle, &turns).unwrap();
    assert_eq!(cursor(), b);
}

#[test]
fn turn_completed_notifications_record_how_each_turn_ended() {
    let mut runtime = ThreadRuntime::default();
    runtime.accept_started_turn(Some("turn-1"));
    runtime.observe(
        &CodexRpcNotification {
            method: "turn/completed".into(),
            params: Some(json!({
                "threadId": THREAD,
                "turn": {"id": "turn-1", "status": "interrupted", "items": []}
            })),
        },
        THREAD,
    );
    assert_eq!(runtime.turns.status("turn-1"), Some("interrupted"));
    assert_eq!(runtime.phase, ThreadPhase::Idle);
}

#[test]
fn the_batch_text_names_no_command_to_run() {
    let batch = batch_of(0, READY_A.len() as u64, READY_A);
    assert!(!batch.input.contains("events drain"), "{}", batch.input);
    assert!(batch.input.contains("Shelbi has already recorded these events as delivered"));
}

#[test]
fn a_stalled_queue_is_reported_once_and_cleared_when_the_cursor_moves() {
    let (_home, mut queue, a, _) = home_with_two_batches();
    deliver(&mut queue, 0, THREAD, None);
    queue
        .save(&shelbi_state::project_dir(PROJECT).unwrap().join(EVENT_QUEUE_FILE))
        .unwrap();

    // Fresh: the cursor file was just written, so nothing is stalled yet.
    let now = chrono::Utc::now();
    assert_eq!(codex_event_stall(PROJECT, now, EVENT_STALL_AFTER).unwrap(), None);

    // An hour on, with the cursor still at 0 and events from 2026-12-07.
    let later = now + chrono::Duration::hours(1);
    let stall = sync_event_stall_status(PROJECT, later).unwrap().expect("stalled");
    assert_eq!(stall.waiting_batches, 2);
    assert_eq!(stall.head, queue.batches[0].message_id);
    assert_eq!(stall.last, queue.batches[1].message_id);
    let line = shelbi_state::read_orchestrator_event_stall(PROJECT).expect("status line");
    assert!(line.starts_with("event delivery stalled: 2 batch(es) waiting since "), "{line}");
    assert!(line.contains("Restart the orchestrator"), "{line}");
    assert!(
        line.contains(&format!("shelbi orchestrator events ack --through {}", stall.last)),
        "{line}"
    );
    // Reported once, however often the poller looks.
    sync_event_stall_status(PROJECT, later).unwrap();
    assert_eq!(events_log().matches("event-queue action=stalled").count(), 1);

    // The cursor moves past everything: the stall clears and says so.
    shelbi_state::advance_event_cursor(PROJECT, 0, a + READY_B.len() as u64).unwrap();
    assert_eq!(sync_event_stall_status(PROJECT, later).unwrap(), None);
    assert_eq!(shelbi_state::read_orchestrator_event_stall(PROJECT), None);
    assert_eq!(events_log().matches("event-queue action=recovered").count(), 1);
}

#[test]
fn a_leftover_queue_never_reports_a_stall_once_the_runner_is_not_codex() {
    let (_home, mut queue, _, _) = home_with_two_batches();
    deliver(&mut queue, 0, THREAD, None);
    queue
        .save(&shelbi_state::project_dir(PROJECT).unwrap().join(EVENT_QUEUE_FILE))
        .unwrap();
    let mut claude = project();
    claude.orchestrator = shelbi_core::OrchestratorSpec::new("claude");
    claude.agent_runners = BTreeMap::from([(
        "claude".into(),
        shelbi_core::AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        },
    )]);
    shelbi_state::save_project(&claude).unwrap();
    shelbi_state::write_orchestrator_event_stall(PROJECT, "event delivery stalled: old").unwrap();

    let later = chrono::Utc::now() + chrono::Duration::hours(1);
    assert!(codex_event_stall(PROJECT, later, EVENT_STALL_AFTER).unwrap().is_some());
    assert_eq!(sync_event_stall_status(PROJECT, later).unwrap(), None);
    assert_eq!(shelbi_state::read_orchestrator_event_stall(PROJECT), None, "a stale report clears");
}
