//! Background workspace-state poller. Runs in `shelbi daemon` (one
//! [`WorkspacePoller`] per open project, started by the daemon's poller
//! manager). It is the only place the hub talks to workspace sessions for
//! observability. A per-project lock ([`shelbi_state::acquire_poller_lock`])
//! guarantees exactly one poller runs for a project even if a stale sidebar
//! overlaps a daemon that has taken over.
//!
//! Cadence: per-project `workspace_poll_interval_secs` (default 5s). The
//! poller spawns ONE thread per declared workspace — each running its own
//! independent poll loop — so a hung SSH call to one machine (unreachable
//! host, expired Tailscale auth, ProxyJump timeout) only freezes that
//! workspace's thread, never the others. Earlier versions used a single
//! sequential loop, which would block every local-workspace poll behind a
//! single stuck remote-workspace SSH call and silently freeze the review
//! marker handoff for hours at a time.
//!
//! Each cycle asks tmux for the workspace pane's title
//! (`display-message -p '#{pane_title}'`, routed over SSH for remote
//! machines via shelbi-ssh — which sets up ControlMaster so the marginal
//! cost per poll is a socket write, not a TCP handshake) and parses the
//! trailing `shelbi:<state>` marker. The marker file at
//! `<worktree>/.shelbi/shelbi-ready` is checked first, before any
//! pane operation, so the review handoff isn't gated on a working pane
//! title (Claude's own OSC writes often clobber the marker before the
//! poller sees it).
//!
//! Each cycle also takes a `tmux capture-pane` sample and inspects it two ways,
//! because a stalled pane keeps a stale `shelbi:working` title — no hook fires —
//! so the title path alone can't see the stall:
//!
//! - **Usage-limit pause.** If the sample shows the runner stalled on its
//!   usage/session limit (`crate::ready::detect_usage_limit`,
//!   anchored on claude's actual modal chrome — *not* a bare substring, so a
//!   pane that merely mentions the phrase doesn't trip it) the workspace is
//!   marked [`WorkspaceState::Paused`] (✋ badge) and a `-> paused
//!   reason=usage-limit` line is emitted (with the reset time when shown). The
//!   state clears from a verified resume or fresh live busy/input evidence
//!   after the limit lifts, so the orchestrator can hold new work off a limited
//!   slot until it frees up without trusting Claude's stale pane title. The
//!   detection also arms an **auto-resume**: the
//!   reset time is parsed from the banner and, shortly after it passes, the
//!   poller nudges the pane back to work with a verified-submitted resume
//!   prompt (see [`LimitResumeState`]), so a limited worker doesn't sit idle
//!   until a human notices. Unparseable banners degrade to a
//!   `status=needs-human` warning instead of guessing a resume time.
//! - **Blocking dialogs.** Otherwise the sample is matched against the runner's
//!   blocking-dialog signatures (see `shelbi_core::default_dialog_signatures` /
//!   `AgentRunnerSpec::dialog_signatures`) for a human-gated modal
//!   (workspace-trust, permission-confirm). On a match the poller emits a
//!   `working -> blocked reason=dialog:<kind>` line (deduped per incident, with
//!   a recovery line when the modal clears) so the orchestrator can react
//!   instead of discovering a wedged board hours later.
//!
//! On a state change the poller writes two files:
//! - `~/.shelbi/projects/<project>/workspaces/<name>/status.yaml` — last observed state.
//! - `~/.shelbi/events.log` — append-only transition history.
//!
//! On a same-state observation it still bumps `last_seen` in
//! `status.yaml` so the UI can tell stale from fresh observations.
//!
//! All authoritative state stays on the hub — workspaces themselves only
//! emit the markers via their `.claude/settings.json` hooks.

use std::collections::{BTreeSet, HashMap};
use std::net::{SocketAddr, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};

use shelbi_core::{
    default_workflow, AwarenessMode, Column, Error, IssueTrackerBackend, Project, StatusCategory, Workflow,
    DEFAULT_WORKFLOW_NAME,
};
use crate::offline::StartedBy;
use crate::workspace::upsert_pushed_tip;
use crate::machine_watch::{self, Reach};
use crate::session_backend::{
    backend, KillReason, Liveness, SessionBackend, SessionTarget, SlotDeath, SlotRun,
};
use crate::supervision::{
    SupervisionAction, SupervisionInputs, SupervisionState, BASE_BACKOFF, CRASH_LOOP_WINDOW,
    MAX_RESTARTS_IN_WINDOW, STABLE_RECOVERY,
};
use shelbi_state::{
    append_heartbeat_event, append_issue_comment_event, append_limit_resume_event,
    append_push_event, append_rebase_event, append_task_event, append_workspace_dialog_event,
    append_workspace_event, append_workspace_pause_event, append_worktree_detach_event,
    append_worktree_detach_skipped_event,
    events_log_path, load_workspace_status, parse_pane_title_marker, read_state,
    read_zenmode_summary, save_workspace_status, Cursor, IssueChange, IssueStore, ResumeReason, WorkspaceState,
    WorkspaceStatus, ZenHeartbeatCue, ZenModeState, EXTERNAL_ISSUE_RECONCILE_CAUSE,
    ISSUE_ADOPTION_CAUSE,
};

/// How often a host's reverse forward is re-verified. Every workspace thread
/// asks on this cadence, but a per-host gate lets only one of them run the check
/// each interval, and that check only probes: a healthy master is left alone.
/// Kept well under `ControlPersist=600` (10 min) so a master that lapses and
/// reopens — the moment a stale remote socket would wedge the `-R` rebind — gets
/// its forward re-checked and repaired within a couple of minutes rather than
/// staying silently broken until the thread restarts. Local workspaces
/// short-circuit the check, so the only cost this cadence imposes is on SSH hosts.
const FORWARD_RECHECK_INTERVAL: Duration = Duration::from_secs(120);

/// Default wall-clock bound a poll thread's cancellation scope puts on a single
/// SSH read (snapshot / title / get_env). Deliberately generous — well above a
/// healthy capture's latency — so bounding the previously-unbounded poll reads
/// never flaps a slow-but-alive host to `unreachable`; its real job is to stop
/// a *wedged* host pinning the thread forever. Cancellation (a project quit)
/// kills an in-flight read within a poll tick regardless of this bound, via the
/// scope's cancel flag, so this only governs the no-quit wedge case.
const DEFAULT_POLL_SUBPROC_DEADLINE_MS: u64 = 60_000;

/// The poll thread's per-SSH-call deadline, env-overridable via
/// `SHELBI_POLL_SUBPROC_DEADLINE_MS` (clamped to a sane range) so a test can
/// drive it fast and a chronically slow link can be given a longer leash.
fn poll_subprocess_deadline() -> Duration {
    let ms = std::env::var("SHELBI_POLL_SUBPROC_DEADLINE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_POLL_SUBPROC_DEADLINE_MS)
        .clamp(50, 600_000);
    Duration::from_millis(ms)
}

/// Spawned poller handle. Dropping it asks the thread to exit and joins it.
pub struct WorkspacePoller {
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    /// Whether this handle actually started a poll loop. `false` when the
    /// per-project poller lock was already held (another poller — a daemon, or
    /// a stale sidebar — is running), in which case the handle is inert.
    active: bool,
}

impl WorkspacePoller {
    /// Start a poller for `project_name`, after taking the project's poller lock
    /// so exactly one poller ever runs for a project. If the lock is already
    /// held — a daemon has taken over, or a stale sidebar still holds it — the
    /// returned handle is inert ([`is_active`](Self::is_active) is `false`) and
    /// starts no thread, so the caller can simply drop it and retry later.
    pub fn start(project_name: impl Into<String>) -> Self {
        let project_name = project_name.into();
        let lock = match shelbi_state::acquire_poller_lock(&project_name) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                tracing::info!(
                    project = %project_name,
                    "poller lock held elsewhere; not starting a second poller",
                );
                return Self::inert();
            }
            Err(e) => {
                tracing::warn!(
                    project = %project_name,
                    error = %e,
                    "could not acquire poller lock; not starting poller",
                );
                return Self::inert();
            }
        };
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = shutdown.clone();
        let handle = thread::Builder::new()
            .name(format!("shelbi-poller-{project_name}"))
            .spawn(move || {
                // Hold the per-project lock for the whole poll loop; it releases
                // when the thread exits (or the process dies), freeing the next
                // poller to take over.
                let _lock = lock;
                run_poller_loop(project_name, shutdown_clone)
            })
            .ok();
        let active = handle.is_some();
        Self {
            shutdown,
            handle,
            active,
        }
    }

    /// An inert handle that started no thread (lock held, or spawn failed).
    fn inert() -> Self {
        Self {
            shutdown: Arc::new(AtomicBool::new(false)),
            handle: None,
            active: false,
        }
    }

    /// Whether this handle owns a running poll loop. A daemon manager keeps only
    /// active handles and retries an inert one on its next reconcile tick.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Whether this handle's poll loop has exited. A loop runs until its handle
    /// drops or a quit cancels it, so this reads true for a poller a quit
    /// cancelled, which a manager must replace if the project is open again.
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_some_and(JoinHandle::is_finished)
    }
}

impl Drop for WorkspacePoller {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Supervisor: spawns one persistent poll thread per workspace declared in
/// the project YAML, then sleeps until shutdown. Each per-workspace thread
/// owns its own SSH/IO calls, so a hung remote workspace only blocks its
/// own thread — local workspaces keep polling on cadence.
///
/// We re-check the workspaces list every supervisor tick (5s) so that
/// workspaces added to the YAML at runtime get a thread spawned without a
/// hub restart. Removed workspaces' threads exit themselves when they
/// can't find their name in the YAML anymore.
fn run_poller_loop(project_name: String, shutdown: Arc<AtomicBool>) {
    let mut spawned: HashMap<String, JoinHandle<()>> = HashMap::new();

    // Heartbeat schedule. We seed the first attempt from "now" rather than
    // from the last events.log mtime so a poller restart mid-interval doesn't
    // immediately fire a heartbeat that was technically "due" before the
    // crash — the spec is one interval from poller start, not from the missed
    // slot. Also carries the adaptive back-off state (current interval + the
    // mtime of our last emission) so a quiescent board slows the cadence.
    let mut heartbeat = HeartbeatSchedule::default();

    // Auto-restart supervision for the orchestrator pane is project-wide (one
    // pane per project, not per workspace), so it lives on the supervisor tick
    // alongside the heartbeat rather than inside any per-workspace thread.
    let mut orch_supervision = SupervisionState::default();
    // The orchestrator's most recent relaunch error, named in its give-up.
    let mut orch_last_failure: Option<String> = None;

    // Per-review-slot crash-loop bookkeeping for the resume-a-stranded-slot
    // pass. Project-wide (needs the whole review column + every review slot),
    // so it lives on the supervisor tick, keyed by workspace name. A poller
    // restart re-seeds it to empty, which is correct: the resume pass adopts a
    // pre-existing dead-but-assigned slot on purpose.
    let mut review_resume: HashMap<String, ReviewResumeState> = HashMap::new();

    // Each pending review bump's run of idle readings of the agent it waits
    // on (`crate::review_bump::IDLE_TICKS`), keyed by workspace. A restart
    // re-seeds it to empty, which only delays a swap by a tick.
    let mut bump_idle: HashMap<String, u32> = HashMap::new();

    // Per-dev-slot crash-loop bookkeeping for the resume-a-stranded-dev-slot
    // pass. Project-wide (it walks every non-review slot), so it lives on the
    // supervisor tick alongside `review_resume`, keyed by workspace name. A
    // poller restart re-seeds it to empty, which is correct: this pass adopts a
    // pre-existing dead-but-assigned slot on purpose (the `quit`+reopen case).
    let mut dev_resume: HashMap<String, DevResumeState> = HashMap::new();

    // Scoped CI poll state. Project-wide (needs the whole in-review set), so it
    // lives on the supervisor tick. Its own cadence (`CI_POLL_CADENCE`) keeps
    // the GitHub round-trips gentle, independent of the 5s supervisor tick, and
    // the sweep itself is conditional: no gh call when nothing is in review. A
    // poller restart re-seeds it to empty on purpose — the first sweep then
    // re-emits each in-review PR's terminal verdict, reconciling any `ci` event
    // missed while the hub was down.
    let mut ci_poll = crate::ci_poll::ScopedCiState::new();
    let mut last_ci_poll: Option<Instant> = None;

    // GitHub-merge reconcile clock. Project-wide (needs the whole review
    // column), so it lives on the supervisor tick. Its own slow cadence
    // (`project.github_reconcile_interval_secs`, default 15 min) keeps the `gh`
    // round-trips gentle and OFF the 5s workspace-poll tick, and the sweep is
    // conditional: no gh call when the review column has no auto-mergeable task.
    // A poller restart re-seeds it to `None` (due now), so the first sweep after
    // a restart reconciles any PR merged on GitHub while the hub was down.
    let mut last_github_reconcile: Option<Instant> = None;

    // Dead-session-directory prune clock. Project-wide (it sweeps the one global
    // sessions dir), so it lives on the supervisor tick. `None` means "due now",
    // so the first tick after start reclaims whatever piled up while the hub was
    // down. Its own slow cadence keeps the filesystem scan off the 5s tick.
    let mut last_session_prune: Option<Instant> = None;

    // OpenCode session archive clock: when the pass that archives a done
    // task's OpenCode sessions next runs. `None` means due now. The pass reads
    // only small per-workspace ledgers unless one has a session to archive.
    let mut next_opencode_archive: Option<Instant> = None;
    let mut next_takeover_sweep: Option<Instant> = None;
    // When to next check the Codex event queue for a stall.
    let mut next_event_stall_check: Option<Instant> = None;
    // When to next retry results whose tracker comment failed. `None` is due
    // now, so a restart posts what an outage left behind.
    let mut next_result_comment_retry: Option<Instant> = None;

    // External-issue reconcile state. Project-wide (one tracker per project), so
    // it lives on the supervisor tick. Holds the poll watermark + last-seen
    // column per issue (ephemeral in-memory sync state — NOT a disk content
    // cache, plan D3) and the heartbeat-derived cadence with quiescent back-off.
    // A poller restart re-seeds it: the first sweep snapshots the board as the
    // baseline (emitting nothing), so external edits made while the hub was down
    // are not retroactively reconciled — the accepted watermark tradeoff.
    let mut issue_reconcile = IssueReconcileSchedule::default();

    // Awareness store evaluation (reminders, watched jobs, task estimates).
    // The timing lives on disk in `awareness.json`, so this in-memory state
    // only paces the GitHub-backed watches; a restart re-seeds it and samples
    // them on the first tick.
    let mut awareness_state = crate::awareness::AwarenessTickState::default();
    let mut simulator_state = crate::simulators::SimTickState::default();
    let mut far_simulator_state = crate::sim_far::FarTickState::default();

    // The awareness system's (v2) board digest: where in `events.log` the last
    // scan for a transition / reminder / job / overdue line stopped. Only used
    // while the project is on `orchestrator.awareness: awareness`; reset on the
    // heartbeat (v1) so switching back to v2 starts at the log's head rather
    // than answering history.
    let mut awareness_digest = AwarenessDigest::default();

    // The project-wide supervisor job (`rt-daemon-cancellation`): its
    // mutating passes below (orchestrator supervision, CI/GitHub/issue
    // reconciles, stranded-slot resumes) all run on this thread and shell out,
    // so a project quit must be able to cancel them and kill an in-flight call.
    // Scoped to the project (no workspace), tripped by `quit_project`.
    let job = crate::cancel::register(&project_name, None, crate::cancel::JobKind::Poll);
    let _scope = crate::cancel::enter_scope(poll_subprocess_deadline(), job.cancel_flag());

    loop {
        if shutdown.load(Ordering::SeqCst) || job.is_cancelled() {
            break;
        }
        let project = match shelbi_state::load_project(&project_name) {
            Ok(p) => p,
            // YAML missing or malformed — back off and retry. Re-loading
            // every tick means the user can edit the project file and
            // new workspaces get threads spawned without a restart.
            Err(_) => {
                sleep_interruptible(Duration::from_secs(5), &shutdown, &job);
                continue;
            }
        };

        for workspace in &project.workspaces {
            // Drop dead-thread handles so a panic in poll_one for this
            // workspace doesn't leave it un-respawned. (Per-workspace threads
            // shouldn't normally panic — poll_one swallows errors — but
            // defense-in-depth.)
            if spawned
                .get(&workspace.name)
                .is_some_and(|h| h.is_finished())
            {
                if let Some(h) = spawned.remove(&workspace.name) {
                    let _ = h.join();
                }
            }
            if spawned.contains_key(&workspace.name) {
                continue;
            }
            let workspace_name = workspace.name.clone();
            let project_name = project_name.clone();
            let shutdown_clone = shutdown.clone();
            let handle = thread::Builder::new()
                .name(format!("shelbi-poller-{workspace_name}"))
                .spawn(move || {
                    run_workspace_poll_loop(project_name, workspace_name, shutdown_clone)
                })
                .ok();
            if let Some(h) = handle {
                spawned.insert(workspace.name.clone(), h);
            }
        }

        // Heartbeats and pane supervision both mutate hub state. Re-evaluate
        // compatibility every tick so a stale-daemon period is read-only and
        // the poller resumes automatically on the first tick after restart.
        match shelbi_state::ensure_daemon_matches_for_mutation() {
            Ok(()) => {
                // Heartbeat is project-wide (one per project, not per workspace),
                // so it lives on the supervisor rather than inside any per-workspace
                // thread. The function is a no-op if heartbeat is off or not yet
                // due, and debounces against any other events.log activity.
                // `online_probe` is the connectivity gate: while the box is
                // offline the heartbeat skips silently so the feed doesn't fill
                // with no-op lines during a network drop.
                //
                // On the awareness system (v2) there is no periodic heartbeat:
                // its timer stands down (keeping the Zen cadence, which counts
                // digests), and the digest is written after the awareness tick
                // below, only when a board line called for one.
                heartbeat_timer_tick(&project, &mut heartbeat, &mut awareness_digest, online_probe);

                // Relaunch the orchestrator pane if it crashed (Zen stays off after
                // the restart via its own `__zen-orch-start` crash-recovery step).
                maybe_supervise_orchestrator(&project, &mut orch_supervision, &mut orch_last_failure);

                // Auto-load any queued review task onto an idle review slot.
                // Project-wide (needs the whole review column + every review
                // slot), so it lives on the supervisor tick, not a per-workspace
                // loop. Runs on the first tick after start / `shelbi reload` /
                // `quit`+restart and every tick after, re-deriving from disk, so
                // a review task waiting on a free slot loads without a human
                // keystroke. Idempotent and race-guarded against a manual Enter
                // by the project-scoped lock inside the loader.
                // First, any pending review bump whose agent finished its turn
                // (or whose slot freed up): the bumped issue has the slot it
                // asked for before the auto-loader hands slots out.
                maybe_advance_review_bumps(&project, &mut bump_idle);
                maybe_autoload_review_queue(&project);

                // Deterministically dispatch any task parked in an agent-owned
                // active *gate* (e.g. `adversarial-review`) with no live worker.
                // A card promoted into a gate by the ready-marker handoff emits a
                // `to_category=active` wake, but the launch used to be left to the
                // orchestrator's prose reaction rules — a wake the model acked
                // without dispatching left the card parked with every eligible
                // workspace idle. This project-wide pass closes that gap on every
                // supervisor tick, re-deriving from disk, so it serves as both the
                // immediate dispatch after a promotion and the heartbeat
                // reconciliation backstop for a swallowed/ignored gate wake.
                maybe_dispatch_parked_active_gates(&project);

                // Resume a review slot whose task is assigned on disk but whose
                // pane is dead — the `quit`+restart / crash case the auto-loader
                // above deliberately skips (it treats a review-slot assignment
                // as "already serving"). Without this, such a task strands: the
                // slot shows idle forever and no keystroke brings it back. Gated
                // on real pane liveness so a live serving review is never
                // clobbered, and crash-loop-capped so a slot that can't stay up
                // surfaces a gave-up line instead of relaunching forever.
                maybe_resume_stranded_review_slots(&project, &mut review_resume);

                // Resume a *dev* slot whose `in_progress` task is assigned on
                // disk but whose pane is dead and never seen alive this session
                // — the `quit`+reopen case the per-workspace pane supervisor
                // refuses to adopt (it only restarts a pane it saw come up and
                // then die). Without this, reopening a project with in-flight
                // dev work strands each worker: assigned on the board, pane gone,
                // brought back by nobody. Relaunches it in the
                // conversation it had; crash-loop-capped, and it stands
                // down the moment the pane is alive so it never races the pane
                // supervisor's fresh-restart path.
                maybe_resume_stranded_dev_slots(&project, &mut dev_resume);

                // Prune dead session directories that piled up as sessions
                // relaunched, keeping the most recent few per name for a
                // post-exit `final.txt` read. Without this, every relaunch left
                // its exited predecessor behind until the sessions dir filled
                // and `shelbi session snapshot <ws>` went ambiguous ("matches
                // several sessions") — `rt-review-slot-relaunch-loop`. Its own
                // slow cadence keeps the filesystem scan off the 5s tick; a
                // no-op for a backend with no session dirs.
                if last_session_prune.is_none_or(|t| Instant::now() >= t) {
                    prune_dead_session_dirs();
                    last_session_prune = Some(Instant::now() + SESSION_PRUNE_CADENCE);
                }

                // Archive (never delete) the OpenCode sessions of tasks that
                // reached done, so Shelbi's sessions leave the user's OpenCode
                // session lists once their work has landed. Re-derived from
                // the ledgers and the board each pass, so every route to done
                // (a move, an accept, a GitHub merge) is covered.
                crate::opencode_sessions::maybe_archive_done_sessions(&project, &mut next_opencode_archive);

                // Remove what provider switches saved of a finished issue's
                // conversations, however it got to done.
                crate::takeover::maybe_sweep(&project, &mut next_takeover_sweep);

                // Event-delivery stall: the applied cursor stopped moving while
                // actionable Codex batches wait (a bridge that is down, a turn
                // that never ends, a redelivery loop). Reported on the
                // orchestrator's status row in both clients and in events.log,
                // not only at the next runner switch. Stateless (the status file
                // records what was reported); a cheap no-op without a queue.
                maybe_check_event_stall(&project, &mut next_event_stall_check);

                // Results whose tracker comment failed at handoff (an outage,
                // a rate limit): post them now. A cheap directory read when
                // nothing is pending; its own slow cadence otherwise.
                maybe_retry_result_comments(&project, &mut next_result_comment_retry);

                // Scoped CI poll: for every in-review PR, sample its checks and
                // emit a `ci` state-change on a pass/fail transition so CI flows
                // through the same follower/reaction path as any other event.
                // Conditional (no gh call when nothing is in review) and gated
                // on connectivity + its own cadence. This is also the CI
                // reconcile the heartbeat sweep relies on: because it re-derives
                // from disk + GitHub each run and re-emits on a fresh restart,
                // an in-review terminal verdict whose `ci` event was missed is
                // recovered here rather than sitting invisible.
                maybe_poll_ci(&project, &mut ci_poll, &mut last_ci_poll, online_probe);

                // GitHub-merge reconcile: for every review-category task whose
                // forward edge auto-merges, check whether its PR was already
                // merged on GitHub out-of-band and, if so, advance it straight
                // to done with the local merge skipped (GitHub already merged),
                // running the edge's cleanup. Fully automated — the orchestrator
                // sees the resulting transition event like any other move. Runs
                // on its own slow cadence, never the 5s workspace tick, and skips
                // silently when the pass is disabled or gh is unavailable.
                maybe_github_reconcile(&project, &mut last_github_reconcile, online_probe);

                // External-issue reconcile: for a remote issue tracker (github),
                // poll the store for edits made on the tracker itself — a human
                // closing / reopening / relabeling an issue, or adding a comment
                // — and reconcile each into the event log so the orchestrator
                // reacts to it like any shelbi-driven move (plan §3 / D4). Driven
                // off the heartbeat cadence (backing off on a quiescent board),
                // conditional (no-op for the file_system backend), and gated on
                // connectivity + its own watermark so a quiet board pays almost
                // nothing.
                maybe_reconcile_issues(&project, &mut issue_reconcile, online_probe);

                // Awareness: fire due reminders, report finished jobs, and
                // alert on active tasks past their estimate (clearing the
                // estimate of any task that left the active category). Cheap
                // when the store is empty: one small file read. GitHub-backed
                // watches sample on their own cadence and only while online.
                crate::awareness::tick(
                    &project,
                    &mut awareness_state,
                    chrono::Utc::now(),
                    &crate::awareness::LiveProbe { is_online: online_probe },
                );

                // Simulators: end the ones whose issue left its workspace (or
                // review), and relaunch a host that died.
                crate::simulators::tick(&project, &mut simulator_state);
                // And those on the project's other machines, over the
                // connections the hub has to them.
                crate::sim_far::tick(&project, &mut far_simulator_state);

                // Awareness system (v2): the board digest the heartbeat used to
                // carry on a timer, written once right after this tick's board
                // transitions and reminder / job / overdue lines (including the
                // ones the tick above just wrote), coalescing a burst into one.
                if project.orchestrator_awareness() == AwarenessMode::Awareness {
                    maybe_emit_awareness_digest(&project, &mut heartbeat, &mut awareness_digest);
                }
            }
            Err(e) => tracing::debug!(
                project = %project.name,
                error = %e,
                "poller supervisor mutations paused for daemon mismatch",
            ),
        }

        // Supervisor cadence is fixed at 5s — independent of
        // `workspace_poll_interval_secs`, which governs each per-workspace
        // loop. Cheap (one YAML reload + map lookup per tick) and fast
        // enough that a YAML edit gets new threads within ~5s.
        sleep_interruptible(Duration::from_secs(5), &shutdown, &job);
    }

    // Drain finished threads on shutdown. Threads stuck on a hung SSH
    // call won't be joined here — they hold no resources we care about
    // and the OS reaps them when the sidebar process exits.
    for (_, h) in spawned.drain() {
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

/// How often the poller looks for a stalled orchestrator event queue.
const EVENT_STALL_CHECK_CADENCE: Duration = Duration::from_secs(30);

/// Run [`crate::wake::sync_event_stall_status`] on its own cadence.
fn maybe_check_event_stall(project: &Project, next_check: &mut Option<Instant>) {
    let now = Instant::now();
    if next_check.is_some_and(|due| now < due) {
        return;
    }
    *next_check = Some(now + EVENT_STALL_CHECK_CADENCE);
    if let Err(e) = crate::wake::sync_event_stall_status(&project.name, chrono::Utc::now()) {
        tracing::debug!(project = %project.name, error = %e, "event-stall check failed");
    }
}

/// Run [`crate::result_handoff::retry_pending_result_comments`] on its own
/// cadence ([`crate::result_handoff::RESULT_COMMENT_RETRY`]), and only while the
/// hub looks online.
fn maybe_retry_result_comments(project: &Project, next_check: &mut Option<Instant>) {
    let now = Instant::now();
    if next_check.is_some_and(|due| now < due) {
        return;
    }
    *next_check = Some(now + crate::result_handoff::RESULT_COMMENT_RETRY);
    if shelbi_state::results::pending_comments(&project.name).is_empty() || !online_probe() {
        return;
    }
    crate::result_handoff::retry_pending_result_comments(project);
}

/// One workspace's persistent poll loop. Drives [`poll_one`] every
/// `workspace_poll_interval_secs`, reloading the project YAML each cycle so
/// the user can edit the workspace list / interval without a hub restart.
/// Exits cleanly when shutdown is requested OR the workspace is removed
/// from the YAML.
fn run_workspace_poll_loop(
    project_name: String,
    workspace_name: String,
    shutdown: Arc<AtomicBool>,
) {
    // Each workspace thread keeps its own `last_known` so it doesn't need
    // to share a Mutex with the supervisor or its peers. Seeded from
    // status.yaml on first observation (handled inside `poll_one`).
    let mut last_known: Option<WorkspaceState> = None;

    // Reverse-forward health schedule. For SSH workspaces we (re)establish
    // and verify the hub's `-R` forward at thread start and on a slow
    // cadence after, so a ControlMaster that died and left a stale remote
    // socket behind gets repaired instead of silently swallowing every
    // worker→hub message (Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/process-boundaries.md F7).
    // `None` means "due now";
    // the check is a cheap no-op for local hosts and two probe round-trips
    // when the forward is already healthy.
    let mut next_forward_check: Option<Instant> = None;

    // Which blocking-dialog kind this workspace is currently stuck on (if
    // any). In-memory, per-thread — the whole point is dedupe *across*
    // consecutive polls so we emit one `blocked reason=dialog:*` line per
    // incident and one recovery line when it clears. A hub restart re-seeds
    // to `None`, so at worst a still-open dialog re-emits once after a
    // restart — acceptable for an advisory heads-up.
    let mut last_dialog: Option<String> = None;

    // How many consecutive polls this workspace has shown an unrecognized
    // selection menu (`dialog:unknown` debounce). Per-thread and in-memory like
    // `last_dialog`; a hub restart re-seeds it to 0, so at worst an unknown menu
    // takes one extra interval to surface after a restart.
    let mut unknown_dialog_streak: u32 = 0;

    // How many consecutive polls this workspace has read as idle
    // (`AwaitingInput`) while its last committed state was `Working` — the
    // false-idle debounce (`working -> awaiting_input`). Per-thread and in-memory
    // like `unknown_dialog_streak`; a hub restart re-seeds it to 0, so at worst a
    // genuine turn-end that straddles the restart takes one extra interval to
    // surface. See [`debounce_idle_edge`].
    let mut idle_debounce_streak: u32 = 0;

    // Whether this workspace's pane is currently parked on the agent-exited
    // chrome (`supervision=agent-exited` dedupe). Per-thread and in-memory like
    // `last_dialog`; a hub restart re-seeds it to false, so at worst a
    // still-exited pane re-emits one supervision line after a restart —
    // acceptable for a heads-up the orchestrator reconciles idempotently.
    let mut last_agent_exited = false;

    // Auto-restart supervision bookkeeping for this workspace's pane. Same
    // per-thread lifetime as `last_dialog` / `last_known`: a poller restart
    // re-seeds it, which at worst re-arms one restart for a pane that was
    // already mid-crash-loop. See `crate::supervision`.
    let mut supervision = SupervisionState::default();

    // Usage-limit auto-resume schedule for this workspace's pane. Same
    // per-thread lifetime as the rest: a poller restart drops it, and the
    // next poll re-detects the (still-on-screen) banner and re-schedules —
    // rebuilding from the persisted pause transition recovers even when the
    // reset passed hours while the hub was down.
    let mut limit_resume = LimitResumeState::default();
    let mut session_generation = crate::switch::session_generation(&project_name, &workspace_name);

    // Consecutive-wedged counts for the zombie reaper's hysteresis, keyed by
    // session short id. Per-thread and in-memory like the rest: a zombie is only
    // SIGTERMed after it reads as a not-listening zombie on two consecutive polls
    // (`REAP_WEDGED_THRESHOLD`), so a one-tick hiccup never kills a healthy
    // session. A poller restart re-seeds it to empty, at worst re-arming one
    // extra confirming tick for a genuinely wedged session.
    let mut reap_wedged_streak: HashMap<String, u32> = HashMap::new();

    // The orphan reaper's per-slot state: when this slot first read as
    // orphaned-by-board (the grace clock a dispatch racing a stale remote-board
    // snapshot is protected by) plus the backoff after a failed reap; see
    // `maybe_reconcile_orphaned_pane`. Per-thread and in-memory like the rest:
    // a poller restart re-seeds it empty, which only re-arms the full grace
    // window for a slot that was already mid-reap — harmless.
    let mut orphan_reap = OrphanReap::default();

    // When this thread last looked for the Codex thread the slot is in. A
    // restart looks again at once.
    let mut codex_look = crate::workspace::codex_session::LastLook::default();

    // Bring this poll thread under the cancellation model
    // (`rt-daemon-cancellation`). The job guard, scoped to this (project,
    // workspace), is tripped when the project is quit; the scope installed from
    // its cancel flag bounds every SSH read this thread makes and kills an
    // in-flight one on cancellation — so a quit drains this thread promptly even
    // if it is wedged on a dead host, instead of leaking it for the daemon's
    // lifetime. The guard drops when this function returns, which is what the
    // quit barrier waits for.
    let job = crate::cancel::register(&project_name, Some(&workspace_name), crate::cancel::JobKind::Poll);
    let _scope = crate::cancel::enter_scope(poll_subprocess_deadline(), job.cancel_flag());

    // What says, from outside this thread, that it is stuck.
    let pulse = crate::poll_watch::Pulse::start(&project_name, &workspace_name);

    loop {
        if shutdown.load(Ordering::SeqCst) || job.is_cancelled() {
            break;
        }
        let project = match shelbi_state::load_project(&project_name) {
            Ok(p) => p,
            Err(_) => {
                sleep_interruptible(Duration::from_secs(5), &shutdown, &job);
                continue;
            }
        };
        let Some(workspace) = project.workspaces.iter().find(|w| w.name == workspace_name) else {
            // Workspace removed from the project YAML — exit this thread.
            // The supervisor will not respawn it because it's not in the
            // workspaces list any more.
            break;
        };
        let interval = Duration::from_secs(project.workspace_poll_interval_secs.max(1));

        pulse.trying(&workspace.machine);
        let machine = project.machine(&workspace.machine);
        let reach = machine.map_or(Reach::AsUsual, |m| machine_watch::look(&m.host()));
        if reach == Reach::Offline {
            // Nothing below can learn anything: every latch stays as it is, as
            // when the machine doesn't answer.
            pulse.not_asking();
            sleep_interruptible(interval, &shutdown, &job);
            continue;
        }
        if machine.is_some_and(|m| crate::remote_session::cannot_connect_for_now(&m.host())) {
            // Its relay just failed to connect and waits before trying again
            // (`remote_session::get_relay`). Every read below would wait out
            // the same SSH timeout, so this tick asks nothing; still trying, as
            // far as the poll watch is concerned.
            sleep_interruptible(interval, &shutdown, &job);
            continue;
        }
        if let Some(machine) = machine {
            keep_forward_healthy(&workspace_name, machine, reach, &mut next_forward_check);
        }

        let generation = crate::switch::session_generation(&project_name, &workspace_name);
        if generation != session_generation {
            // A provider switch replaced the session: its pause and the resume
            // scheduled for it went with it.
            session_generation = generation;
            limit_resume = LimitResumeState::Idle;
            last_known = None;
        }

        let heard = poll_one(
            &project,
            workspace,
            &mut last_known,
            &mut last_dialog,
            &mut unknown_dialog_streak,
            &mut idle_debounce_streak,
            &mut last_agent_exited,
            &mut supervision,
            &mut limit_resume,
            &mut orphan_reap,
            &mut reap_wedged_streak,
        );
        if heard {
            pulse.heard();
            if let Some(machine) = machine {
                crate::workspace::codex_session::maybe_capture(&project, workspace, machine, &mut codex_look);
            }
        }

        sleep_interruptible(
            limit_resume_sleep_interval(&limit_resume, interval, Utc::now()),
            &shutdown,
            &job,
        );
    }
}

/// Keep `machine`'s reverse forward healthy before polling over it. Runs on its
/// own slow cadence (independent of the poll interval) so the common case adds
/// no per-poll cost, and at once for a machine that is [`Reach::Back`]. Failures
/// are logged, not fatal: a wedged forward shouldn't stop us observing pane
/// state.
///
/// Never for a machine that may be offline. Every probe would time out, and the
/// repair after a failed one can go on to try other ports.
fn keep_forward_healthy(
    workspace: &str,
    machine: &shelbi_core::Machine,
    reach: Reach,
    next_check: &mut Option<Instant>,
) {
    match reach {
        Reach::Offline | Reach::Doubtful => return,
        Reach::Back => *next_check = None,
        Reach::AsUsual => {}
    }
    if next_check.is_some_and(|t| Instant::now() < t) {
        return;
    }
    if let Err(e) = shelbi_ssh::recheck_reverse_forward(&machine.host(), machine.forward, FORWARD_RECHECK_INTERVAL) {
        tracing::warn!(workspace, error = %e, "reverse-forward health check failed");
    }
    *next_check = Some(Instant::now() + FORWARD_RECHECK_INTERVAL);
}

/// How often (in emitted Zen-on heartbeats) the one-line `zenmode.md`
/// summary is re-injected. The cheap, frequent reminder of what Zen means:
/// every Nth Zen heartbeat carries the summary; the ticks in between carry a
/// bare `zen=on`. Tunable here rather than hardcoded inline at the callsite.
const ZEN_SUMMARY_EVERY_N_HEARTBEATS: u32 = 3;

/// How often the fuller "re-read `zenmode.md` now" instruction is injected
/// while Zen is on — the deeper periodic refresh of Zen policy, layered over
/// the frequent summary reminder. Tunable here rather than hardcoded inline.
const ZEN_REREAD_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Adaptive heartbeat cadence state, threaded across supervisor ticks.
///
/// The cadence is `standard` (from config) whenever there's supervisable work
/// in flight, and backs off exponentially — doubling each idle tick, capped at
/// the configured `max` — while the board is quiescent. Any real event resets
/// it to `standard`. This struct carries the things that survive between
/// ticks; the state machine lives in [`maybe_emit_heartbeat`].
#[derive(Default)]
struct HeartbeatSchedule {
    /// When the next emission attempt is due. `None` means "not yet seeded"
    /// (first tick after start / after `off → on`).
    next_attempt: Option<Instant>,
    /// When the current cadence window opened — the last time we actually
    /// emitted, or the seed if we never have. The reset-on-event debounce may
    /// reschedule an emission *within* this window, but it can never push the
    /// next attempt past `window_start + standard`: that hard deadline is what
    /// stops a continuously-active board (whose every tick trips the debounce)
    /// from starving the safety-net heartbeat forever. `None` until the first
    /// seed fixes it; a legacy schema that predates the field falls back to
    /// "one interval ago" so it still bounds the debounce.
    window_start: Option<Instant>,
    /// The interval currently in effect. Grows (doubles, capped at `max`) each
    /// idle tick while quiescent; snaps back to `standard` on any real event or
    /// whenever work is in flight. `None` until the first emission fixes it.
    interval: Option<Duration>,
    /// The `events.log` mtime as of our last action — seed, emit, or an
    /// observed event. A genuine external event is one whose write advances
    /// the mtime past this baseline; comparing against it (rather than a fixed
    /// window) is what tells a real event apart from our own heartbeat write.
    /// Advanced on seed / emit / reset so pre-existing history and an already-
    /// consumed event can't be mistaken for fresh activity.
    last_log_mtime: Option<SystemTime>,
    /// Count of Zen-on heartbeats emitted so far (reset to 0 whenever Zen is
    /// observed off). Drives the every-Nth-heartbeat summary cadence.
    zen_heartbeats: u32,
    /// When the last full re-read instruction was injected. `None` until the
    /// first Zen-on heartbeat seeds it (so the first re-read waits a full
    /// [`ZEN_REREAD_INTERVAL`] rather than firing immediately); reset to
    /// `None` whenever Zen is observed off so re-enabling Zen doesn't fire a
    /// re-read off a stale, hour-old timestamp.
    zen_last_reread: Option<Instant>,
    /// The idle-workspace count from the last **warm** board read. The heartbeat
    /// reuses it on any tick whose board read is stale, cold, or failed (a
    /// rate-limit park, a cold cache), so `idle_workspaces=` reflects the last
    /// trusted assignments instead of a stale board that would make every slot
    /// look idle and pull work onto busy workers. `None` until the first warm
    /// read, where it falls back to the pre-existing quiet-board default of 0.
    last_warm_idle: Option<usize>,
}

impl HeartbeatSchedule {
    /// Stop the periodic timer (the awareness system has none) while keeping
    /// what the board digest shares with the heartbeat: the Zen cadence (counted
    /// over digests) and the last warm idle count. Switching back to the
    /// heartbeat re-seeds the timer exactly as `heartbeat: off` → on does.
    fn stand_down(&mut self) {
        self.next_attempt = None;
        self.window_start = None;
        self.interval = None;
        self.last_log_mtime = None;
    }
}

/// The awareness system's (v2) board-digest state, threaded across supervisor
/// ticks: the logical `events.log` cursor the last scan stopped at. `None`
/// until the first tick on v2 seeds it at the log's head, so history written
/// before the switch (or before a poller restart) is never answered.
#[derive(Default)]
struct AwarenessDigest {
    cursor: Option<u64>,
}

/// Cadence for the scoped CI poll. Independent of the 5s supervisor tick so a
/// board with an in-review PR awaiting CI polls GitHub gently — CI checks take
/// minutes, so a per-tick round-trip would be wasteful and rate-limit-hostile.
/// The sweep is *also* conditional inside
/// [`crate::ci_poll::scoped_ci_poll`]: it makes no gh call at all when nothing
/// is in review, and reads a PR whose checks have settled less often than this.
const CI_POLL_CADENCE: Duration = Duration::from_secs(30);

/// Run one scoped CI sweep for `project` when the cadence is due and the box is
/// online. On any in-review PR's pass/fail transition this emits a `ci` event
/// into the unified stream (see [`crate::ci_poll::scoped_ci_poll`]),
/// which the orchestrator reacts to like a review marker (merge on success,
/// bounce on failure). Best-effort: a sweep error is logged, never fatal.
///
/// Connectivity gated: a CI poll is a GitHub round-trip, so while the box is
/// offline we skip without consuming the cadence, retrying on the next tick
/// once connectivity returns.
fn maybe_poll_ci(
    project: &Project,
    state: &mut crate::ci_poll::ScopedCiState,
    last_poll: &mut Option<Instant>,
    is_online: impl Fn() -> bool,
) {
    let now = Instant::now();
    if let Some(prev) = last_poll {
        if now.duration_since(*prev) < CI_POLL_CADENCE {
            return;
        }
    }
    if !is_online() {
        // Don't burn the cadence while offline — retry as soon as we're back.
        return;
    }
    *last_poll = Some(now);
    if let Err(e) = crate::ci_poll::scoped_ci_poll(project, state) {
        tracing::warn!(project = %project.name, error = %e, "scoped CI poll failed");
    }
}

/// Run one GitHub-merge reconcile sweep for `project` when its cadence is due
/// and the box is online. Advances any review-category task whose PR was merged
/// on GitHub out-of-band straight to done (skipping the local merge), then frees
/// the review slot that was serving it. See
/// [`crate::zen::github_merge_reconcile`].
///
/// Cadence is `project.github_reconcile_interval_secs` (default 15 min); a `0`
/// interval disables the pass entirely (`github_reconcile_interval()` yields
/// `None`). Kept firmly off the 5s workspace-poll tick — one batched pass per
/// interval so a slow `gh` can't stall the workspace pollers, matching the
/// scoped CI poll's independent-clock design.
///
/// Connectivity gated: the sweep is a GitHub round-trip, so while the box is
/// offline it skips WITHOUT consuming the cadence, retrying next tick once
/// connectivity returns. Best-effort: a sweep or per-task error is logged inside
/// the orchestrator pass, never fatal to the poller.
fn maybe_github_reconcile(
    project: &Project,
    last_poll: &mut Option<Instant>,
    is_online: impl Fn() -> bool,
) {
    let Some(cadence) = project.github_reconcile_interval() else {
        // Disabled via `github_reconcile_interval_secs: 0`.
        return;
    };
    let now = Instant::now();
    if let Some(prev) = last_poll {
        if now.duration_since(*prev) < cadence {
            return;
        }
    }
    if !is_online() {
        // Don't burn the cadence while offline — retry as soon as we're back.
        return;
    }
    *last_poll = Some(now);
    match crate::zen::github_merge_reconcile(project) {
        Ok(reconciled) => {
            for r in reconciled {
                // The task is now done; free the review slot that was serving it
                // so the auto-loader can hand the slot its next task. The poller
                // makes no tmux layout / `review_ui` pane call
                // (`rt-daemon-layout-split`): it publishes the layout event a
                // client reacts to. On tmux the always-present dashboard sidebar
                // runs `close_review_window` — killing the slot pane and clearing
                // its status, exactly the accept flow's teardown — and a task on a
                // non-review slot (or none) stays a client-side no-op.
                shelbi_state::publish_layout(
                    &project.name,
                    shelbi_state::LayoutEvent::ReviewClosed {
                        workspace: r.workspace.clone().unwrap_or_default(),
                        task: r.task_id.clone(),
                    },
                );
            }
        }
        Err(e) => tracing::warn!(
            project = %project.name, error = %e,
            "github-merge reconcile pass failed"
        ),
    }
    crate::pr_record::refresh(project);
}

/// Per-project state for the external-issue reconcile pass: the poll watermark,
/// the last-seen column per issue (to compute a `from -> to` delta), a seeded
/// flag, and the heartbeat-derived cadence (current interval + when the next
/// poll is due). `Default` is the un-seeded, never-polled state a poller
/// (re)start begins from.
#[derive(Default)]
struct IssueReconcileSchedule {
    /// Live poll watermark threaded through successive `poll_changes` calls.
    cursor: Cursor,
    /// Last-seen shelbi column per issue id — the baseline a later external
    /// move is diffed against. Ephemeral in-memory sync state (plan D3: not a
    /// disk content cache), re-seeded from the board on the first sweep.
    seen_status: HashMap<String, Column>,
    /// False until the first sweep snapshots the board as the baseline.
    seeded: bool,
    /// Current back-off interval (base heartbeat interval, doubling toward the
    /// heartbeat max while the board is quiescent). `None` until the first sweep.
    interval: Option<Duration>,
    /// When the next poll is due. `None` means "due now" (first tick / restart).
    next_attempt: Option<Instant>,
}

/// One event the reconcile pass will append to `events.log` for a change
/// `poll_changes` surfaced. Split from the append so [`plan_issue_reconcile`]'s
/// decision (what a change *means*) is unit-testable without disk or `gh`.
#[derive(Debug, PartialEq, Eq)]
enum IssueReconcileEvent {
    /// A human moved the issue on the tracker: a `from -> to` status transition
    /// (close → done, reopen/relabel → the matching status).
    Transition {
        id: String,
        workflow: String,
        from: Column,
        to: Column,
    },
    /// A tracker issue Shelbi didn't create was first seen past the reconcile
    /// baseline: a card adopted onto the board, in whatever status it was
    /// filed. No prior column exists, so this is a creation, not a move: it is
    /// emitted as a `column -> column` event (`from == to`), mirroring
    /// `issue add`, so downstream consumers see it (auto-dispatch keys off
    /// `to_category=ready`; a backlog card's digest carries the `zen_eligible`
    /// a Zen orchestrator scans on).
    Adopted {
        id: String,
        workflow: String,
        column: Column,
    },
    /// A new comment landed on the tracker.
    Comment {
        id: String,
        comment_id: String,
        author: Option<String>,
    },
}

/// Pure core: fold a batch of `poll_changes` results against the last-seen
/// column per issue, producing the reconcile events to emit and advancing
/// `seen` to the new baseline. The decision rules:
///
/// - **Upsert whose column changed** (`from != to`) → a `Transition` event: the
///   external close/reopen/relabel, reconciled as the matching board move —
///   *unless* `recorded_target` proves the hub itself made the move. When the
///   event log's most recent transition for the issue already lands it at the
///   new column (a ready-marker handoff, an orchestrator `shelbi issue move`, a
///   dispatch — every hub-driven move appends its own transition), re-emitting
///   would double-count the one move, so the baseline advances silently instead.
/// - **Upsert we have no prior column for** → an `Adopted` creation event, in
///   any status, `backlog` included. An issue filed on the tracker by someone
///   else (a teammate, another agent) never fired a move event, so without it
///   the orchestrator never hears of the card: one in an actionable lane (a
///   `ready`-category `todo`, `in_progress` / `review` / terminal) would sit
///   idle past `to_category=`-keyed auto-dispatch, and one in `backlog` would
///   never prompt a Zen scan. Emit the same creation event `issue add` does
///   (`from == to == the adopted status`, no fabricated source column) so the
///   two paths behave identically — *unless* `recorded_target` proves the hub
///   itself placed the card (its own `issue add` already emitted a creation
///   event, in every status), in which case re-emitting would double-count it.
///   This fires once per card: the seed records every card already on the
///   board, and a sighting records its column, so a later poll of the same
///   card is an unchanged upsert.
/// - **Upsert whose column is unchanged** (a body / priority edit) → record the
///   baseline, emit nothing.
/// - **New comment** → a `Comment` event, always (plan D4).
///
/// `recorded_target(id)` returns the status the event log's most recent
/// transition for `id` landed it in, or `None` when the log records no
/// transition for it. It is the hub-vs-external discriminator: a github board
/// move whose target the event log already records was made by shelbi, so it is
/// suppressed; a github move with no matching hub transition (a human changing
/// the status on github.com) is genuinely external and reconciled.
///
/// Split out so tests drive it with in-memory fixtures, mirroring
/// [`tasks_are_quiescent`] / the orchestrator's `reconcile_candidates_with`.
fn plan_issue_reconcile(
    changes: Vec<IssueChange>,
    seen: &mut HashMap<String, Column>,
    recorded_target: impl Fn(&str) -> Option<Column>,
) -> Vec<IssueReconcileEvent> {
    let mut out = Vec::new();
    for change in changes {
        match change {
            IssueChange::Upserted(issue) => {
                let task = issue.task;
                let to = task.column.clone();
                if let Some(from) = seen.get(&task.id) {
                    // Suppress a move the hub made itself: the event log's latest
                    // transition for this issue already records it landing at
                    // `to`, so a reconcile transition would be a duplicate of the
                    // move that emitted that record.
                    let hub_originated = recorded_target(&task.id).as_ref() == Some(&to);
                    if *from != to && !hub_originated {
                        out.push(IssueReconcileEvent::Transition {
                            id: task.id.clone(),
                            workflow: task
                                .workflow
                                .clone()
                                .unwrap_or_else(|| DEFAULT_WORKFLOW_NAME.to_string()),
                            from: from.clone(),
                            to: to.clone(),
                        });
                    }
                } else if recorded_target(&task.id).as_ref() != Some(&to) {
                    // First sighting of a card filed outside Shelbi: an
                    // adoption. Emit a creation event so the orchestrator hears
                    // of it (auto-dispatch keys on `to_category=`, a Zen scan on
                    // the digest after it), unless the hub's own `issue add`
                    // already emitted one (recorded_target lands it at `to`).
                    out.push(IssueReconcileEvent::Adopted {
                        id: task.id.clone(),
                        workflow: task
                            .workflow
                            .clone()
                            .unwrap_or_else(|| DEFAULT_WORKFLOW_NAME.to_string()),
                        column: to.clone(),
                    });
                }
                seen.insert(task.id, to);
            }
            IssueChange::CommentAdded { issue_id, comment } => {
                out.push(IssueReconcileEvent::Comment {
                    id: issue_id,
                    comment_id: comment.id,
                    author: comment.author,
                });
            }
        }
    }
    out
}

/// Publish a card the reconcile pass is about to report as adopted into the
/// board index, the write-through a mutation does. The daemon's board refresh
/// runs on its own cadence and may not have read the new card yet, and both the
/// adoption line's `owner=` and the digest after it (`zen_eligible`, what makes
/// a Zen orchestrator scan a new backlog card) read the index. A card in a
/// terminal status stays out: the index holds the open board only. Best-effort:
/// a failed patch leaves the next board refresh to add the card.
fn publish_adopted_issue(project: &str, issue: &shelbi_state::IssueFile) {
    let column = &issue.task.column;
    let category = shelbi_state::load_project_statuses(project)
        .ok()
        .and_then(|statuses| statuses.get(column.as_str()).map(|s| s.category))
        .unwrap_or_else(|| column.category());
    if matches!(category, StatusCategory::Done | StatusCategory::Archived) {
        return;
    }
    if let Err(e) = shelbi_state::patch_board_index_issue(project, issue) {
        tracing::debug!(project = %project, task = %issue.task.id, error = %e, "issue-reconcile: publishing an adopted card failed");
    }
}

/// Snapshot the board's current columns + high-water `updated_at` as the
/// reconcile baseline, without emitting anything. One `list()` call at seed
/// time; the watermark it derives means the first steady-state `poll_changes`
/// only surfaces edits made strictly after the snapshot.
fn seed_issue_reconcile(store: &dyn IssueStore) -> shelbi_core::Result<(Cursor, HashMap<String, Column>)> {
    let board = store.list()?;
    // The store picks the watermark: a split board keeps one per half.
    let cursor = store.seed_cursor(&board);
    let seen = board
        .into_iter()
        .map(|tf| (tf.task.id, tf.task.column))
        .collect();
    Ok((cursor, seen))
}

/// Choose the reconcile pass's next interval, mirroring the heartbeat's
/// adaptive back-off exactly (plan §6 — "back off on the quiescent heartbeat
/// like the orchestrator already does"): hold at `standard` while the board has
/// supervisable work in flight, otherwise double the current interval, capped at
/// `max` and floored at `standard`.
fn next_reconcile_interval(
    project: &Project,
    current: Duration,
    standard: Duration,
    max: Duration,
) -> Duration {
    backoff_interval(board_is_quiescent(project), current, standard, max)
}

/// Pure back-off arithmetic shared by the reconcile cadence: hold at `standard`
/// while busy, else double `current` capped at `max` and floored at `standard`.
/// The same "double, capped at max" step [`maybe_emit_heartbeat`] applies.
fn backoff_interval(quiescent: bool, current: Duration, standard: Duration, max: Duration) -> Duration {
    if quiescent {
        current.saturating_mul(2).min(max).max(standard)
    } else {
        standard
    }
}

/// Append one reconcile event to `events.log`. Best-effort: a write failure is
/// logged, never fatal to the poller (the watermark still advanced, so the pass
/// won't loop on the same change).
fn emit_issue_reconcile_event(project: &str, ev: IssueReconcileEvent) {
    match ev {
        IssueReconcileEvent::Transition {
            id,
            workflow,
            from,
            to,
        } => {
            if let Err(e) = append_task_event(
                project,
                &id,
                &workflow,
                from.clone(),
                to.clone(),
                EXTERNAL_ISSUE_RECONCILE_CAUSE,
            ) {
                tracing::warn!(project = %project, task = %id, error = %e, "issue-reconcile: append transition failed");
            } else {
                tracing::info!(
                    project = %project, task = %id, from = %from.as_str(), to = %to.as_str(),
                    "issue-reconcile: external move reconciled into the event log"
                );
            }
        }
        IssueReconcileEvent::Adopted {
            id,
            workflow,
            column,
        } => {
            // A creation, not a move: emit `column -> column` so the line reports
            // the card came into existence in that status (no fabricated source),
            // mirroring `issue add`. `append_task_event` resolves `to_category=`
            // through the project's statuses catalog, so a custom status's real
            // category rides the line.
            if let Err(e) = append_task_event(
                project,
                &id,
                &workflow,
                column.clone(),
                column.clone(),
                ISSUE_ADOPTION_CAUSE,
            ) {
                tracing::warn!(project = %project, task = %id, error = %e, "issue-reconcile: append adoption failed");
            } else {
                tracing::info!(
                    project = %project, task = %id, status = %column.as_str(),
                    "issue-reconcile: board adoption surfaced into the event log"
                );
            }
        }
        IssueReconcileEvent::Comment {
            id,
            comment_id,
            author,
        } => {
            if let Err(e) = append_issue_comment_event(project, &id, &comment_id, author.as_deref())
            {
                tracing::warn!(project = %project, task = %id, error = %e, "issue-reconcile: append comment failed");
            } else {
                tracing::info!(project = %project, task = %id, comment = %comment_id, "issue-reconcile: new comment surfaced into the event log");
            }
        }
    }
}

/// The external-issue reconcile pass's cadence bounds (standard, max). On the
/// heartbeat (v1) they are the heartbeat's, and `heartbeat: off` disables the
/// pass (`None`). The awareness system (v2) writes no periodic heartbeat, but
/// the pass keeps its own timer: the heartbeat config's bounds when set, else
/// the defaults, so `heartbeat: off` on v2 doesn't stop it.
fn issue_reconcile_bounds(project: &Project) -> Option<(Duration, Duration)> {
    let bounds = |hb: &shelbi_core::HeartbeatConfig| Some((hb.interval()?, hb.max()?));
    match project.orchestrator_awareness() {
        AwarenessMode::Heartbeat => bounds(&project.heartbeat),
        AwarenessMode::Awareness => {
            bounds(&project.heartbeat).or_else(|| bounds(&shelbi_core::HeartbeatConfig::default()))
        }
    }
}

/// Run one external-issue reconcile sweep for `project` when its heartbeat-driven
/// cadence is due and the box is online. Pulls edits made on the tracker itself
/// via [`IssueStore::poll_changes`] and reconciles each into `events.log`: an
/// external close/reopen/relabel becomes the matching `from -> to` transition, a
/// new comment becomes an issue-comment notice (plan §3 / D4).
///
/// Only remote backends need this — the `file_system` board is read directly and
/// every mutation already writes its own event at the mutation site, so this is a
/// clean no-op there. Remote backends are `github` and `linear`.
///
/// Cadence is derived from the project heartbeat (base interval, backing off to
/// the heartbeat max while the board is quiescent, exactly like
/// [`maybe_emit_heartbeat`]); `heartbeat: off` disables the pass, since the
/// heartbeat is the cadence source. Connectivity gated: while offline the sweep
/// skips WITHOUT consuming the cadence, retrying next tick. Best-effort
/// throughout — a store-resolve, seed, or poll failure is logged and retried,
/// never fatal to the poller.
fn maybe_reconcile_issues(
    project: &Project,
    schedule: &mut IssueReconcileSchedule,
    is_online: impl Fn() -> bool,
) {
    // File-system board: nothing to reconcile from a remote tracker. Clear the
    // schedule so flipping a project back to `file_system` at runtime stops the
    // pass immediately (mirrors the heartbeat's off-path reset).
    if project.issue_tracker.backend == IssueTrackerBackend::FileSystem {
        *schedule = IssueReconcileSchedule::default();
        return;
    }

    // Heartbeat off ⇒ no cadence source ⇒ pass disabled. Clear so re-enabling
    // the heartbeat re-seeds from the next tick.
    let Some((standard, max)) = issue_reconcile_bounds(project) else {
        *schedule = IssueReconcileSchedule::default();
        return;
    };

    let now = Instant::now();
    let current_interval = schedule.interval.unwrap_or(standard);
    if let Some(next) = schedule.next_attempt {
        if now < next {
            return;
        }
    }
    if !is_online() {
        // Don't burn the cadence while offline — retry as soon as we're back.
        return;
    }

    // The tracker half only: this pass reconciles moves made on the tracker
    // (a teammate, Linear's GitHub integration), while a local issue's moves
    // are Shelbi's own and already wrote their events. So a tracker project's
    // local issues are neither seeded nor reconciled here.
    let store = match shelbi_state::cached_tracker_store(&project.name, &project.issue_tracker) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(project = %project.name, error = %e, "issue-reconcile: store resolve failed");
            schedule.interval = Some(standard);
            schedule.next_attempt = Some(now + standard);
            return;
        }
    };

    // First sweep after (re)start: snapshot the board as the baseline and seed
    // the watermark, emitting nothing. External edits made while the hub was
    // down aren't retroactively reconciled — the accepted watermark tradeoff.
    if !schedule.seeded {
        match seed_issue_reconcile(store.as_ref()) {
            Ok((cursor, seen)) => {
                schedule.cursor = cursor;
                schedule.seen_status = seen;
                schedule.seeded = true;
            }
            Err(e) => {
                tracing::debug!(project = %project.name, error = %e, "issue-reconcile: seed failed (tracker unreachable?)");
                schedule.interval = Some(standard);
                schedule.next_attempt = Some(now + standard);
                return;
            }
        }
        let next_interval = next_reconcile_interval(project, current_interval, standard, max);
        schedule.interval = Some(next_interval);
        schedule.next_attempt = Some(now + next_interval);
        return;
    }

    // Steady state: pull the delta since the watermark and reconcile it.
    match store.poll_changes(&schedule.cursor) {
        Ok((mut changes, next_cursor)) => {
            // A tracker issue made local was canceled there by Shelbi's own
            // move, and the local issue is the one on the board: its cancel
            // isn't a move to reconcile.
            changes.retain(|c| !matches!(c, IssueChange::Upserted(tf) if shelbi_state::moved_away(tf)));
            // The hub-vs-external discriminator: the status each task's most
            // recent event-log transition landed it in. A github board move whose
            // target the log already records was made by shelbi itself (the
            // ready-marker handoff, an orchestrator `shelbi issue move`, a
            // dispatch — each appends its own transition), so reconciling it would
            // double-count the move. Loaded once per sweep, and only when there is
            // an upsert to weigh, so a comment-only or empty delta pays nothing. A
            // read failure yields an empty map, falling back to the prior
            // always-reconcile behavior rather than dropping a genuine move.
            let recorded = if changes
                .iter()
                .any(|c| matches!(c, IssueChange::Upserted(_)))
            {
                shelbi_state::latest_task_transition_targets(&project.name).unwrap_or_default()
            } else {
                HashMap::new()
            };
            // The cards this delta shows for the first time: the ones the plan
            // can adopt, kept to publish before their adoption line is written.
            let first_seen: HashMap<String, shelbi_state::IssueFile> = changes
                .iter()
                .filter_map(|c| match c {
                    IssueChange::Upserted(tf) if !schedule.seen_status.contains_key(&tf.task.id) => {
                        Some((tf.task.id.clone(), (**tf).clone()))
                    }
                    _ => None,
                })
                .collect();
            for ev in
                plan_issue_reconcile(changes, &mut schedule.seen_status, |id| recorded.get(id).cloned())
            {
                if let IssueReconcileEvent::Adopted { id, .. } = &ev {
                    if let Some(tf) = first_seen.get(id) {
                        publish_adopted_issue(&project.name, tf);
                    }
                }
                emit_issue_reconcile_event(&project.name, ev);
            }
            schedule.cursor = next_cursor;
        }
        Err(e) => {
            tracing::debug!(project = %project.name, error = %e, "issue-reconcile: poll_changes failed")
        }
    }

    let next_interval = next_reconcile_interval(project, current_interval, standard, max);
    schedule.interval = Some(next_interval);
    schedule.next_attempt = Some(now + next_interval);
}

/// Consider emitting one heartbeat for `project`. Called once per poller
/// tick. The rules from the spec land here:
///
/// 1. **Off** — `HeartbeatConfig::Off` skips every tick and also clears the
///    schedule so a project that toggles `heartbeat: off` while the poller is
///    running stops emitting immediately.
/// 2. **Crash-safe cadence** — the first attempt fires one standard interval
///    after the poller observed the config (not from the wall clock or the
///    previous run's last write), so a restart mid-interval doesn't catch up
///    missed slots.
/// 3. **Reset on any real event, but bounded** — if `events.log` advanced past
///    our own last heartbeat write, a real event (task transition, workspace
///    state change, dispatch, user action) already woke the orchestrator: skip
///    this emission *and* reset the back-off to standard so the sweep is prompt
///    again. Crucially this skip is bounded by a hard deadline of
///    `window_start + standard` — the emission can be *deferred* within the
///    current window but never *starved*. On a continuously-active board every
///    tick trips this branch, and an unbounded skip is exactly the regression
///    that left a busy hub with zero heartbeats for 30+ hours; the deadline
///    guarantees a heartbeat still lands at least every `standard` while work
///    flows. Past the deadline we fall through and emit despite the activity.
/// 4. **Adaptive back-off** — otherwise emit, then choose the next interval:
///    `standard` while any supervisable work is in flight (an active/ready/
///    review task — even one emitting no events, which is exactly when the
///    sweep earns its keep), or `min(interval * 2, max)` while the board is
///    quiescent. So a fully idle board relaxes `standard → 2× → 4× → … → max`.
///    Each emission re-anchors `window_start` to "now", opening a fresh window.
/// 5. **Self-heal a wedged schedule** — before anything else, a `next_attempt`
///    sitting more than `max` in the future (a legacy/stuck state, a resumed
///    clock oddity) is clamped back to `now + max`, so "next due" can never
///    recede indefinitely and the emitter recovers on the next tick without a
///    manual state edit.
/// 6. **Paused while offline, but bounded** — if `is_online()` returns false at
///    emit time, skip silently (a heartbeat the orchestrator can't act on is
///    noise). The schedule advances so we don't probe every tick, but the defer
///    is capped at the same `window_start + standard` deadline the event
///    debounce uses and the cadence snaps back to standard: a single
///    connectivity blip on a quiescent board backed off toward `max` costs at
///    most one `standard`, never a full `max`. Emission resumes on the first due
///    tick after connectivity is back.
fn maybe_emit_heartbeat(
    project: &Project,
    schedule: &mut HeartbeatSchedule,
    is_online: impl Fn() -> bool,
) {
    // `interval()` / `max()` both yield `Some` iff heartbeats are on, so this
    // one destructure gates the whole function on the config being enabled.
    let (Some(standard), Some(max)) = (project.heartbeat.interval(), project.heartbeat.max())
    else {
        // Heartbeat off — clear the schedule so flipping it back on re-seeds
        // from the next tick rather than firing a stale due.
        *schedule = HeartbeatSchedule::default();
        return;
    };

    let now = Instant::now();
    let current_interval = schedule.interval.unwrap_or(standard);
    let Some(mut next) = schedule.next_attempt else {
        // First tick after start (or after the config flipped from
        // off → on): schedule the first attempt one standard interval out.
        // Record the current log mtime as the baseline so pre-existing
        // history isn't later mistaken for a fresh event, and anchor the
        // cadence window at "now" so the debounce below has a deadline.
        schedule.next_attempt = Some(now + standard);
        schedule.interval = Some(standard);
        schedule.window_start = Some(now);
        schedule.last_log_mtime = events_log_mtime();
        return;
    };

    // Self-heal: a `next_attempt` more than `max` in the future can never
    // become due on a sane cadence — a wedged/legacy schedule or a clock
    // oddity across a resume. Clamp it so "next due" can never recede past one
    // `max` from now; the emitter then recovers on the next tick with no
    // manual state edit.
    if next > now + max {
        next = now + max;
        schedule.next_attempt = Some(next);
    }

    if now < next {
        return;
    }

    // Reset on any real event, bounded: if events.log advanced past our
    // baseline, something real happened since our last action and already
    // served as the orchestrator's trigger — so skip this emission (debounce)
    // and snap the cadence back to standard. But only *defer*, never *starve*:
    // the skip is capped at `window_start + standard`. On a busy board every
    // tick trips this branch, and pushing the attempt out unconditionally (the
    // old behaviour) is what silently killed the heartbeat for 30+ hours. Once
    // that deadline passes we fall through and emit despite the activity, so a
    // continuously-active board still gets a heartbeat every `standard`.
    if external_event_since(schedule.last_log_mtime) {
        // Legacy schedules that predate `window_start` fall back to
        // "one interval ago" so the deadline is still bounded.
        let window_start = schedule.window_start.unwrap_or(now - current_interval);
        let deadline = window_start + standard;
        if now < deadline {
            schedule.interval = Some(standard);
            // Clamp to the window deadline so repeated events can't push the
            // attempt forward forever; `now + standard` only matters when the
            // window opened so recently that the deadline is still ahead of it.
            schedule.next_attempt = Some(deadline.min(now + standard));
            schedule.last_log_mtime = events_log_mtime();
            return;
        }
        // Deadline passed — the safety net wins over the debounce. Fall
        // through and emit; the emission re-anchors the window below.
    }

    if !is_online() {
        // Offline: emit nothing (a heartbeat the orchestrator can't act on is
        // pure noise) but keep the schedule advancing so we don't probe every
        // supervisor tick. Bound the defer by the *same* reset-on-event window
        // deadline the debounce above uses: on a quiescent board backed off
        // toward `max`, advancing by `current_interval` (which can be `max`)
        // let a single connectivity blip suppress the heartbeat for a whole
        // `max` interval. Snap the cadence back to standard and retry within
        // one `standard` (never past the window deadline) so a brief blip costs
        // at most a standard interval, not a full `max`.
        let window_start = schedule.window_start.unwrap_or(now - current_interval);
        let deadline = window_start + standard;
        schedule.interval = Some(standard);
        schedule.next_attempt = Some(if now < deadline {
            deadline.min(now + standard)
        } else {
            now + standard
        });
        return;
    }

    write_heartbeat_digest(project, schedule, now);
    // Advance the baseline to our own write's mtime so the next tick can tell
    // it apart from a real event, and re-anchor the cadence window at "now" so
    // the reset-on-event deadline is measured from this emission.
    schedule.last_log_mtime = events_log_mtime();
    schedule.window_start = Some(now);

    // Choose the next cadence: hold at standard while there's supervisable
    // work in flight, back off (double, capped at max) while quiescent.
    let next_interval = if board_is_quiescent(project) {
        current_interval.saturating_mul(2).min(max).max(standard)
    } else {
        standard
    };
    schedule.interval = Some(next_interval);
    schedule.next_attempt = Some(now + next_interval);
}

/// The supervisor tick's timer half of event delivery: the periodic heartbeat
/// on `orchestrator.awareness: heartbeat` (v1, [`maybe_emit_heartbeat`],
/// unchanged), nothing on `awareness` (v2), whose timer stands down. Switching
/// to v1 forgets the v2 digest cursor.
fn heartbeat_timer_tick(
    project: &Project,
    heartbeat: &mut HeartbeatSchedule,
    digest: &mut AwarenessDigest,
    is_online: impl Fn() -> bool,
) {
    match project.orchestrator_awareness() {
        AwarenessMode::Heartbeat => {
            *digest = AwarenessDigest::default();
            maybe_emit_heartbeat(project, heartbeat, is_online);
        }
        AwarenessMode::Awareness => heartbeat.stand_down(),
    }
}

/// Write one heartbeat line carrying the board digest: `zen_eligible`,
/// `idle_workspaces`, the low-disk tokens and the Zen cue. The heartbeat (v1)
/// writes it on its timer ([`maybe_emit_heartbeat`]); the awareness system
/// (v2) only right after a board line ([`maybe_emit_awareness_digest`]). Both
/// share `schedule`'s Zen cadence and last warm idle count.
fn write_heartbeat_digest(project: &Project, schedule: &mut HeartbeatSchedule, now: Instant) {
    // Both counts are computed fresh so the heartbeat is accurate at emit time.
    // A read failure shouldn't sink the heartbeat — `zen_eligible` falls back to
    // 0, which the orchestrator treats as "nothing to do" (a silent ack), the
    // same as a genuinely quiet board.
    let zen_eligible = crate::zen::mechanically_eligible(project)
        .map(|ids| ids.len())
        .unwrap_or(0);
    // `idle_workspaces` is read through the cached issue store and gated on
    // board freshness. On a warm read it is recomputed and remembered; on a
    // stale/cold/failed read (a rate-limit park, a cold cache) we reuse the last
    // warm count rather than a stale board that would report every workspace
    // idle. With no warm read yet, fall back to 0 (the quiet-board default).
    let idle_workspaces = match shelbi_state::idle_workspace_count_warm(project) {
        Ok(Some(count)) => {
            schedule.last_warm_idle = Some(count);
            count
        }
        _ => schedule.last_warm_idle.unwrap_or(0),
    };
    // Zen-pairing: only while Zen Mode is On does the heartbeat carry a
    // `zen=on` marker and (on two cadences) a re-injected reminder of what
    // Zen means. Off / paused / an unreadable state.json all leave the line
    // in its plain shape. Computed here — the cadence counters live in the
    // schedule — so the summary/reread decision is one place, not inline.
    let zen_cue = zen_heartbeat_cue(project, schedule, now);
    // Low-disk warning: probe the volume holding the hub's `work_dir` and pass
    // the free bytes only when they fall below the configured threshold, so the
    // heartbeat stays quiet above it. A non-local-only fleet or an unprobeable
    // volume yields `None` (quiet).
    let disk_low = low_disk_free_bytes(project);
    if let Err(e) =
        append_heartbeat_event(&project.name, zen_eligible, idle_workspaces, zen_cue, disk_low)
    {
        tracing::warn!(
            project = %project.name,
            error = %e,
            "append_heartbeat_event failed",
        );
    }
}

/// Consider writing the awareness system's (v2) board digest for `project`.
/// Called once per supervisor tick, after the awareness tick, while the
/// project is on `orchestrator.awareness: awareness`.
///
/// Scans the `events.log` lines appended since the last tick and writes one
/// heartbeat digest ([`write_heartbeat_digest`]) when any of them is a board
/// transition or a reminder / job / overdue line for this project
/// ([`shelbi_state::is_awareness_digest_trigger`]); a burst within one tick
/// gets a single digest, and a quiet board gets none. The digest's own line
/// is a heartbeat, so it never triggers another. The first tick seeds the cursor at the log's head, and a cursor the log
/// rotated past re-seeds there too, answering nothing. Best-effort: a read
/// failure skips the tick.
fn maybe_emit_awareness_digest(project: &Project, schedule: &mut HeartbeatSchedule, digest: &mut AwarenessDigest) {
    let Ok(head) = shelbi_state::event_log_head() else {
        return;
    };
    let Some(cursor) = digest.cursor else {
        digest.cursor = Some(head);
        return;
    };
    if head <= cursor {
        // Nothing new (or a head behind the cursor, which a monotonic log
        // never shows): keep the later of the two.
        digest.cursor = Some(cursor.max(head));
        return;
    }
    let read = match shelbi_state::read_event_log_from(cursor) {
        Ok(read) => read,
        Err(e) => {
            tracing::debug!(project = %project.name, error = %e, "awareness digest: re-seeding the cursor");
            digest.cursor = Some(head);
            return;
        }
    };
    // Only whole lines: an unterminated tail is read again next tick.
    let whole = read.bytes.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    digest.cursor = Some(read.start + whole as u64);
    let text = String::from_utf8_lossy(&read.bytes[..whole]);
    if text
        .lines()
        .any(|line| shelbi_state::is_awareness_digest_trigger(line, &project.name))
    {
        // The digest's own line lands past the cursor; the next scan reads it
        // with whatever else arrived meanwhile, and a heartbeat never triggers.
        write_heartbeat_digest(project, schedule, Instant::now());
    }
}

/// Free bytes on the volume holding the hub's `work_dir`, but only when they
/// are below the project's configured low-disk threshold — otherwise `None`,
/// so the heartbeat and status stay quiet above the threshold.
///
/// The hub machine is the one whose disk fills with build output, so the probe
/// targets the local machine's `work_dir`. When the fleet has no local machine,
/// or the volume can't be probed (`statvfs` unavailable/failed), the result is
/// `None` and no warning is emitted.
pub(crate) fn low_disk_free_bytes(project: &shelbi_core::Project) -> Option<u64> {
    low_disk_free_bytes_with(project, shelbi_state::disk::free_space_bytes)
}

/// Core of [`low_disk_free_bytes`] with the free-space probe injected, so a
/// test can feed a fixed byte count rather than racing two separate live reads
/// of a real volume (any write between the two breaks an exact-equality check).
/// `probe` returns the volume's free bytes, or `None` when it can't be read.
fn low_disk_free_bytes_with(
    project: &shelbi_core::Project,
    probe: impl FnOnce(&std::path::Path) -> Option<u64>,
) -> Option<u64> {
    let work_dir = project
        .machines
        .iter()
        .find(|m| matches!(m.kind, shelbi_core::MachineKind::Local))
        .map(|m| m.work_dir.as_path())?;
    let free = probe(work_dir)?;
    (free < project.disk.low_free_bytes()).then_some(free)
}

/// Decide the Zen reminder to attach to this heartbeat and advance the Zen
/// cadence counters in `schedule`. Called only from the emit path of
/// [`maybe_emit_heartbeat`], so every call corresponds to a heartbeat that
/// is actually being written.
///
/// Returns `None` — a plain heartbeat with no `zen=on` marker at all — when
/// Zen Mode is not `On` (off, paused, or an unreadable `state.json`), and
/// resets the Zen cadence so a later off→on re-enable starts clean. When Zen
/// is `On`, advances `zen_heartbeats` and returns, in priority order:
///
/// 1. [`ZenHeartbeatCue::Reread`] once at least [`ZEN_REREAD_INTERVAL`] has
///    elapsed since the last full re-read injection (the deeper hourly
///    refresh, which subsumes the summary);
/// 2. [`ZenHeartbeatCue::Summary`] on every
///    [`ZEN_SUMMARY_EVERY_N_HEARTBEATS`]th Zen heartbeat — the one-line
///    `zenmode.md` summary read *fresh* so a user's edit to the first line
///    shows up without a reload, degrading to `Plain` if it can't be read;
/// 3. [`ZenHeartbeatCue::Plain`] (bare `zen=on`) on the ticks in between.
fn zen_heartbeat_cue(
    project: &Project,
    schedule: &mut HeartbeatSchedule,
    now: Instant,
) -> Option<ZenHeartbeatCue> {
    let zen_on = read_state(&project.name)
        .map(|s| s.zen_mode == ZenModeState::On)
        .unwrap_or(false);
    if !zen_on {
        schedule.zen_heartbeats = 0;
        schedule.zen_last_reread = None;
        return None;
    }

    schedule.zen_heartbeats = schedule.zen_heartbeats.saturating_add(1);

    // Seed the re-read timer on the first Zen heartbeat so the first re-read
    // waits a full interval rather than firing immediately.
    let reread_due = match schedule.zen_last_reread {
        None => {
            schedule.zen_last_reread = Some(now);
            false
        }
        Some(t) => now.saturating_duration_since(t) >= ZEN_REREAD_INTERVAL,
    };
    if reread_due {
        schedule.zen_last_reread = Some(now);
        return Some(ZenHeartbeatCue::Reread);
    }

    if schedule.zen_heartbeats.is_multiple_of(ZEN_SUMMARY_EVERY_N_HEARTBEATS) {
        return match read_zenmode_summary(&project.name) {
            Ok(Some(summary)) => Some(ZenHeartbeatCue::Summary(summary)),
            _ => Some(ZenHeartbeatCue::Plain),
        };
    }

    Some(ZenHeartbeatCue::Plain)
}

/// True iff `events.log` advanced past `baseline` — i.e. a real event landed
/// since our last action (seed / emit / reset). `baseline` is the mtime
/// recorded at that action; the seed records it up front so pre-existing
/// history never counts as fresh activity. A `None` baseline paired with an
/// existing log means the log appeared *after* the seed observed none — that's
/// a genuine new event (this is the debounce-after-a-transition case).
fn external_event_since(baseline: Option<SystemTime>) -> bool {
    match (baseline, events_log_mtime()) {
        // Log advanced strictly past the baseline → a real event.
        (Some(prev), Some(cur)) => cur > prev,
        // Baseline saw no log, but one exists now → it was created since → new.
        (None, Some(_)) => true,
        // No log on disk → nothing has happened.
        (_, None) => false,
    }
}

/// True iff the board has no supervisable work in flight. "In flight" is any
/// task in an active (`in_progress`), ready/queued (`todo`), or handoff
/// (`review`) column — the positions a silently-stuck task can hide in, and
/// which cover a pending-load review and an in-flight Zen merge (both operate
/// on a `review` task). Backlog and done don't count: backlog is waiting, not
/// in flight, and done is terminal. A read error is treated as *not*
/// quiescent, so a transient failure never accelerates the back-off past the
/// standard cadence. Derived from the same `list_tasks` pass the payload makes.
fn board_is_quiescent(project: &Project) -> bool {
    let Ok(tasks) = list_issues(project) else {
        return false;
    };
    tasks_are_quiescent(&tasks)
}

/// The board's non-terminal issues for `project`, read from the daemon-owned
/// `board-index.json` (`Plans/github-issue-caching-and-rate-limits.md` §5) via
/// the shared [`shelbi_state::read_board`] helper — never a per-pane backend
/// sweep, so a `shelbi __sidebar`/`__tasks` pane's poller issues no `gh api` of
/// its own. On a remote backend the index is exactly the open board; on a
/// `file_system` project (no daemon) it is the cheap local read.
///
/// Backs quiescence and active-workspace scans, which only ever look at active
/// cards, so the open board is all they need.
fn list_issues(project: &Project) -> shelbi_core::Result<Vec<shelbi_state::IssueFile>> {
    Ok(shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)?.into_issues())
}

/// The whole board **only when the daemon-owned index reads warm**
/// ([`shelbi_state::BoardState::Warm`]): `Some(board)` when the published
/// `board-index.json` is fresh, `None` when it is stale (the daemon is lagging),
/// cold (none published yet), or the read failed. Destructive poller paths read
/// through this so a stale/failed board — which cannot prove a card is gone —
/// never drives a reap. A `file_system` board always reads warm, so it is
/// unaffected. Like [`list_issues`] this reads the index, not the backend.
fn warm_board(project: &Project) -> Option<Vec<shelbi_state::IssueFile>> {
    match shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker) {
        Ok(shelbi_state::BoardState::Warm(board)) => Some(board),
        _ => None,
    }
}

/// Read one issue through the project's configured (cached) [`IssueStore`],
/// mapping a missing issue to an error so callers keep the `Result<IssueFile>`
/// shape the old `load_task` free function had (a missing card was an `Err`
/// there too).
fn load_issue(project: &Project, id: &str) -> shelbi_core::Result<shelbi_state::IssueFile> {
    shelbi_state::issue_store_for_project(project)?
        .get(id)?
        .ok_or_else(|| shelbi_core::Error::Other(format!("issue `{id}` not found")))
}

/// Pure core of [`board_is_quiescent`]. Split out so unit tests can drive it
/// with in-memory fixtures without touching disk or `SHELBI_HOME`.
fn tasks_are_quiescent(tasks: &[shelbi_state::IssueFile]) -> bool {
    !tasks.iter().any(|tf| {
        // Quiescent = nothing ready/active/in-handoff. Keyed off the
        // semantic category so a workflow that renames these statuses still
        // counts; terminal (done/archived) and backlog tasks don't.
        matches!(
            tf.task.column.category(),
            StatusCategory::Ready | StatusCategory::Active | StatusCategory::Handoff
        )
    })
}

/// Default connectivity probe used by the poller. TCP-connects to
/// `1.1.1.1:443` with a 1 s timeout — Cloudflare's anycast resolver, a
/// raw IP so we don't trip on local DNS being the first thing to die on
/// a captive portal. A successful connect (the TLS handshake never
/// runs) is enough signal that the box has an upstream route.
///
/// Runs at most once per `heartbeat` interval (default 3 min) on the
/// supervisor thread, so the 1 s blocking cost only matters when we're
/// already offline — the round-trip on a healthy connection is well
/// under 50 ms.
fn online_probe() -> bool {
    let addr: SocketAddr = ([1, 1, 1, 1], 443).into();
    TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
}

/// Last-modified time of `events.log`, or `None` if the file doesn't exist
/// yet. Any other I/O hiccup also maps to `None` — the caller treats "unknown
/// mtime" conservatively (see [`external_event_since`]), and a transient stat
/// failure shouldn't be read as a real event.
fn events_log_mtime() -> Option<SystemTime> {
    let path = events_log_path().ok()?;
    std::fs::metadata(&path).and_then(|m| m.modified()).ok()
}

/// Look at one workspace and act on what it says. `false` when its machine
/// couldn't be asked whether the worker is running, or whether it left a ready
/// marker (the two go over different connections, and either can be out).
#[allow(clippy::too_many_arguments)]
fn poll_one(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    last_known: &mut Option<WorkspaceState>,
    last_dialog: &mut Option<String>,
    unknown_dialog_streak: &mut u32,
    idle_debounce_streak: &mut u32,
    last_agent_exited: &mut bool,
    supervision: &mut SupervisionState,
    limit_resume: &mut LimitResumeState,
    orphan_reap: &mut OrphanReap,
    reap_wedged_streak: &mut HashMap<String, u32>,
) -> bool {
    let generation = crate::switch::session_generation(&project.name, &workspace.name);
    // Gate the whole tick before reading/consuming ready or transition
    // markers. Under a mismatch those durable markers stay in place, and the
    // next compatible tick applies each one once. This also covers workspace
    // status writes, event appends, and pane supervision later in the tick.
    if let Err(e) = shelbi_state::ensure_daemon_matches_for_mutation() {
        tracing::debug!(
            project = %project.name,
            workspace = %workspace.name,
            error = %e,
            "poller mutations paused for daemon mismatch",
        );
        return true;
    }
    let Some(machine) = project.machine(&workspace.machine) else {
        return true;
    };
    let host = machine.host();
    let Ok(addr) = crate::workspace::workspace_target(project, workspace) else {
        return true;
    };

    // Reap any "alive but not listening" zombie session left beside this slot's
    // live session — a predecessor whose listener died but whose process (and
    // lock) lingers, so discovery keeps offering it beside its replacement. Left
    // around it is an attach a client can land on and fail
    // (`rt-re-entering-a-review-fails-to-attach`). Done up front, before the
    // review-slot short-circuit below, so it covers review agent slots too (the
    // exact case in the bug); it only fires when a newer live sibling exists, so
    // it never reaps the slot's one good session.
    maybe_reap_zombie_sessions(project, workspace, &host, &addr, reap_wedged_streak);

    // Ready handoff is a file marker the workspace writes when it's done, read
    // independently of the pane title. We check it *before* the pane-title
    // state below (and unconditionally, even if the pane has since died or
    // Claude has overwritten its title) so nothing the agent's UI does can
    // hide the signal. `addr` is threaded in so a dev workspace whose task we
    // just handed off can close its own session immediately (spec §16).
    //
    // On a remote machine, one `ssh` first says which of the four marker files
    // (ready and transition, each at its current and legacy path) exist, so
    // the reads below start a `cat` only for those: four `ssh` per idle remote
    // workspace per tick become one. Scoped to these two passes.
    let markers = [
        crate::workspace::workspace_ready_marker(machine, workspace),
        crate::workspace::legacy_workspace_ready_marker(machine, workspace),
        crate::workspace::workspace_transition_marker(machine, workspace),
        crate::workspace::legacy_workspace_transition_marker(machine, workspace),
    ];
    let looked = crate::workspace::look_for_markers(&host, &markers);
    let asked = maybe_apply_ready_handoff(project, workspace, machine, &host, &addr);

    // Agent-initiated status transition (bounce / send-back). A reviewer or
    // gate agent writes a transition marker naming its own task and a target
    // status; the poller validates the requested edge against the workflow and,
    // if allowed, applies it. Checked right after the forward ready handoff and
    // independently of the pane title, for the same reason: nothing the agent's
    // UI does can hide a file-based signal.
    maybe_apply_transition(project, workspace, machine, &host, &addr);
    drop(looked);

    // Review-slot serving detection. A `review`-tagged slot runs the workflow's
    // serve recipe (e.g. `npm run dev`), so its pane title is the dev server's,
    // never a `shelbi:<state>` marker — the title path below would parse nothing
    // and return, leaving the slot forever "hasn't been polled" and stuck under
    // Queued for Review even while the server is up. Run the recipe's `ready:`
    // probe ourselves: when it passes we write the review-loaded marker (so the
    // sidebar promotes the task to Ready for Review, deterministically, without
    // depending on the agent remembering to) and record the `serving` sub-state.
    // When a review slot's task is resolved we reap the orphaned server. Handled
    // here for both auto-loaded and human-loaded review tasks — they differ only
    // in who set `assigned_to`, which this reads the same way. Returns `true`
    // when it took authoritative action; a not-yet-serving slot falls through so
    // its Review agent pane is still observed normally (loading / blocked /
    // paused / dialogs).
    if project.effective_tags(workspace).contains("review")
        && handle_review_slot(project, workspace, machine, &host, &addr, last_known)
    {
        return asked;
    }

    // No pane → no marker. The display-message call would fail anyway,
    // but checking up-front keeps stderr noise out of the log.
    let alive = match crate::workspace::workspace_pane_liveness(&host, &addr) {
        Liveness::Alive => true,
        Liveness::Dead => false,
        // The machine couldn't be asked (an SSH relay blip). The session is
        // most likely still running, so this says nothing about the pane: end
        // the tick with every latch intact, a scheduled limit-resume above all.
        // It fires on the first tick the machine answers again.
        Liveness::Unreachable { reason } => {
            tracing::debug!(
                project = %project.name,
                workspace = %workspace.name,
                reason,
                "keeping pane state until the machine answers",
            );
            return false;
        }
    };

    // Auto-restart supervision runs off this same liveness read (it's the
    // backstop for a lost `pane_alive=false` event): a pane that crashed with
    // a task still assigned gets relaunched and re-dispatched here.
    maybe_supervise_workspace(project, workspace, &host, &addr, alive, supervision);

    if !alive {
        // The pane is gone (dispatch teardown, crash, or normal exit). Any
        // dialog we were tracking can't be "cleared" in a meaningful way —
        // pane death has its own `pane_alive=false` event — so just drop the
        // stuck-state so a respawned pane re-detects from scratch. Same for
        // a pending limit-resume: there's no pane left to nudge. Drop the
        // orphan grace clock too: a respawned pane (crash restart or a fresh
        // dispatch onto this slot) must start its own grace window, not inherit
        // a stale one from before the pane died.
        *last_dialog = None;
        *unknown_dialog_streak = 0;
        *idle_debounce_streak = 0;
        *last_agent_exited = false;
        *limit_resume = LimitResumeState::Idle;
        *orphan_reap = OrphanReap::default();
        return asked;
    }

    // Orphaned-pane reconciliation. A dev workspace whose task left the active
    // category by a path that doesn't tear the pane down — a *manual* board move
    // (the TUI or `shelbi task move`, `reason=user:*`), which bypasses both the
    // ready-marker promotion and the agent-transition marker that would normally
    // close the pane — is left running but detached from any active task (an
    // `orphaned session`). Nothing else reclaims it: it isn't a crash, so the
    // supervisor ignores it, and the orchestrator won't stop workspaces on its
    // own. Reap it here and return the slot to idle. Runs only on a live pane
    // (we just returned on a dead one) and short-circuits the rest of the tick
    // when it reaps — there's nothing left to observe. (A review slot's teardown
    // lives in `handle_review_slot` above, not here.)
    if maybe_reconcile_orphaned_pane(project, workspace, &host, &addr, orphan_reap) {
        *last_dialog = None;
        *unknown_dialog_streak = 0;
        *idle_debounce_streak = 0;
        *last_agent_exited = false;
        *limit_resume = LimitResumeState::Idle;
        return asked;
    }

    // Pane-stall detection. One `capture-pane` sample feeds both detectors,
    // run on the same tick as the title read because a stalled pane keeps a
    // stale `shelbi:working` title — no hook fires — so the title path alone
    // can't see it. Best-effort: a capture failure leaves both untouched and
    // we fall through to the title path.
    let screen = backend()
        .snapshot(&host, &addr)
        .ok();

    // Usage-limit *pause* takes priority. Matched structurally against
    // claude's modal chrome or the live footer under its input box (see
    // `ready::detect_usage_limit`) rather than a
    // bare substring — so a pane that merely mentions "usage limit" (editing
    // this code, reading docs, an agent reasoning about the feature) never
    // trips it. A real stall drives a first-class `Paused` state whose ✋ badge
    // overrides the stale title, so we skip the title path this tick; the
    // state reverts after a confirmed send or fresh live busy/input evidence;
    // Claude's title alone is not enough because it stays stale across the
    // modal and is commonly clobbered again during resume.
    // A workspace no longer selects a runner; use the project's baseline
    // runner for this best-effort "is the pane on Claude?" gate (the
    // usage-limit modal is Claude-specific).
    let runner_is_claude = project
        .default_runner_spec()
        .is_some_and(|runner| shelbi_agent::RunnerAdapter::for_spec(runner).is_claude());

    // Agent-exited-in-a-live-pane detection. The tmux pane is alive (its wrapper
    // respawned it, or it was never the thing that died) but the agent PROCESS
    // inside it has exited — a SIGTERM, a crash, or a clean exit — leaving
    // Claude Code's `Resume this session with:` / `[agent exited — press enter to
    // close]` chrome on screen. No hook fires and the stale `shelbi:working`
    // pane title keeps the slot reading as a healthy working agent forever (the
    // title path below would record `Working` off that stale marker). Surface it
    // as a distinct `supervision=agent-exited` line — deduped per incident like
    // the dialog path — so the orchestrator can `shelbi issue resume` it (which
    // continues the prior conversation, preserving the branch,
    // commits and uncommitted work) without reading panes. We deliberately do
    // NOT auto-restart here: the exit may have been a deliberate kill, so the
    // event is the signal, and the repair a human/orchestrator decision. Gated on
    // a Claude runner (the chrome is Claude Code's) and an active task (an idle
    // slot showing resume chrome is not a stranded worker). Recording Blocked
    // keeps `status.yaml` advancing off the true state instead of freezing at the
    // stale `working` title.
    if runner_is_claude {
        if let Some(screen) = screen.as_deref() {
            if crate::ready::detect_agent_exited(screen) {
                if let Some(task_id) = current_task_for(project, &workspace.name) {
                    if !*last_agent_exited {
                        if let Err(e) = shelbi_state::append_supervision_event(
                            &project.name,
                            Some(&workspace.name),
                            "agent-exited",
                            "pane-alive",
                        ) {
                            tracing::warn!(workspace = %workspace.name, error = %e, "append_supervision_event failed");
                        }
                        tracing::warn!(
                            workspace = %workspace.name,
                            task = %task_id,
                            "agent process exited inside a live pane; emitted supervision=agent-exited (resume with `shelbi issue resume`)",
                        );
                    }
                    *last_agent_exited = true;
                    *last_dialog = None;
                    *unknown_dialog_streak = 0;
                    *idle_debounce_streak = 0;
                    let prior = load_prior(&project.name, &workspace.name, last_known);
                    let outcome = decide(
                        &workspace.name,
                        Some(task_id),
                        prior,
                        WorkspaceState::Blocked,
                        Utc::now(),
                    );
                    if let Err(e) = save_workspace_status(&project.name, &outcome.status) {
                        tracing::warn!(workspace = %workspace.name, error = %e, "save_workspace_status failed");
                    }
                    if outcome.transitioned {
                        if let Err(e) = append_workspace_event(
                            &project.name,
                            &workspace.name,
                            outcome.prev_state,
                            outcome.status.state,
                        ) {
                            tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_event failed");
                        }
                    }
                    *last_known = Some(outcome.status.state);
                    return asked;
                }
            }
        }
    }
    // Not (or no longer) parked on the exit chrome — re-arm so a later exit
    // re-emits.
    *last_agent_exited = false;

    if !runner_is_claude && *limit_resume != LimitResumeState::Idle {
        if limit_resume.tracked_task().is_some() {
            if let Err(e) = append_limit_resume_event(
                &project.name,
                &workspace.name,
                "skipped",
                &[("reason", "runner-not-claude")],
            ) {
                tracing::warn!(workspace = %workspace.name, error = %e, "append_limit_resume_event failed");
            }
        }
        *limit_resume = LimitResumeState::Idle;
    }
    let limit_stall = runner_is_claude
        .then(|| {
            screen
                .as_deref()
                .and_then(crate::ready::detect_usage_limit)
        })
        .flatten();
    if let Some(stall) = limit_stall {
        if generation != crate::switch::session_generation(&project.name, &workspace.name) {
            // Sampled from a session a provider switch has since replaced.
            return asked;
        }
        let banner = limit_banner_key(&stall);
        let active_task = current_task_for(project, &workspace.name);

        // The modal is runner-specific and actionable only while this slot
        // still owns active work. A pane left behind after cancel, handoff,
        // bounce, or unassign must never be nudged. Latch this visible banner
        // as suppressed so assigning a different task before the pane clears
        // cannot recycle the old task's schedule.
        let Some(task_id) = active_task else {
            suppress_limit_banner(project, workspace, limit_resume, banner, "no-active-task");
            *last_dialog = None;
            return asked;
        };

        // A confirmed send (or a lifecycle change) can leave the old modal's
        // pixels visible while Claude is already working and has clobbered the
        // pane title. The same-banner latch prevents those pixels from
        // re-recording Paused or arming another send.
        if limit_resume.suppresses_banner(&banner) {
            *last_dialog = None;
            return asked;
        }

        // Bind every schedule to the exact task that owned the pane when the
        // stall was observed. If task A was replaced by task B, suppress A's
        // still-visible banner rather than scheduling it anew for B.
        if limit_resume
            .tracked_task()
            .is_some_and(|scheduled| scheduled != task_id)
            || paused_status_belongs_to_other_task(&project.name, &workspace.name, &task_id)
        {
            suppress_limit_banner(
                project,
                workspace,
                limit_resume,
                banner,
                "active-task-changed",
            );
            *last_dialog = None;
            return asked;
        }

        let stalled_at = record_usage_limit_pause(project, workspace, last_known, &stall);
        // Claude itself continues at the reset (`Continuing automatically at
        // ...`): nothing may type into the pane, or the queued continue is
        // cancelled or doubled. A schedule armed off an earlier modal for this
        // task (the user then chose to wait in place) is dropped.
        if stall.continues_automatically {
            if limit_resume.tracked_task().is_some() {
                if let Err(e) = append_limit_resume_event(
                    &project.name,
                    &workspace.name,
                    "skipped",
                    &[("reason", "runner-continues-automatically")],
                ) {
                    tracing::warn!(workspace = %workspace.name, error = %e, "append_limit_resume_event failed");
                }
                *limit_resume = LimitResumeState::Idle;
            }
            *last_dialog = None;
            return asked;
        }
        // The action half of the detection: schedule a resume off this
        // structurally paired banner's reset time and, once it comes due,
        // nudge the pane back to work with a verified-submitted prompt.
        handle_limit_stall(
            project,
            workspace,
            &host,
            LimitResumeIncident {
                task_id,
                banner: stall.banner,
                reset_hint: stall.reset,
            },
            stalled_at,
            limit_resume,
            last_known,
            generation,
        );
        // Pause supersedes any tracked advisory dialog.
        *last_dialog = None;
        return asked;
    }
    // A good sample with no current limit banner invalidates a not-yet-fired
    // schedule, but it does not by itself prove a paused worker recovered:
    // Claude's `shelbi:working` title is known to remain stale while the modal
    // is open. Clear Paused only from a live busy footer or a clean ready input
    // (one that is not holding our unsubmitted resume prompt). A post-delivery
    // needs-human latch survives a banner-free screen until that proof arrives.
    if runner_is_claude {
        if let Some(screen) = screen.as_deref() {
            let recovered =
                record_limit_recovery_from_screen(project, workspace, screen, last_known);
            if recovered {
                advance_limit_resume_without_banner(limit_resume, true);
            } else if let Some(reason) = advance_limit_resume_without_banner(limit_resume, false) {
                if let Err(e) = append_limit_resume_event(
                    &project.name,
                    &workspace.name,
                    "needs-human",
                    &[("reason", reason)],
                ) {
                    tracing::warn!(workspace = %workspace.name, error = %e, "append_limit_resume_event failed");
                }
            }

            // Do not let the known-stale pane title clear a persisted pause
            // when the screen offered no current recovery proof. A later
            // busy/ready sample, pane death, or lifecycle change advances it.
            if workspace_is_paused(&project.name, &workspace.name, last_known) && !recovered {
                *last_dialog = None;
                return asked;
            }
        }
    }

    // A runner that reports its own state to the hub (`runner-state`, today
    // OpenCode through Shelbi's plugin) is read from that report rather than
    // the pane: it says why it's blocked or paused, which a title marker
    // can't, and needs no screen. A report left over from another task (the
    // slot was redispatched before the new pane reported) doesn't count.
    let assigned_task = current_task_for(project, &workspace.name);
    let reported = shelbi_state::read_runner_state(&project.name, &workspace.name)
        .filter(|report| report.is_for_task(assigned_task.as_deref()));

    // Generic blocking-dialog advisory (trust / permission / question), deduped
    // via `last_dialog` so a still-open modal produces one event per incident.
    // The detected kind is also folded into the persisted state below. A
    // reporting runner's own blocked report stands in for the screen match,
    // so its asks reach the orchestrator as the same `dialog:<kind>` lines.
    let dialog = match &reported {
        Some(report) => {
            *unknown_dialog_streak = 0;
            record_dialog_detection(project, workspace, reported_dialog_kind(report), last_dialog)
        }
        None => maybe_emit_dialog_event(
            project,
            workspace,
            screen.as_deref(),
            last_dialog,
            unknown_dialog_streak,
        ),
    };

    // Claude's offer to set up auto mode is declined for the user: it covers
    // the prompt of an idle worker, and everything sent there is lost.
    let auto_mode_setup = dialog.as_deref() == Some(crate::ready::AUTO_MODE_SETUP_KIND);
    if auto_mode_setup {
        close_auto_mode_setup(project, workspace, &host, &addr);
    }

    // Resolve this tick's workspace state. For a Claude runner the live pane
    // *content* is the primary signal, not the `shelbi:<state>` pane-title
    // marker: Claude overwrites its own title with a live activity summary
    // within tens of milliseconds of the `UserPromptSubmit` hook writing
    // `shelbi:working` (see `submit.rs`), while the `shelbi:idle` a `Stop` hook
    // leaves at the prompt is never clobbered. Reading the title alone
    // therefore *latches* AwaitingInput — the resume edge's brief
    // `shelbi:working` is gone by the next poll, so the `?` badge never clears
    // when the worker resumes work. The busy footer / ready input box are drawn
    // by Claude itself and track the true working<->awaiting edge, so we trust
    // them first and fall back to the title marker only when the screen is
    // inconclusive (startup, a modal, mid-repaint) or the runner isn't Claude.
    // The setup prompt is matched by its place on screen, so conversation text
    // above it that reads like a ready footer doesn't count as one.
    let live_state = (runner_is_claude && !auto_mode_setup)
        .then(|| screen.as_deref().and_then(live_workspace_state))
        .flatten();
    let new_state = match live_state.or(reported.as_ref().map(|r| r.state.workspace_state())) {
        Some(state) => state,
        // A blocking modal (trust / permission / question) parks the pane
        // awaiting a human: neither the busy footer nor the ready input box is
        // drawn, and Claude commonly clobbers the `shelbi:` title with the
        // modal's own chrome. Without this, the title path below finds no marker
        // and returns early *before* `save_workspace_status`, so `status.yaml`
        // freezes at the pre-dialog state (a review slot sat frozen at `working`
        // for hours on a `dialog:question`). Recording Blocked keeps `last_seen`
        // advancing and reflects the true state; it clears on the next live
        // busy/ready sample once the human answers.
        None if dialog.is_some() => WorkspaceState::Blocked,
        None => {
            let title = match backend().title(&host, &addr) {
                Ok(t) => t,
                Err(_) => return asked,
            };
            let Some(marker) = parse_pane_title_marker(&title) else {
                return asked;
            };
            marker.workspace_state()
        }
    };

    // A turn that ended reads as Waiting, not AwaitingInput, while something
    // will wake the worker without the user: a job it started is still
    // running (or its report is on its way), and AwaitingInput again when it
    // has an open question. Read only on turn-end ticks, so a busy pane costs
    // no store reads. See [`WorkspaceState::with_turn_end_wake`].
    let new_state = if new_state.is_turn_end() {
        new_state.with_turn_end_wake(shelbi_state::read_turn_end_wake(
            &project.name,
            &workspace.name,
            assigned_task.as_deref(),
            Utc::now(),
        ))
    } else {
        new_state
    };

    // Bootstrap previous state from disk on first sighting so a hub
    // restart doesn't emit a bogus `none -> X` event for state we've
    // already recorded.
    let prior = load_prior(&project.name, &workspace.name, last_known);

    // Debounce the false-idle `working -> awaiting_input` edge (and
    // `working -> waiting`, `waiting -> awaiting_input`): a lone mid-repaint
    // capture that misses the live spinner row would otherwise flip a busy pane
    // to AwaitingInput for one tick and log a spurious workspace-free signal. Require the idle observation to persist for
    // `IDLE_DEBOUNCE_MIN_STREAK` polls; a real turn-end still commits one
    // interval later at most, and any other edge is unaffected.
    // A runner's own report is no screen sample, so it has no mid-repaint
    // misses to debounce.
    let (new_state, streak) = if reported.is_some() {
        (new_state, 0)
    } else {
        debounce_idle_edge(prior.map(|p| p.state), new_state, *idle_debounce_streak)
    };
    *idle_debounce_streak = streak;

    // Hold a confirmed-serving review slot at `Serving` when this tick's generic
    // observation is only the idle-at-prompt reading. `handle_review_slot` above
    // records `Serving` directly whenever its probe passes; this covers the ticks
    // it fell through because the probe couldn't be re-confirmed (a board blip or
    // a probe transport hiccup), which otherwise flap `serving -> awaiting_input`
    // and re-emit `review-ready` ~30s later. See [`fold_review_serving`].
    let serving_task = review_slot_serving_task(project, workspace, machine, &host);
    let new_state = fold_review_serving(new_state, serving_task.is_some());

    // A review card isn't an active one, so `current_task_for` can't name it.
    // Held at `Serving`, the slot goes on naming the task it serves: that's what
    // tells the next task's serving edge apart ([`record_review_serving`]).
    let idle_task = assigned_task.clone().filter(|_| {
        new_state.is_turn_end()
            && live_state.is_some_and(WorkspaceState::is_turn_end)
    });
    let current_task =
        assigned_task.or(serving_task.filter(|_| new_state == WorkspaceState::Serving));
    let outcome = decide(
        &workspace.name,
        current_task.clone(),
        prior,
        new_state,
        Utc::now(),
    );

    if let Err(e) = save_workspace_status(&project.name, &outcome.status) {
        tracing::warn!(workspace = %workspace.name, error = %e, "save_workspace_status failed");
    }
    if outcome.transitioned {
        // A runner that reported its pause says why; the line carries it.
        let appended = match reported.as_ref() {
            Some(report) if outcome.status.state == WorkspaceState::Paused => {
                shelbi_state::append_runner_pause_event(
                    &project.name,
                    &workspace.name,
                    outcome.prev_state,
                    report.reason.as_deref(),
                    report.until,
                )
            }
            _ => append_workspace_event(
                &project.name,
                &workspace.name,
                outcome.prev_state,
                outcome.status.state,
            ),
        };
        if let Err(e) = appended {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_event failed");
        }
    }

    // A `shelbi:review` pane title is treated as a *state hint* only, never
    // as a board-move trigger. Any program the agent runs (a build script,
    // `cat` of a hostile file, test output) can emit an OSC title sequence
    // ending in `shelbi:review` and drive the pane title, so acting on it
    // here would let untrusted checked-out code promote a task mid-work. The
    // sole trigger for the review column move is the independent file-based
    // review marker, consumed by `maybe_apply_ready_handoff` above — a file
    // the agent's UI can't clobber.

    *last_known = Some(outcome.status.state);

    // A message for a worker that has already ended its turn would wait for a
    // turn end that isn't coming, so it's sent as a prompt.
    if let Some(task_id) = idle_task {
        crate::idle_messages::deliver_unread(project, workspace, machine, &host, &addr, &task_id);
    }
    asked
}

/// Decline Claude's auto-mode setup prompt in this workspace. Skipped while a
/// send or a dispatch holds the workspace: that one closes the prompt itself,
/// and a second Escape would land in the session behind it. Whatever happens
/// here, the next tick looks again.
fn close_auto_mode_setup(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
) {
    let _lock = match shelbi_state::try_lock_workspace(&project.name, &workspace.name) {
        Ok(Some(lock)) => lock,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, error = %e, "couldn't lock the workspace to close Claude's auto-mode setup prompt");
            return;
        }
    };
    if crate::pane_dialog::close_auto_mode_setup(host, addr) {
        tracing::info!(workspace = %workspace.name, "declined Claude's auto-mode setup prompt");
    } else {
        tracing::warn!(workspace = %workspace.name, "Claude's auto-mode setup prompt is still open after Escape");
    }
}

/// Consecutive polls an *unrecognized* selection menu must persist before the
/// poller reports it as `dialog:unknown`. A known modal (trust / permission /
/// question) is reported on the first sample; the generic unknown-menu shape is
/// debounced because a menu can flash for a single sample — a mid-repaint, or an
/// onboarding/resume dialog that Claude Code or the dispatch path auto-answers
/// within a tick. Two consecutive detections means the menu was on screen for at
/// least one full poll interval — the "more than a short interval" the spec asks
/// for — which is also well clear of any ordinary pause between tool batches
/// (those draw no menu at all).
const UNKNOWN_DIALOG_MIN_STREAK: u32 = 2;

/// One dialog transition the poller should emit this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DialogEvent {
    kind: String,
    /// `true` → `working -> blocked`; `false` → `blocked -> working` (recovery).
    blocked: bool,
}

/// Pure dedupe decision for blocking-dialog detection. Given the dialog kind
/// this workspace was previously stuck on (`prev`) and the kind detected on
/// the current pane sample (`detected`), return the event(s) to emit and the
/// new stuck-state to remember.
///
/// - none → some: newly blocked, emit one `blocked` line.
/// - some → same: still stuck on the same dialog, emit nothing (dedupe).
/// - some → none: the modal cleared, emit one recovery line.
/// - some → other: the dialog changed kind without a clear in between (rare;
///   e.g. trust prompt replaced by a permission confirm) — emit a recovery
///   for the old kind then a block for the new so the stream stays balanced.
/// - none → none: nothing happening.
fn decide_dialog(prev: Option<&str>, detected: Option<&str>) -> (Vec<DialogEvent>, Option<String>) {
    match (prev, detected) {
        (None, None) => (Vec::new(), None),
        (None, Some(kind)) => (
            vec![DialogEvent {
                kind: kind.to_string(),
                blocked: true,
            }],
            Some(kind.to_string()),
        ),
        (Some(prev), None) => (
            vec![DialogEvent {
                kind: prev.to_string(),
                blocked: false,
            }],
            None,
        ),
        (Some(prev), Some(kind)) if prev == kind => (Vec::new(), Some(kind.to_string())),
        (Some(prev), Some(kind)) => (
            vec![
                DialogEvent {
                    kind: prev.to_string(),
                    blocked: false,
                },
                DialogEvent {
                    kind: kind.to_string(),
                    blocked: true,
                },
            ],
            Some(kind.to_string()),
        ),
    }
}

/// Match a pre-captured pane sample against the runner's blocking-dialog
/// signatures (trust / permission) and emit a `blocked reason=dialog:*` (or
/// recovery) line on a change of stuck-state. Deduped via `last_dialog` so a
/// still-open modal only produces one event per incident.
///
/// Usage-limit is handled separately, upstream, by the structural pause
/// detector — this function only sees the interactive human-gated modals.
///
/// Best-effort: an unknown runner or a missing sample (`None`, a transient
/// `capture-pane` failure) just leaves the stuck-state untouched and retries
/// next tick — we'd rather miss a beat than fabricate a recovery on a hiccup.
///
/// Returns the blocking dialog detected on *this* sample (the kind string, or
/// `None` when the pane isn't parked on a modal). The caller folds that into the
/// persisted state: a detected modal means the slot is [`WorkspaceState::Blocked`]
/// even when the live footer / title path can't see it, so `status.yaml` keeps
/// advancing instead of freezing at the pre-dialog state for the modal's life.
///
/// Beyond the curated signature allowlist, this also catches an *unrecognized*
/// selection menu (a numbered-option prompt with no live-work signal — a Claude
/// Code onboarding prompt, a new product dialog) and reports it as the kind
/// `"unknown"` (`reason=dialog:unknown`). Because a menu can flash for a single
/// sample (mid-repaint, an auto-answered resume dialog), the unknown case is
/// debounced: it must persist for [`UNKNOWN_DIALOG_MIN_STREAK`] consecutive polls
/// (`unknown_dialog_streak`) before it's reported, which also keeps it from
/// firing on an ordinary pause between tool batches (which draws no menu at all).
fn maybe_emit_dialog_event(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    screen: Option<&str>,
    last_dialog: &mut Option<String>,
    unknown_dialog_streak: &mut u32,
) -> Option<String> {
    // Best-effort dialog detection against the project's baseline runner — a
    // workspace no longer carries a runner of its own.
    let Some(runner) = project.default_runner_spec() else {
        *unknown_dialog_streak = 0;
        return None;
    };
    let mut signatures = runner.effective_dialog_signatures();
    // An OpenCode pane normally reports its asks through Shelbi's plugin. When
    // the plugin never reported in after launch (the workspace's state
    // observation is degraded), read OpenCode's own ask dialog off the screen
    // instead. Only that named dialog: the generic unrecognized-menu shape is
    // tuned to Claude's screens, so it stays off.
    let screen_fallback = signatures.is_empty()
        && shelbi_agent::RunnerAdapter::for_spec(runner).is_opencode()
        && shelbi_state::observation_degraded(&project.name, &workspace.name);
    if screen_fallback {
        signatures = shelbi_core::opencode_fallback_dialog_signatures();
    }
    if signatures.is_empty() {
        // Nothing configured for this runner (and no built-in default) —
        // clear any prior stuck-state so a config change that removes the
        // last signature doesn't leave us thinking the pane is still blocked.
        // (The generic unknown-selection detector rides on the same runners
        // that carry signatures — Claude — so it's disabled here too.)
        *last_dialog = None;
        *unknown_dialog_streak = 0;
        return None;
    }

    // No sample this tick (capture failed) — leave the stuck-state untouched
    // rather than fabricating a recovery, and report no *fresh* detection so the
    // caller falls back to the title path rather than latching Blocked off a
    // sample we never actually took.
    let screen = screen?;
    // A known signature wins outright and resets the unknown streak. Only when
    // no named modal matches do we consider the generic unrecognized-menu shape,
    // gated behind a short persistence streak so a transient menu isn't surfaced.
    let detected = match crate::ready::detect_blocking_dialog(screen, &signatures) {
        Some(kind) => {
            *unknown_dialog_streak = 0;
            Some(kind)
        }
        None if !screen_fallback && crate::ready::is_unknown_selection_dialog(screen) => {
            *unknown_dialog_streak = unknown_dialog_streak.saturating_add(1);
            (*unknown_dialog_streak >= UNKNOWN_DIALOG_MIN_STREAK).then(|| "unknown".to_string())
        }
        None => {
            *unknown_dialog_streak = 0;
            None
        }
    };

    record_dialog_detection(project, workspace, detected, last_dialog)
}

/// The dialog kind a runner's own report stands for: a `blocked` report's
/// reason (`permission`, `question`), or `runner` when it gave none. Every
/// other state is no dialog.
fn reported_dialog_kind(report: &shelbi_state::RunnerStateReport) -> Option<String> {
    (report.state == shelbi_state::RunnerState::Blocked)
        .then(|| report.reason.clone().unwrap_or_else(|| "runner".to_string()))
}

/// Fold this tick's dialog detection into the dedupe state (`last_dialog`),
/// appending the `dialog:<kind>` block / clear lines [`decide_dialog`] asks
/// for. Returns the kind the pane is stuck on now, if any.
fn record_dialog_detection(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    detected: Option<String>,
    last_dialog: &mut Option<String>,
) -> Option<String> {
    let (events, next) = decide_dialog(last_dialog.as_deref(), detected.as_deref());
    for ev in events {
        if let Err(e) =
            append_workspace_dialog_event(&project.name, &workspace.name, &ev.kind, ev.blocked)
        {
            tracing::warn!(
                workspace = %workspace.name,
                kind = %ev.kind,
                blocked = ev.blocked,
                error = %e,
                "append_workspace_dialog_event failed",
            );
        }
    }
    *last_dialog = next.clone();
    next
}

/// Load the prior [`PriorState`] for a workspace, preferring the in-memory
/// `last_known` (this thread's own last observation) and falling back to the
/// on-disk `status.yaml` on first sighting after a hub restart. Shared by the
/// title path and the usage-limit pause path so both bootstrap identically and
/// a restart doesn't emit a bogus `none -> X` for state already recorded.
fn load_prior(
    project: &str,
    workspace_name: &str,
    last_known: &Option<WorkspaceState>,
) -> Option<PriorState> {
    match *last_known {
        Some(s) => Some(PriorState {
            state: s,
            last_transition: load_workspace_status(project, workspace_name)
                .ok()
                .flatten()
                .map(|s| s.last_transition),
        }),
        None => load_workspace_status(project, workspace_name)
            .ok()
            .flatten()
            .map(|s| PriorState {
                state: s.state,
                last_transition: Some(s.last_transition),
            }),
    }
}

/// Record a usage-limit stall as a first-class [`WorkspaceState::Paused`]:
/// persist the paused status (so the sidebar renders the ✋ badge) and, on the
/// edge *into* the stall, emit one `... -> paused reason=usage-limit` line
/// (carrying the reset-time hint when claude showed one) so the activity feed
/// and the orchestrator both see the slot go quiet on the clock.
///
/// Dedupe rides the ordinary [`decide`] transition machinery: while the pane
/// stays on the limit, subsequent polls observe `prev == Paused == new`, so
/// only `last_seen` moves and no further event fires. The resume edge is
/// recorded either immediately after a verified auto-resume or from fresh
/// busy/clean-input evidence after a manual resume; the stale pane title is
/// never the sole recovery signal.
fn record_usage_limit_pause(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    last_known: &mut Option<WorkspaceState>,
    stall: &crate::ready::UsageLimitStall,
) -> DateTime<Utc> {
    let reset = stall.reset.as_deref();
    let prior = load_prior(&project.name, &workspace.name, last_known);
    let current_task = current_task_for(project, &workspace.name);
    let mut outcome = decide(
        &workspace.name,
        current_task,
        prior,
        WorkspaceState::Paused,
        Utc::now(),
    );
    // What the sidebar says about the pause (`Weekly limit · resumes 11pm`).
    // Rewritten each tick from the current screen, so a footer that moves
    // from the modal to `Continuing automatically` updates in place.
    outcome.status.pause = Some(usage_limit_pause_detail(stall));

    if let Err(e) = save_workspace_status(&project.name, &outcome.status) {
        tracing::warn!(workspace = %workspace.name, error = %e, "save_workspace_status failed");
    }
    if outcome.transitioned {
        if let Err(e) =
            append_workspace_pause_event(&project.name, &workspace.name, outcome.prev_state, reset)
        {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_pause_event failed");
        }
        tracing::info!(
            workspace = %workspace.name,
            reset = ?reset,
            "workspace paused on usage limit",
        );
    }

    let stalled_at = outcome.status.last_transition;
    *last_known = Some(WorkspaceState::Paused);
    stalled_at
}

/// The persisted, display-only half of a usage-limit stall: the limit Claude
/// named and the reset it showed. The banner text itself stays out of it.
fn usage_limit_pause_detail(stall: &crate::ready::UsageLimitStall) -> shelbi_state::PauseDetail {
    shelbi_state::PauseDetail {
        limit: stall.limit.clone(),
        resets: stall.reset.clone(),
        continues_automatically: stall.continues_automatically,
    }
}

/// Persist a strongly observed post-limit state immediately instead of
/// waiting for a pane title that Claude may overwrite before the next
/// heartbeat. This clears the sidebar's pause badge even when old modal pixels
/// remain visible.
fn record_limit_resume_state(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    current_task: Option<String>,
    new_state: WorkspaceState,
    last_known: &mut Option<WorkspaceState>,
) {
    let prior = load_prior(&project.name, &workspace.name, last_known);
    let outcome = decide(&workspace.name, current_task, prior, new_state, Utc::now());
    if let Err(e) = save_workspace_status(&project.name, &outcome.status) {
        tracing::warn!(workspace = %workspace.name, error = %e, "save_workspace_status after limit resume failed");
    }
    if outcome.transitioned {
        if let Err(e) = append_workspace_event(
            &project.name,
            &workspace.name,
            outcome.prev_state,
            new_state,
        ) {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_event after limit resume failed");
        }
    }
    *last_known = Some(new_state);
}

/// A provider switch relaunched `workspace`'s session: a pause the old one was
/// in doesn't carry over to the new one, which nothing else would clear unless
/// the new runner shows its state the way the old one did.
pub(crate) fn clear_pause(project: &Project, workspace: &shelbi_core::WorkspaceSpec, task: &str) {
    if workspace_is_paused(&project.name, &workspace.name, &None) {
        record_limit_resume_state(project, workspace, Some(task.to_string()), WorkspaceState::Working, &mut None);
    }
}

fn workspace_is_paused(
    project: &str,
    workspace_name: &str,
    last_known: &Option<WorkspaceState>,
) -> bool {
    matches!(last_known, Some(WorkspaceState::Paused))
        || matches!(
            load_workspace_status(project, workspace_name),
            Ok(Some(status)) if status.state == WorkspaceState::Paused
        )
}

/// Clear a persisted usage-limit pause only from current UI evidence. Busy is
/// proof Claude is processing; a ready input means the modal is gone and the
/// worker is awaiting input, provided our resume prompt is not still parked in
/// that box. Returns whether a paused status was advanced.
fn record_limit_recovery_from_screen(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    screen: &str,
    last_known: &mut Option<WorkspaceState>,
) -> bool {
    if !workspace_is_paused(&project.name, &workspace.name, last_known) {
        return false;
    }
    // Background work in flight reads as waiting here too (see
    // [`live_workspace_state`]).
    let observed = if crate::ready::is_claude_working(screen) {
        Some(WorkspaceState::Working)
    } else if crate::ready::has_background_tasks(screen) {
        Some(WorkspaceState::Waiting)
    } else if crate::ready::is_input_ready(screen)
        && !crate::submit::input_holds_unsubmitted_prompt(screen, LIMIT_RESUME_PROMPT)
    {
        Some(WorkspaceState::AwaitingInput)
    } else {
        None
    };
    let Some(observed) = observed else {
        return false;
    };
    record_limit_resume_state(
        project,
        workspace,
        current_task_for(project, &workspace.name),
        observed,
        last_known,
    );
    true
}

/// Grace margin past the banner's stated reset time before the resume nudge
/// fires — covers clock skew between the hub and Anthropic's window clock,
/// and the minute-granularity of the stated time itself.
const LIMIT_RESUME_GRACE_SECS: i64 = 90;

/// While a reset is scheduled, never let a user-configured slow workspace
/// poll cadence push the attempt far past the reset. Ninety seconds of grace
/// plus at most this 30-second heartbeat delay keeps delivery within roughly
/// two minutes of the stated time.
const LIMIT_RESUME_MAX_POLL_SLEEP: Duration = Duration::from_secs(30);

/// Backoff between resume attempts against the same banner. A failed nudge
/// (window not actually reset yet, submit unconfirmed) retries on this
/// cadence rather than hammering the pane every poll tick.
const LIMIT_RESUME_RETRY_SECS: i64 = 5 * 60;

/// How many resume attempts one banner gets before the poller stops and
/// surfaces a needs-human line instead.
const LIMIT_RESUME_MAX_ATTEMPTS: u32 = 3;

/// The prompt the auto-resume submits to the stalled pane.
const LIMIT_RESUME_PROMPT: &str = "The session limit has reset. Please continue with the task.";

/// One limit incident is bound to both the structurally selected banner and
/// the exact active task that owned the workspace when it was observed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LimitResumeIncident {
    task_id: String,
    /// The raw structurally paired banner line, retained so the delivery path
    /// can prove the due schedule still refers to the current modal.
    banner: String,
    reset_hint: Option<String>,
}

impl LimitResumeIncident {
    fn stall(&self) -> crate::ready::UsageLimitStall {
        crate::ready::UsageLimitStall {
            banner: self.banner.clone(),
            reset: self.reset_hint.clone(),
            ..Default::default()
        }
    }

    fn banner_key(&self) -> String {
        limit_banner_key(&self.stall())
    }
}

/// Per-workspace auto-resume bookkeeping for a usage-limit stall, advanced
/// once per poll tick that observes the banner ([`advance_limit_resume`]) and
/// reset to `Idle` when the banner is gone or the pane dies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum LimitResumeState {
    /// No stall being tracked.
    #[default]
    Idle,
    /// Reset time parsed; nudge the pane at `due`. `attempts` counts nudges
    /// already fired against this banner (each pushes `due` out by the retry
    /// backoff until [`LIMIT_RESUME_MAX_ATTEMPTS`] trips needs-human).
    Scheduled {
        incident: LimitResumeIncident,
        due: DateTime<Utc>,
        attempts: u32,
    },
    /// This banner can't drive a resume (unparseable reset time, or every
    /// attempt failed). Warned once; inert until the banner changes.
    NeedsHuman { incident: LimitResumeIncident },
    /// This banner was already resumed or invalidated by a lifecycle change.
    /// Keep it latched until it disappears so stale visible modal text cannot
    /// re-pause the badge or nudge a newly assigned task.
    Resumed { banner: String },
}

impl LimitResumeState {
    fn tracked_task(&self) -> Option<&str> {
        match self {
            LimitResumeState::Scheduled { incident, .. }
            | LimitResumeState::NeedsHuman { incident } => Some(&incident.task_id),
            LimitResumeState::Idle | LimitResumeState::Resumed { .. } => None,
        }
    }

    fn suppresses_banner(&self, banner: &str) -> bool {
        matches!(self, LimitResumeState::Resumed { banner: seen } if seen == banner)
    }
}

fn limit_resume_sleep_interval(
    state: &LimitResumeState,
    configured: Duration,
    now: DateTime<Utc>,
) -> Duration {
    let LimitResumeState::Scheduled { due, .. } = state else {
        return configured;
    };
    let until_due = due
        .signed_duration_since(now)
        .to_std()
        .unwrap_or(Duration::from_secs(1))
        .max(Duration::from_secs(1));
    configured.min(LIMIT_RESUME_MAX_POLL_SLEEP).min(until_due)
}

/// Advance a tracked incident after a successful pane capture no longer shows
/// its banner. Returns a needs-human reason exactly on the edge where a
/// retryable modal attempt became ambiguous. Terminal delivery uncertainty is
/// already represented by `NeedsHuman` and stays latched until live recovery
/// proof arrives; an unfired schedule is simply invalidated to prevent a late
/// duplicate nudge.
fn advance_limit_resume_without_banner(
    state: &mut LimitResumeState,
    recovered: bool,
) -> Option<&'static str> {
    if recovered {
        *state = LimitResumeState::Idle;
        return None;
    }
    match state {
        LimitResumeState::Scheduled {
            attempts, incident, ..
        } if *attempts > 0 => {
            let incident = incident.clone();
            *state = LimitResumeState::NeedsHuman { incident };
            Some("banner-gone-after-retryable-attempt")
        }
        LimitResumeState::NeedsHuman { .. } => None,
        LimitResumeState::Idle => None,
        LimitResumeState::Scheduled { .. } | LimitResumeState::Resumed { .. } => {
            *state = LimitResumeState::Idle;
            None
        }
    }
}

/// What one stall tick asks the caller to do. Split from the I/O so the
/// schedule/retry/give-up rules are unit-testable on fixtures.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LimitResumeAction {
    /// Nothing this tick (waiting for the due time, or already inert).
    None,
    /// A resume was just scheduled — emit the `status=scheduled` line.
    Scheduled { due: DateTime<Utc> },
    /// The schedule is due — attempt the resume nudge now.
    Attempt { incident: LimitResumeIncident },
    /// This banner needs a human — emit the `status=needs-human` line once.
    NeedsHuman { reason: &'static str },
}

/// Advance the limit-resume state machine for one poll tick that observed
/// the usage-limit banner (with `hint` as its scraped reset wording, if any)
/// and return what to do. Pure — `now` is threaded in and all I/O (the
/// nudge itself, events.log lines) stays in [`handle_limit_stall`].
fn advance_limit_resume(
    state: &mut LimitResumeState,
    incident: &LimitResumeIncident,
    stalled_at: DateTime<Utc>,
    now: DateTime<Utc>,
    allow_local_implied: bool,
) -> LimitResumeAction {
    let fresh_banner = match state {
        LimitResumeState::Idle => true,
        LimitResumeState::Scheduled {
            incident: current, ..
        }
        | LimitResumeState::NeedsHuman { incident: current } => current != incident,
        LimitResumeState::Resumed { banner } => banner != &incident.banner_key(),
    };
    if fresh_banner {
        // The banner time is minute-granular. Referencing one grace window
        // before the persisted first observation keeps a 07:20:30 sample of a
        // `7:20am` reset on that occurrence instead of rolling to tomorrow.
        let reference = stalled_at - chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
        return match incident.reset_hint.as_deref().and_then(|hint| {
            crate::ready::next_reset_instant(hint, reference, allow_local_implied)
        }) {
            Some(reset) => {
                let due = reset + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
                *state = LimitResumeState::Scheduled {
                    incident: incident.clone(),
                    due,
                    attempts: 0,
                };
                LimitResumeAction::Scheduled { due }
            }
            None => {
                *state = LimitResumeState::NeedsHuman {
                    incident: incident.clone(),
                };
                LimitResumeAction::NeedsHuman {
                    reason: if !allow_local_implied
                        && incident
                            .reset_hint
                            .as_deref()
                            .is_some_and(|hint| !hint.contains('('))
                    {
                        "missing-timezone-remote"
                    } else {
                        "unparseable-reset"
                    },
                }
            }
        };
    }
    if let LimitResumeState::Scheduled {
        incident,
        due,
        attempts,
    } = state
    {
        if now >= *due {
            if *attempts >= LIMIT_RESUME_MAX_ATTEMPTS {
                let incident = incident.clone();
                *state = LimitResumeState::NeedsHuman { incident };
                return LimitResumeAction::NeedsHuman {
                    reason: "resume-attempts-exhausted",
                };
            }
            *attempts += 1;
            *due = now + chrono::Duration::seconds(LIMIT_RESUME_RETRY_SECS);
            return LimitResumeAction::Attempt {
                incident: incident.clone(),
            };
        }
    }
    LimitResumeAction::None
}

/// The I/O half of the usage-limit auto-resume, run on every poll tick that
/// detects the stall banner (right after [`record_usage_limit_pause`]):
/// advance the schedule and act on its verdict — emit the scheduled /
/// needs-human events.log lines, or fire the resume nudge
/// ([`crate::workspace::resume_limit_stalled_pane`]) and
/// record how it went. Every emitted line carries
/// `supervision=limit-resume` so the orchestrator and the activity feed can
/// follow the cycle. `generation` is the session the stall was read from
/// ([`crate::switch::session_generation`]): the nudge never goes to another.
#[allow(clippy::too_many_arguments)]
fn handle_limit_stall(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    incident: LimitResumeIncident,
    stalled_at: DateTime<Utc>,
    state: &mut LimitResumeState,
    last_known: &mut Option<WorkspaceState>,
    generation: u64,
) {
    let append = |status: &str, details: &[(&str, &str)]| {
        if let Err(e) = append_limit_resume_event(&project.name, &workspace.name, status, details) {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_limit_resume_event failed");
        }
    };
    match advance_limit_resume(state, &incident, stalled_at, Utc::now(), host.is_local()) {
        LimitResumeAction::None => {}
        LimitResumeAction::Scheduled { due } => {
            append("scheduled", &[("scheduled_for", &due.to_rfc3339())]);
            tracing::info!(
                workspace = %workspace.name,
                due = %due.to_rfc3339(),
                reset = ?incident.reset_hint,
                "usage-limit stall: auto-resume scheduled",
            );
        }
        LimitResumeAction::NeedsHuman { reason } => {
            append(
                "needs-human",
                &[
                    ("reason", reason),
                    ("reset", incident.reset_hint.as_deref().unwrap_or("none")),
                ],
            );
            tracing::warn!(
                workspace = %workspace.name,
                reason,
                reset = ?incident.reset_hint,
                "usage-limit stall can't be auto-resumed — waiting for a human",
            );
        }
        LimitResumeAction::Attempt { incident } => {
            use crate::workspace::LimitResumeOutcome;
            let project_name = project.name.clone();
            let workspace_name = workspace.name.clone();
            let task_id = incident.task_id.clone();
            let eligible = || limit_resume_owns_session(&project_name, &workspace_name, &task_id, generation);
            let Ok(addr) = crate::workspace::workspace_target(project, workspace)
            else {
                append("needs-human", &[("reason", "invalid-pane-address")]);
                *state = LimitResumeState::NeedsHuman {
                    incident: incident.clone(),
                };
                return;
            };

            // Re-resolve immediately before entering the delivery helper. The
            // helper invokes this same live check once more after modal
            // dismissal, directly before it types the prompt.
            if !eligible() {
                append("skipped", &[("reason", "no-longer-eligible")]);
                *state = LimitResumeState::Resumed {
                    banner: incident.banner_key(),
                };
                return;
            }
            match crate::workspace::resume_limit_stalled_pane(
                host,
                &addr,
                &incident.stall(),
                LIMIT_RESUME_PROMPT,
                eligible,
            ) {
                Ok(LimitResumeOutcome::Submitted) => {
                    append("sent", &[]);
                    // Submission is an irreversible fact and is logged even
                    // if ownership changed while confirmation was arriving.
                    // Clear Paused on that confirmed fact and resolve the
                    // current owner afresh, so a lifecycle race never leaves
                    // the badge stuck or stamps the stale incident task id.
                    record_limit_resume_state(
                        project,
                        workspace,
                        current_task_for(project, &workspace.name),
                        WorkspaceState::Working,
                        last_known,
                    );
                    *state = LimitResumeState::Resumed {
                        banner: incident.banner_key(),
                    };
                    tracing::info!(
                        workspace = %workspace.name,
                        "usage-limit auto-resume prompt submitted",
                    );
                }
                Ok(LimitResumeOutcome::SkippedBannerGone) => {
                    // Someone resumed the pane between our capture and the
                    // nudge, so nothing was typed. Latch this incident until a
                    // fresh screen sample proves its recovery or a different
                    // structural banner starts a new cycle.
                    append("skipped", &[("reason", "banner-gone")]);
                    *state = LimitResumeState::Resumed {
                        banner: incident.banner_key(),
                    };
                }
                Ok(LimitResumeOutcome::SkippedIncidentChanged) => {
                    append("skipped", &[("reason", "incident-changed")]);
                    // Suppress only the old scheduled incident. The changed
                    // current banner has a different key and schedules on the
                    // next heartbeat with its own reset time.
                    *state = LimitResumeState::Resumed {
                        banner: incident.banner_key(),
                    };
                }
                Ok(LimitResumeOutcome::SkippedIneligible) => {
                    append("skipped", &[("reason", "no-longer-eligible")]);
                    *state = LimitResumeState::Resumed {
                        banner: incident.banner_key(),
                    };
                }
                Ok(LimitResumeOutcome::InputNotReady) => {
                    append("failed", &[("reason", "input-not-ready")]);
                    tracing::warn!(
                        workspace = %workspace.name,
                        "usage-limit auto-resume: exact modal still active after dismissal; will retry",
                    );
                }
                Ok(LimitResumeOutcome::DeliveryUncertain) => {
                    append(
                        "needs-human",
                        &[("reason", "state-uncertain-after-dismiss")],
                    );
                    *state = LimitResumeState::NeedsHuman {
                        incident: incident.clone(),
                    };
                    tracing::warn!(
                        workspace = %workspace.name,
                        "usage-limit auto-resume: modal disappeared without a ready input; waiting for a human",
                    );
                }
                Ok(LimitResumeOutcome::PromptParkedIneligible) => {
                    append("needs-human", &[("reason", "owner-changed-prompt-parked")]);
                    *state = LimitResumeState::NeedsHuman {
                        incident: incident.clone(),
                    };
                    tracing::warn!(
                        workspace = %workspace.name,
                        "usage-limit auto-resume: task ownership changed with the prompt parked; retry Enter withheld",
                    );
                }
                Ok(LimitResumeOutcome::SubmitUnconfirmed) => {
                    append("needs-human", &[("reason", "submit-unconfirmed")]);
                    *state = LimitResumeState::NeedsHuman {
                        incident: incident.clone(),
                    };
                    tracing::warn!(
                        workspace = %workspace.name,
                        "usage-limit auto-resume: prompt delivery unconfirmed; not retrying a possibly parked prompt",
                    );
                }
                Err(e) => {
                    append("needs-human", &[("reason", "io-error-during-delivery")]);
                    *state = LimitResumeState::NeedsHuman {
                        incident: incident.clone(),
                    };
                    tracing::warn!(
                        workspace = %workspace.name,
                        error = %e,
                        "usage-limit auto-resume: pane io failed at an unknown delivery phase; waiting for a human",
                    );
                }
            }
        }
    }
}

fn limit_banner_key(stall: &crate::ready::UsageLimitStall) -> String {
    format!(
        "{}\nreset={}",
        stall.banner,
        stall.reset.as_deref().unwrap_or("none")
    )
}

/// A persisted Paused state survives poller restarts and carries the task that
/// originally hit the limit. If that task no longer owns the slot, its visible
/// banner must not seed a schedule for a replacement task.
fn paused_status_belongs_to_other_task(project: &str, workspace: &str, task_id: &str) -> bool {
    matches!(
        load_workspace_status(project, workspace),
        Ok(Some(status))
            if status.state == WorkspaceState::Paused
                && status.current_task.as_deref() != Some(task_id)
    )
}

fn suppress_limit_banner(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    state: &mut LimitResumeState,
    banner: String,
    reason: &'static str,
) {
    if state.tracked_task().is_some() {
        if let Err(e) = append_limit_resume_event(
            &project.name,
            &workspace.name,
            "skipped",
            &[("reason", reason)],
        ) {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_limit_resume_event failed");
        }
    }
    *state = LimitResumeState::Resumed { banner };
}

/// [`limit_resume_eligible_now`], and the session is still the `generation` the
/// limit was read from: a provider switch replaces it on the same issue.
pub(crate) fn limit_resume_owns_session(
    project_name: &str,
    workspace_name: &str,
    task_id: &str,
    generation: u64,
) -> bool {
    !crate::switch::is_switching(project_name, workspace_name)
        && generation == crate::switch::session_generation(project_name, workspace_name)
        && limit_resume_eligible_now(project_name, workspace_name, task_id)
}

/// Fail-closed live authorization for the final pane mutation and send. Reload
/// project config as well as board state so both the runner and the exact task
/// assignment are current after a potentially long readiness wait.
fn limit_resume_eligible_now(project_name: &str, workspace_name: &str, task_id: &str) -> bool {
    let Ok(project) = shelbi_state::load_project(project_name) else {
        return false;
    };
    let Some(_workspace) = project.workspace(workspace_name) else {
        return false;
    };
    let runner_is_claude = project
        .default_runner_spec()
        .is_some_and(|runner| shelbi_agent::RunnerAdapter::for_spec(runner).is_claude());
    runner_is_claude && current_task_for(&project, workspace_name).as_deref() == Some(task_id)
}

/// Check the workspace's ready-handoff file marker and, if present, advance
/// its in-progress task to the workflow's handoff status. The marker is the
/// workspace's "I'm done" signal — it writes its task id into
/// `<worktree>/.shelbi/shelbi-ready` when done (see
/// `crate::workspace::workspace_ready_marker`).
///
/// The forward target is resolved generically from the task's workflow: the
/// first status in the workflow's [`StatusCategory::Handoff`] category, not a
/// hardcoded "review" id — so a workflow that renames its handoff status (e.g.
/// `qa`) advances there just the same. A workflow with *no* handoff status
/// (e.g. `app-feature-subtask`: todo → in-progress → done) instead advances
/// along the active status's outgoing merge-firing transition
/// ([`Workflow::outgoing_merge_transitions`]), landing the task straight in
/// that edge's target — never in a review workspace, which only receives
/// tasks in a handoff status. Only a workflow with neither is treated as
/// misconfigured (warn + clear). The edge's transition actions +
/// `run:` / `ready:` commands fire via [`execute_transition`], so serving is
/// driven entirely by the generic transition-command path.
///
/// Best-effort and idempotent: we consume the marker exactly once by clearing
/// it after a successful move. A stale marker (worktree reused before the
/// previous one was cleared) names a task that's no longer in-progress for
/// this workspace, so we clear it without moving anything.
///
/// On a real handoff this also **closes the dev workspace's session**
/// immediately (spec §16): the branch is safely handed off, so the finished
/// pane has no reason to linger and surface a completion glyph. Ordering is
/// load-bearing — the close happens only AFTER the rebase + column move, never
/// before, so work can't be stranded. A `review`-tagged workspace is left
/// running (it reaches the handoff status by being *loaded* onto, not by
/// finishing an in-progress task), so the guard is defensive.
///
/// `false` when the machine couldn't be asked for the marker.
pub(crate) fn maybe_apply_ready_handoff(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
) -> bool {
    let mut marker = crate::workspace::workspace_ready_marker(machine, workspace);
    let legacy_marker =
        crate::workspace::legacy_workspace_ready_marker(machine, workspace);
    let deferred_marker =
        crate::workspace::workspace_ready_deferred_marker(machine, workspace);
    let task_id = match crate::workspace::read_ready_marker(host, &marker) {
        Ok(Some(id)) => id,
        // Transition fallback: a worker dispatched before the markers moved from
        // `.claude/` to `.shelbi/` still writes the legacy path, so read it when
        // the new marker is absent and point `marker` at it so the consume-time
        // clears below target the file that actually held the signal. Remove
        // this arm (and `legacy_workspace_ready_marker`) in a later release.
        Ok(None) => match crate::workspace::read_ready_marker(host, &legacy_marker) {
            Ok(Some(id)) => {
                marker = legacy_marker;
                id
            }
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(workspace = %workspace.name, error = %e, "read_ready_marker (legacy path) failed");
                return !matches!(e, shelbi_core::Error::Io(_));
            }
        },
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, error = %e, "read_ready_marker failed");
            return !matches!(e, shelbi_core::Error::Io(_));
        }
    };

    // Load the task up front so we can confirm we had a valid task at all.
    // Go straight to the store (rather than `load_issue`, which folds a
    // successful "no such task" read into an `Err`) so we can tell three
    // outcomes apart:
    //   Ok(Some(tf)) — task read; promote if it's ours in-progress.
    //   Ok(None)     — a *successful* read proves the task is gone; clear.
    //   Err(e)       — the read itself FAILED (network, GitHub 403/rate-limit,
    //                  timeout, malformed response). This is NOT proof the task
    //                  is gone, so clearing the marker here strands a finished
    //                  task in-progress forever (the worker wrote its marker
    //                  exactly once). Leave the marker in place, defer, and
    //                  retry next tick.
    let loaded =
        shelbi_state::issue_store_for_project(project).and_then(|store| store.get(&task_id));

    // Any successful read ends a prior load-error outage, so drop the deferral
    // sidecar (best-effort) — the next outage should log afresh.
    if loaded.is_ok() {
        if let Err(e) =
            crate::workspace::clear_deferred_marker(host, &deferred_marker)
        {
            tracing::debug!(workspace = %workspace.name, error = %e, "clear_deferred_marker failed");
        }
    }

    match loaded {
        Ok(Some(tf))
            if tf.task.column == Column::in_progress()
                && tf.task.assigned_to.as_deref() == Some(workspace.name.as_str()) =>
        {
            // A developer may name the page the review should open on, beside
            // its ready marker. Read only here, at handoff, so an idle dev slot
            // costs no extra read per tick; it fills an empty path only (the
            // review agent's choice wins).
            crate::review_path_marker::apply_review_path_marker(
                project,
                machine,
                workspace,
                host,
                &task_id,
                crate::review_path_marker::MarkerSource::Developer,
            );
            // Resolve the forward target from the task's workflow, in order:
            //
            //   1. A declared forward edge to an agent-owned active **gate**
            //      (e.g. `in-progress -> adversarial-review`). When the
            //      workflow routes finished work *through* an automated review
            //      stage before the human handoff, the ready marker must
            //      follow that declared edge — running its `push_branch` /
            //      `open_pr` actions and landing the card in the gate so its
            //      agent auto-dispatches — rather than skipping the gate and
            //      jumping straight to the handoff status. Resolved strictly
            //      (see `Workflow::forward_agent_active_gate`): a unique
            //      agent-owned active target, else we fall through so the
            //      default direct `in-progress -> review` shape is unchanged.
            //   2. The first handoff-category status (the common shape — the
            //      developer hands a review card to a human).
            //   3. A workflow with no handoff status (e.g. a subtask flow that
            //      merges straight to done): fall back to the active status's
            //      outgoing merge-firing edge and auto-advance along it, so the
            //      finished task isn't stranded in-progress. That edge lands
            //      the task directly in its (done) target — it is NOT a
            //      handoff, so it can never be routed to a review workspace,
            //      which only receives tasks sitting in a handoff-category
            //      status.
            //
            // None of the three → nothing to advance to; clear the
            // (misconfigured) marker below.
            let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task)
                .unwrap_or_else(|_| default_workflow());
            let from_status = resolve_current_status_id(&workflow, Column::in_progress());
            // A result workflow hands off `.shelbi/result.md` instead of
            // commits. Read and check it first: a workflow that says `produces:
            // result` refuses a handoff without one (or with changed files),
            // and the result's outcome decides where a workflow with no review
            // status goes. `None` for a workflow that hands off changes.
            let handed_result = match crate::result_handoff::check_result_handoff(
                project, workspace, machine, host, &workflow, &tf.task, &task_id,
            ) {
                crate::result_handoff::ResultCheck::Proceed(r) => r,
                crate::result_handoff::ResultCheck::Hold => return true,
            };
            // `is_merge_edge_advance` is true only when there is NO handoff
            // status and we're auto-advancing straight to a terminal status
            // along a `merge`-firing edge. In that case the merge is
            // load-bearing and must land BEFORE the task is marked done (see
            // below); a handoff to a review status — and, likewise, a move into
            // an agent-owned active gate — instead runs its edge actions
            // (serving) BEFORE the move (gated), then finishes AFTER,
            // best-effort.
            let (to_status, is_merge_edge_advance) = if let Some(gate) =
                workflow.forward_agent_active_gate(&from_status)
            {
                tracing::info!(workspace = %workspace.name, task = %task_id, from = %from_status, to = %gate.to, "workflow declares an agent-owned active gate; routing ready handoff through it");
                (gate.to.clone(), false)
            } else if let Some(handoff) = workflow
                .statuses
                .iter()
                .find(|s| s.category == StatusCategory::Handoff)
            {
                (handoff.id.clone(), false)
            } else if let Some(edge) = workflow.outgoing_merge_transitions(&from_status).first() {
                tracing::info!(workspace = %workspace.name, task = %task_id, from = %from_status, to = %edge.to, "workflow declares no handoff status; auto-advancing along merge transition");
                (edge.to.clone(), true)
            } else if let Some(result) = &handed_result {
                // A result with no review status to wait in: a success is the
                // end of the issue; anything else stays in progress for the
                // orchestrator, with the result saved and the marker consumed.
                match workflow.statuses.iter().find(|s| s.category == StatusCategory::Done) {
                    Some(done) if result.outcome == shelbi_core::ResultOutcome::Succeeded => {
                        tracing::info!(workspace = %workspace.name, task = %task_id, to = %done.id, "workflow declares no handoff status; a succeeded result goes to done");
                        (done.id.clone(), false)
                    }
                    done => {
                        let reason = if done.is_some() { "not-succeeded" } else { "no-done-status" };
                        hold_unsucceeded_result(project, workspace, machine, host, &tf, result, reason, &marker);
                        return true;
                    }
                }
            } else {
                tracing::warn!(workspace = %workspace.name, task = %task_id, "workflow declares no handoff status and no merge transition out of the active status; clearing ready marker");
                if let Err(e) = shelbi_state::append_marker_skipped_event(
                    &task_id,
                    &workspace.name,
                    "no-forward-target",
                ) {
                    tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_marker_skipped_event failed");
                }
                let _ = crate::workspace::clear_ready_marker(host, &marker);
                return true;
            };
            let to_column = Column::from_status_id(&to_status);

            // Verify the worktree is actually safe to hand off BEFORE touching
            // git (rebase / push / the edge's `open_pr` / `merge`). A ready
            // marker is a one-way "I'm done" signal the poller never validated:
            // a worker that wrote it with uncommitted work, or on a branch equal
            // to its base, used to get an empty push, a no-op PR, and a review
            // card with an empty diff — its uncommitted work then stranded in a
            // worktree the next dispatch resets. On a PR workflow the empty
            // branch loops on the `open_pr` failure every tick. Refuse first:
            // leave the card in its active status with the marker in place (so
            // the handoff auto-proceeds once the worker commits), record the
            // reason on `events.log`, and nudge the worker in its pane — deduped
            // to once per distinct reason via the refusal sidecar. Only runs for
            // a workflow whose forward edge actually touches git; a pure
            // status-move workflow has nothing to push and is never blocked.
            // With No Git there are no commits to check: the marker is the
            // handoff.
            if !project.no_git()
                && !verify_handoff_or_refuse(
                    project, workspace, machine, host, &workflow, &tf.task, &from_status, &to_status,
                    &task_id,
                )
            {
                return true;
            }

            // A workflow that produces no branch, on a branch with nothing on
            // it, has no git work to hand off: publishing it would only leave
            // an empty branch on origin. Real commits still go through the
            // rebase and push below, so nothing a worker committed is stranded.
            let no_branch_work = project.no_git()
                || handoff_has_no_branch_work(project, workspace, machine, host, &workflow, &tf.task);

            // The folder workspace's handoff is what the folder holds now, for
            // the review to compare with what it held at the start.
            crate::folder::record_listing(project, workspace, machine, &task_id, shelbi_state::folder_listing::Moment::Handoff);

            // Auto-rebase the workspace's branch onto its base branch (the
            // branch the work merges into — see
            // `rebase_workspace_branch_before_handoff`) before the column
            // move, so the human reviewer sees a single clean diff instead of
            // running the rebase + force-push by hand. Done BEFORE the move
            // (rather than blocking on it) so the
            // row showing up already reflects the rewritten branch; a conflict
            // is logged but doesn't block the handoff.
            if !no_branch_work {
                rebase_workspace_branch_before_handoff(project, workspace, machine, host, &task_id);
            }

            // Push the workspace's (possibly rebased/amended) local branch tip
            // to origin BEFORE the column move, force-with-lease when the branch
            // was rewritten. This is the handoff of record: the review checkout,
            // Zen probe, and PR all read `origin/<branch>`, so a stale remote tip
            // strands the reconciled work locally and hands off the old commit.
            // Unlike the advisory rebase above, a failed push is load-bearing:
            // leave the marker in place (so we retry next tick) and return
            // WITHOUT moving the task, rather than silently advancing to review
            // on the stale tip. The push step logs its own event either way.
            if !no_branch_work
                && !push_workspace_branch_before_handoff(project, workspace, machine, host, &task_id)
            {
                tracing::warn!(
                    workspace = %workspace.name,
                    task = %task_id,
                    "handoff push failed; leaving ready marker in place and NOT advancing to review",
                );
                return true;
            }

            // The push just published a new version of the branch, past any
            // commit an earlier Zen probe pinned (a bounced task's last round),
            // so that flow is over and the next probe starts a fresh one. Kept,
            // its stale pin refused the next landing of a green head. Done only
            // now because the push above may need the record to trust its own
            // earlier integration push, and before the edge's actions below,
            // which may run a `merge` that consults it.
            crate::zen_flow::forget_superseded(&project.name, &task_id);

            // Save the result before the edge's actions, so a `run:` command on
            // it reads the saved file (`SHELBI_RESULT`). Saving is idempotent
            // per round, so a retry after a failed move reuses it. A failed
            // save holds the handoff: the hub's copy is the record of the work.
            let saved_result = match &handed_result {
                Some(result) => {
                    match crate::result_handoff::save_handoff_result(project, &tf, &workspace.name, result) {
                        Ok(saved) => Some(saved),
                        Err(e) => {
                            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "saving the handed-off result failed; leaving the marker in place");
                            return true;
                        }
                    }
                }
                None => None,
            };

            // Handoff-less workflow advancing straight to a terminal status
            // along a `merge` edge: the integration is load-bearing and must
            // succeed BEFORE the task is marked done. A failed or no-op merge
            // that only got logged after the move would strand the task as
            // "done" with nothing merged (the silent-no-op incident). Detach
            // the worktree first so the same edge's `delete_branch` isn't
            // blocked by the still-held branch, run and gate on the merge, then
            // let the move proceed. The edge's remaining cleanup runs after the
            // move via `execute_transition_except` (merge skipped) below.
            if is_merge_edge_advance {
                let merge_base = workflow
                    .resolve_git(&tf.task.string_params())
                    .ok()
                    .flatten()
                    .and_then(|g| g.base_branch)
                    .unwrap_or_else(|| project.base_branch().to_string());
                if !project.no_git() {
                    detach_workspace_worktree_after_handoff(workspace, machine, host, &task_id);
                }
                match crate::transition::execute_merge_action(
                    project,
                    &project.name,
                    &tf.task,
                    &tf.body,
                    &workflow,
                    &from_status,
                    &to_status,
                ) {
                    Ok(outcome) => {
                        let detail = outcome
                            .as_ref()
                            .map(|o| o.line.replace('\n', "; "))
                            .unwrap_or_else(|| "no-merge-action".into());
                        // A skipped merge merged nothing, so nothing says it
                        // did: the edge's `actions-skipped` line is its record.
                        if outcome.as_ref().is_some_and(|o| o.skipped().is_some()) {
                            tracing::info!(workspace = %workspace.name, task = %task_id, detail = %detail, "ready-handoff merge skipped");
                        } else {
                            if let Err(e) = shelbi_state::append_merge_event(
                                &task_id,
                                &workspace.name,
                                &merge_base,
                                "ok",
                                &detail,
                            ) {
                                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_merge_event failed");
                            }
                            tracing::info!(workspace = %workspace.name, task = %task_id, base = %merge_base, detail = %detail, "ready-handoff merge landed");
                        }
                    }
                    Err(e) => {
                        // The parent moved under the subtask (a sibling merged)
                        // and the branch no longer rebases onto it cleanly. No
                        // retry fixes that; only the worker can. Hand the task
                        // back to it rather than retrying every tick.
                        if let Some(conflict) =
                            crate::merge_conflict::RebaseConflict::from_error(&e)
                        {
                            crate::merge_conflict::hand_back(
                                project,
                                workspace,
                                machine,
                                host,
                                addr,
                                &marker,
                                &task_id,
                                &conflict,
                                &e.to_string(),
                            );
                            return true;
                        }
                        // Merge failed: leave the task in-progress and the
                        // marker in place so a transient failure (e.g. a
                        // concurrent non-fast-forward push race) retries next
                        // tick; a persistent conflict keeps emitting until a
                        // human intervenes. Do NOT advance to done.
                        let detail = e.to_string();
                        if let Err(ev) = shelbi_state::append_merge_event(
                            &task_id,
                            &workspace.name,
                            &merge_base,
                            "failed",
                            &detail,
                        ) {
                            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %ev, "append_merge_event failed");
                        }
                        tracing::warn!(
                            workspace = %workspace.name,
                            task = %task_id,
                            base = %merge_base,
                            error = %detail,
                            "handoff-less merge edge failed; leaving task in-progress and marker in place (NOT advancing to done)",
                        );
                        return true;
                    }
                }
            } else {
                // Review handoff: run the edge's actions (`push_branch`,
                // `open_pr`) and GATE the column move on them, BEFORE advancing
                // — the mirror of the merge-edge gate above. Running the
                // transition first is what stops a failed action from silently
                // stranding a review card with no PR: the pre-handoff push
                // already published the branch (so `push_branch` no-ops and
                // `open_pr` is idempotent), so on failure we can leave the card
                // in-progress with the marker in place and retry the whole
                // edge next tick. A failure records a `handoff-action-failed`
                // line so the deferral is visible rather than a swallowed warn.
                //
                // Note this fires with the worker's worktree still holding the
                // branch (detach happens only after the move below); both
                // `push_branch` (pushes `refs/heads/<branch>`) and `open_pr`
                // (`gh pr create --head <branch>`) are independent of the
                // worktree's HEAD, so the held branch doesn't matter here.
                match crate::transition::execute_transition_reporting(
                    project,
                    &project.name,
                    &tf.task,
                    &tf.body,
                    &workflow,
                    &from_status,
                    &to_status,
                ) {
                    Ok(outcomes) => {
                        for o in outcomes {
                            tracing::info!(workspace = %workspace.name, task = %task_id, action = %o.action, line = %o.line, "ready-handoff action fired");
                        }
                    }
                    Err(fa) => {
                        let action = fa
                            .action
                            .map(|a| a.as_str())
                            .unwrap_or("unknown");
                        let detail = fa.error.to_string();
                        if let Err(ev) = shelbi_state::append_handoff_action_failed_event(
                            &task_id,
                            &workspace.name,
                            action,
                            &detail,
                        ) {
                            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %ev, "append_handoff_action_failed_event failed");
                        }
                        tracing::warn!(
                            workspace = %workspace.name,
                            task = %task_id,
                            action = %action,
                            error = %detail,
                            "ready-handoff transition action failed; leaving ready marker in place and NOT advancing to review",
                        );
                        return true;
                    }
                }
            }

            // Route the status advance through the issue-tracker seam so the
            // handoff flips the board wherever it lives: for the filesystem
            // backend this is exactly `move_task` (which `move_status` wraps);
            // for a `github` board it swaps the issue's `shelbi:status/*` label
            // to the review status (plan §3 — "the poller flips the issue's
            // label"). `move_status` returns `Some` only on an actual change,
            // matching the old `move_task` contract.
            let advance = shelbi_state::resolve_issue_store(&project.name, &project.issue_tracker)
                .and_then(|store| {
                    store.move_status(
                        &task_id,
                        &to_column,
                        shelbi_state::READY_MARKER_HANDOFF_CAUSE,
                    )
                });
            match advance {
                Ok(Some(mv)) => {
                    if let Err(e) = shelbi_state::append_task_event(
                        &project.name,
                        &task_id,
                        &mv.workflow,
                        mv.from,
                        mv.to,
                        shelbi_state::READY_MARKER_HANDOFF_CAUSE,
                    ) {
                        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_task_event failed");
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    // Leave the marker in place so we retry on the next tick.
                    tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "status advance on ready handoff failed");
                    return true;
                }
            }

            if is_merge_edge_advance {
                // Merge already landed and the worktree was detached above; now
                // that the task is done, fire the edge's REMAINING actions
                // (`delete_branch`, etc.) and `run:`/`ready:` commands, skipping
                // the merge so it isn't re-run (a second merge would fail "no
                // commits beyond target" and short-circuit before cleanup).
                // Best-effort — the move already happened.
                match crate::transition::execute_transition_except(
                    project,
                    &project.name,
                    &tf.task,
                    &tf.body,
                    &workflow,
                    &from_status,
                    &to_status,
                    &[shelbi_core::TransitionAction::Merge],
                ) {
                    Ok(outcomes) => {
                        for o in outcomes {
                            tracing::info!(workspace = %workspace.name, task = %task_id, action = %o.action, line = %o.line, "ready-handoff cleanup action fired");
                        }
                    }
                    Err(e) => {
                        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "ready-handoff cleanup/command failed (the task already moved)");
                    }
                }
            } else {
                // Handoff to a review status. The edge's actions
                // (`push_branch`, `open_pr`, plus any `run:`/`ready:` serving
                // commands) already ran and succeeded BEFORE the move above —
                // that gate is what guarantees a review card arrives with its
                // PR. All that's left is to release the worker's worktree from
                // the task branch now that the move landed: detach the HEAD in
                // place so `<task.branch>` is no longer held by any worktree, or
                // the review checkout and the later merge / `delete_branch` die
                // on `already checked out at <worktree>`. Its failure never
                // rolls the handoff back (the promoted task is the source of
                // truth). This is also the missed-marker recovery path (this
                // whole function runs on later ticks even after the pane has
                // died), so both routes leave the branch free. With No Git
                // there is no branch to free.
                if !project.no_git() {
                    detach_workspace_worktree_after_handoff(workspace, machine, host, &task_id);
                }
            }

            if let Some(saved) = &saved_result {
                crate::result_handoff::post_result_comment(project, &task_id, &workspace.name, saved.round, true);
                crate::result_handoff::clear_worktree_result(
                    host,
                    &crate::workspace::workspace_worktree(machine, workspace),
                );
            }

            tracing::info!(workspace = %workspace.name, task = %task_id, to = %to_status, "advanced task via ready marker");

            // Close the dev session on completion (spec §16). Best-effort and
            // idempotent. A `review`-tagged workspace is left running (it holds
            // a loaded task, not a just-finished in-progress one).
            if !project.effective_tags(workspace).contains("review") {
                if let Err(e) = crate::workspace::kill_workspace_pane(
                    &project.name,
                    host,
                    addr,
                    &workspace.name,
                    KillReason::Handoff,
                ) {
                    tracing::warn!(
                        workspace = %workspace.name,
                        task = %task_id,
                        error = %e,
                        "close dev session on completion failed",
                    );
                } else {
                    tracing::info!(
                        workspace = %workspace.name,
                        task = %task_id,
                        "closed dev session on completion; workspace idle",
                    );
                }
            }
        }
        Ok(Some(_)) => {
            // The task loaded fine but is no longer `in_progress`-and-assigned to
            // this workspace — an out-of-band board move / relabel / reassignment
            // raced the worker's marker write. Clearing is correct (the marker is
            // stale), but record WHY on the event stream so a written handoff
            // marker is never *silently* discarded (the missed-handoff blind spot).
            tracing::debug!(workspace = %workspace.name, task = %task_id, "stale ready marker (task not in-progress for this workspace); clearing");
            if let Err(e) = shelbi_state::append_marker_skipped_event(
                &task_id,
                &workspace.name,
                "not-in-progress",
            ) {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_marker_skipped_event failed");
            }
        }
        Ok(None) => {
            // A *successful* board read shows the task no longer exists — the
            // marker genuinely names a task that's gone (worktree reused, card
            // deleted). Safe to clear; record it so the clear is auditable.
            tracing::warn!(workspace = %workspace.name, task = %task_id, "ready marker names unloadable task; clearing");
            if let Err(e) =
                shelbi_state::append_marker_skipped_event(&task_id, &workspace.name, "task-gone")
            {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_marker_skipped_event failed");
            }
        }
        Err(e) => {
            // The read FAILED — a transient backend error, not proof the task
            // is gone. Leave the marker in place so the next tick retries and
            // promotes on the first successful read. Log — and record the
            // deferral on events.log — once per outage, deduped on the error
            // class via the sidecar, rather than every tick.
            let class = classify_store_error(&e);
            let already =
                crate::workspace::read_deferred_marker(host, &deferred_marker)
                    .ok()
                    .flatten();
            if already.as_deref() != Some(class) {
                tracing::warn!(workspace = %workspace.name, task = %task_id, class = %class, error = %e, "ready marker load failed; deferring promotion and leaving marker in place");
                if let Err(ev) = shelbi_state::append_marker_deferred_event(
                    &task_id,
                    &workspace.name,
                    class,
                ) {
                    tracing::warn!(workspace = %workspace.name, task = %task_id, error = %ev, "append_marker_deferred_event failed");
                }
                if let Err(w) = crate::workspace::write_deferred_marker(
                    host,
                    &deferred_marker,
                    class,
                ) {
                    tracing::debug!(workspace = %workspace.name, task = %task_id, error = %w, "write_deferred_marker failed; may re-log next tick");
                }
            } else {
                tracing::debug!(workspace = %workspace.name, task = %task_id, class = %class, "ready marker load still failing; promotion still deferred");
            }
            // Return WITHOUT clearing the marker: the signal must survive the
            // outage.
            return true;
        }
    }

    if let Err(e) = crate::workspace::clear_ready_marker(host, &marker) {
        tracing::warn!(workspace = %workspace.name, error = %e, "clear_ready_marker failed");
    }
    true
}

/// A result that didn't succeed (or any result, on a workflow with no done
/// status either), on a workflow with no review status to wait in: save it
/// (and post it), tell the orchestrator with a `result status=needs-attention`
/// line, and consume the marker. The card stays in progress and the worker's
/// pane stays open, so the orchestrator decides what comes next. A failed save
/// leaves the marker to retry.
#[allow(clippy::too_many_arguments)]
fn hold_unsucceeded_result(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    tf: &shelbi_state::IssueFile,
    result: &shelbi_core::IssueResult,
    reason: &str,
    marker: &std::path::Path,
) {
    let task_id = tf.task.id.as_str();
    let saved = match crate::result_handoff::save_handoff_result(project, tf, &workspace.name, result) {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "saving the handed-off result failed; leaving the marker in place");
            return;
        }
    };
    if let Err(e) = shelbi_state::append_result_event(
        &project.name,
        task_id,
        &workspace.name,
        "needs-attention",
        Some(saved.round),
        Some(result.outcome.as_str()),
        Some(reason),
    ) {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_result_event failed");
    }
    crate::result_handoff::post_result_comment(project, task_id, &workspace.name, saved.round, true);
    crate::result_handoff::clear_worktree_result(host, &crate::workspace::workspace_worktree(machine, workspace));
    let _ = crate::workspace::clear_ready_marker(host, marker);
    tracing::info!(workspace = %workspace.name, task = %task_id, outcome = %result.outcome, "result handed off with no review status and no success; left in progress for the orchestrator");
}

/// Classify a failed read or write of a task into a short, stable token for the
/// `reason=marker-deferred:<class>` and `transition-marker` events.log lines and
/// the once-per-outage WARN. Groups the transient backend failures the ready-marker handoff must
/// ride out — a network blip, a GitHub 403 / rate-limit, a timeout, a malformed
/// response — so a reader can see *why* a promotion is deferred without the full
/// error string. Best-effort: the load is retried regardless of class, so an
/// imperfect bucket only affects the log token, never the retry.
fn classify_store_error(err: &shelbi_core::Error) -> &'static str {
    use shelbi_core::Error;
    let msg = err.to_string().to_ascii_lowercase();
    if msg.contains("403") || msg.contains("rate limit") || msg.contains("rate-limit") {
        "http-403"
    } else if msg.contains("timed out") || msg.contains("timeout") {
        "timeout"
    } else if matches!(err, Error::Yaml(_))
        || msg.contains("malformed")
        || msg.contains("invalid json")
        || msg.contains("expected value")
        || msg.contains("mismatched frontmatter")
    {
        "malformed"
    } else if matches!(err, Error::Command { .. }) || matches!(err, Error::Io(_)) {
        // A shelled-out backend command (`gh api …`) or a raw I/O failure that
        // isn't one of the more specific buckets above: treat as a network /
        // connectivity class — the dominant transient cause.
        "network"
    } else {
        "other"
    }
}

/// The board move an agent-transition request resolves to, or the reason it was
/// refused. Pure data produced by [`decide_transition`] so the validation +
/// resolution logic is unit-testable without touching disk.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TransitionDecision {
    /// The requested edge is allowed. Move the task to `to_column` and fire the
    /// `from_status -> to_status` edge's declared actions. `from_status` /
    /// `to_status` are the workflow status ids (verb expanded), needed to look
    /// up the edge's `actions:`.
    Apply {
        from_status: String,
        to_status: String,
        to_column: Column,
    },
    /// The request is refused — `reason` is a short token for the log. The task
    /// is NOT moved; the marker is still consumed so a persistently-illegal
    /// request doesn't re-log every tick.
    Reject { reason: &'static str },
}

/// Resolve the workflow status id a task in `current_column` currently occupies.
/// A task's position is itself a status id, so this is an identity when the
/// workflow declares that id; it only falls back to a same-category status
/// (so a workflow that renamed `review` to `qa` still resolves) or, last, the
/// stored id string when the workflow declares nothing compatible.
fn resolve_current_status_id(workflow: &Workflow, current_column: Column) -> String {
    let stored = current_column.as_str();
    if workflow.status(stored).is_some() {
        return stored.to_string();
    }
    let cat = current_column.category();
    workflow
        .statuses
        .iter()
        .find(|s| s.category == cat)
        .map(|s| s.id.clone())
        .unwrap_or_else(|| stored.to_string())
}

/// Pure core of the agent-transition handler. Given the task's current column,
/// its workflow, and the raw target the agent wrote (a status id, or the
/// `reject` / `bounce` verb sugar), decide whether the requested edge is legal
/// and where it lands.
///
/// Validation, in order:
///
/// 1. **Verb expansion.** `reject` / `bounce` resolve through
///    [`Workflow::gate_reject_status`] to the target of the current status's
///    declared `-> active` edge (the developer's working column), falling back
///    to the first active status other than the current one — the "send it back
///    to be reworked" target, and the mirror of the pass path's
///    [`Workflow::gate_pass_status`]. A workflow with no other active status
///    can't be bounced into, so the request is refused.
/// 2. **Target must be declared.** The resolved target must be a status id the
///    workflow declares.
/// 3. **Edge must be permitted.** If the workflow declares a `transitions:`
///    block, the `current -> target` edge must appear in it — agents may only
///    take edges the workflow author sanctioned. With no `transitions:` block,
///    moves are any-to-any (both statuses just have to be declared), matching
///    [`Workflow::transition_allowed`].
/// 4. **Must actually move.** A target resolving to the status the task is
///    already in is refused as a no-op (guarding against unassigning a task
///    that wouldn't actually change lanes).
fn decide_transition(
    workflow: &Workflow,
    current_column: Column,
    raw_target: &str,
) -> TransitionDecision {
    let from_status = resolve_current_status_id(workflow, current_column);

    let to_status = match raw_target {
        // The `reject` / `bounce` sugar sends the task back to the developer's
        // working column. Resolve it through `Workflow::gate_reject_status`,
        // the same helper the pass path uses via `gate_pass_status`, so a gate's
        // reject target follows the workflow's declared `gate -> active` edge
        // rather than blindly picking the first active status. The two agree in
        // the canonical ordering but diverge when `in-progress` is not declared
        // first — a bare "first active" scan would then bounce to the wrong
        // active status (or to the gate itself).
        "reject" | "bounce" => match workflow.gate_reject_status(&from_status) {
            Some(s) => s.id.clone(),
            None => {
                return TransitionDecision::Reject {
                    reason: "no-active-status",
                }
            }
        },
        other => other.to_string(),
    };

    if workflow.status(&to_status).is_none() {
        return TransitionDecision::Reject {
            reason: "unknown-target-status",
        };
    };

    let allowed = match &workflow.transitions {
        Some(ts) => ts
            .iter()
            .any(|t| t.from == from_status && t.to == to_status),
        None => true,
    };
    if !allowed {
        return TransitionDecision::Reject {
            reason: "edge-not-in-workflow",
        };
    }

    // The target's status id IS the destination position — no category round
    // trip, so a move between two distinct statuses in the same category is a
    // real move, not a false no-op.
    if to_status == from_status {
        return TransitionDecision::Reject {
            reason: "target-is-current-status",
        };
    }
    let to_column = Column::from_status_id(&to_status);

    TransitionDecision::Apply {
        from_status,
        to_status,
        to_column,
    }
}

/// Check the workspace's agent-transition marker and, if it names this
/// workspace's own task and requests an edge the workflow permits, apply the
/// move. The generalization of [`maybe_apply_ready_handoff`] to arbitrary
/// (including backward) status transitions — see
/// [`crate::workspace::workspace_transition_marker`] for the
/// marker path + format.
///
/// Best-effort and idempotent, matching the review-marker contract. The agent
/// writes its verdict exactly once, so every outcome that doesn't apply it lands
/// a `transition-marker` line on `events.log`
/// ([`shelbi_state::append_transition_marker_event`]), which is the only way the
/// orchestrator can see a card that stopped moving:
///
/// - A marker naming a task **not owned by this workspace** (stale worktree
///   reuse, or a foreign id a stray program dropped) or a task a successful read
///   shows is **gone** is dropped: cleared without moving.
/// - A move whose **workflow forbids the edge** is refused and the marker
///   cleared, so a persistently-illegal request doesn't re-log forever.
/// - A **failed read of the task** (network, GitHub 403/rate-limit, timeout,
///   malformed response) proves nothing about the task, so the marker stays and
///   the next tick retries. Same contract as [`maybe_apply_ready_handoff`].
/// - A successful move emits a `reason=workspace:agent-transition` task event,
///   fires any actions the edge declares (a bounce edge typically has none),
///   then **closes the finishing pane** so the orchestrator re-dispatches the
///   task fresh onto an appropriate workspace off the resulting event. Ordering
///   is load-bearing: move first, then close, never strand work — the move also
///   clears the task's owner ([`shelbi_state::move_task_and_unassign`]) so the
///   just-closed pane isn't seen by the supervisor as still holding active work.
/// - A failed read or a failed move leaves the marker in place to retry, deduped
///   to one `events.log` line per failure via the sidecar
///   ([`crate::workspace::workspace_transition_deferred_marker`]); every other
///   path consumes the marker exactly once.
fn maybe_apply_transition(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
) {
    let mut marker =
        crate::workspace::workspace_transition_marker(machine, workspace);
    let legacy_marker =
        crate::workspace::legacy_workspace_transition_marker(machine, workspace);
    let req = match crate::workspace::read_transition_marker(host, &marker) {
        Ok(Some(r)) => r,
        // Transition fallback (see `maybe_apply_ready_handoff`): a gate worker
        // dispatched before the markers moved from `.claude/` to `.shelbi/`
        // still writes the legacy path. Read it when the new marker is absent
        // and point `marker` at it so the clears below target the right file.
        // Remove this arm in a later release.
        Ok(None) => match crate::workspace::read_transition_marker(host, &legacy_marker)
        {
            Ok(Some(r)) => {
                marker = legacy_marker;
                r
            }
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(workspace = %workspace.name, error = %e, "read_transition_marker (legacy path) failed");
                return;
            }
        },
        Err(e) => {
            // Torn / hostile body — leave the marker (read didn't clear it) so a
            // half-flushed write survives to the next tick.
            tracing::warn!(workspace = %workspace.name, error = %e, "read_transition_marker failed");
            return;
        }
    };

    let deferred_marker =
        crate::workspace::workspace_transition_deferred_marker(machine, workspace);

    // Go straight to the store (rather than `load_issue`, which folds a
    // successful "no such task" read into an `Err`): only `Ok(None)` proves the
    // task is gone. See the matching read in `maybe_apply_ready_handoff`.
    let loaded = shelbi_state::issue_store_for_project(project)
        .and_then(|store| store.get(&req.task_id));
    match &loaded {
        Ok(Some(tf)) if tf.task.assigned_to.as_deref() == Some(workspace.name.as_str()) => {
            // Load the task's workflow; fall back to the built-in default
            // (no transitions → any-to-any) if the YAML is missing or invalid,
            // so a transient workflow typo doesn't wedge the bounce.
            let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task)
                .unwrap_or_else(|_| default_workflow());

            match decide_transition(&workflow, tf.task.column.clone(), &req.target) {
                TransitionDecision::Reject { reason } => {
                    tracing::warn!(
                        workspace = %workspace.name,
                        task = %req.task_id,
                        target = %req.target,
                        reason,
                        "agent transition rejected; clearing marker without moving",
                    );
                    record_transition_outcome(project, workspace, &req, "refused", reason);
                }
                TransitionDecision::Apply {
                    from_status,
                    to_status,
                    to_column,
                } => {
                    match shelbi_state::resolve_issue_store(&project.name, &project.issue_tracker)
                        .and_then(|s| {
                            s.move_status_and_unassign(
                                &req.task_id,
                                &to_column,
                                "workspace:agent-transition",
                            )
                        }) {
                        Ok(Some(mv)) => {
                            if let Err(e) = shelbi_state::append_task_event(
                                &project.name,
                                &req.task_id,
                                &mv.workflow,
                                mv.from,
                                mv.to,
                                "workspace:agent-transition",
                            ) {
                                tracing::warn!(workspace = %workspace.name, task = %req.task_id, error = %e, "append_task_event failed");
                            }

                            // Fire any side-effect actions the edge declares
                            // (a bounce edge typically declares none; a gate
                            // that closes a PR on send-back would attach
                            // `close_pr`). Reuses the same primitive path the
                            // workflow engine walks. Best-effort — the move
                            // already happened, so an action failure logs but
                            // doesn't roll it back.
                            match crate::transition::execute_transition(
                                project,
                                &project.name,
                                &tf.task,
                                &tf.body,
                                &workflow,
                                &from_status,
                                &to_status,
                            ) {
                                Ok(outcomes) => {
                                    for o in outcomes {
                                        tracing::info!(
                                            workspace = %workspace.name,
                                            task = %req.task_id,
                                            action = %o.action,
                                            line = %o.line,
                                            "agent-transition action fired",
                                        );
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(workspace = %workspace.name, task = %req.task_id, error = %e, "agent-transition action failed");
                                }
                            }

                            tracing::info!(
                                workspace = %workspace.name,
                                task = %req.task_id,
                                from = %from_status,
                                to = %to_status,
                                "applied agent transition via marker",
                            );

                            // Close the finishing pane so the slot frees and the
                            // orchestrator re-dispatches fresh off the emitted
                            // event. Best-effort and idempotent — a pane already
                            // gone is a silent no-op — and it runs only AFTER the
                            // move so work is never stranded.
                            if let Err(e) = crate::workspace::kill_workspace_pane(
                                &project.name,
                                host,
                                addr,
                                &workspace.name,
                                KillReason::Handoff,
                            ) {
                                tracing::warn!(workspace = %workspace.name, task = %req.task_id, error = %e, "close pane after agent transition failed");
                            } else {
                                tracing::info!(workspace = %workspace.name, task = %req.task_id, "closed pane after agent transition; workspace idle");
                            }
                        }
                        Ok(None) => {
                            // Already in the target column — `decide_transition`
                            // rejects same-column targets, so this is a rare
                            // race (the task moved between our load and the
                            // move). Nothing to do but clear the marker.
                            tracing::debug!(workspace = %workspace.name, task = %req.task_id, "agent transition no-op (task already at target); clearing marker");
                            record_transition_outcome(
                                project,
                                workspace,
                                &req,
                                "dropped",
                                "already-at-target",
                            );
                        }
                        Err(e) => {
                            // Leave the marker in place so we retry next tick.
                            defer_transition(
                                project,
                                workspace,
                                host,
                                &deferred_marker,
                                &req,
                                "move-failed",
                                &e,
                            );
                            return;
                        }
                    }
                }
            }
        }
        Ok(Some(_)) => {
            tracing::debug!(workspace = %workspace.name, task = %req.task_id, "stale/foreign transition marker (task not owned by this workspace); clearing");
            record_transition_outcome(project, workspace, &req, "dropped", "not-owned");
        }
        Ok(None) => {
            tracing::warn!(workspace = %workspace.name, task = %req.task_id, "transition marker names a task that no longer exists; clearing");
            record_transition_outcome(project, workspace, &req, "dropped", "task-gone");
        }
        Err(e) => {
            // The read FAILED, which is not proof of anything about the task.
            // Clearing here loses the gate's one-shot verdict and parks the card
            // in the gate for good, so return with the marker in place.
            defer_transition(
                project,
                workspace,
                host,
                &deferred_marker,
                &req,
                "load-failed",
                e,
            );
            return;
        }
    }

    if let Err(e) = crate::workspace::clear_transition_marker(host, &marker) {
        tracing::warn!(workspace = %workspace.name, error = %e, "clear_transition_marker failed");
    }
    // The marker is consumed, so any outage it was riding out is over for this
    // request. Clear the dedupe token so the next deferral logs afresh.
    if let Err(e) = crate::workspace::clear_deferred_marker(host, &deferred_marker) {
        tracing::debug!(workspace = %workspace.name, error = %e, "clear_deferred_marker failed");
    }
}

/// Record a transition marker outcome that did not apply the agent's request on
/// `events.log`. Best-effort: a failed append logs and never blocks the poller.
fn record_transition_outcome(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    req: &crate::workspace::TransitionRequest,
    status: &str,
    reason: &str,
) {
    if let Err(e) = shelbi_state::append_transition_marker_event(
        &project.name,
        &req.task_id,
        &workspace.name,
        &req.target,
        status,
        reason,
    ) {
        tracing::warn!(workspace = %workspace.name, task = %req.task_id, error = %e, "append_transition_marker_event failed");
    }
}

/// Keep a transition marker in place across a failed read or move, recording the
/// deferral once rather than every tick. The sidecar holds the current
/// `<stage>:<class>` token, so a change of stage or error class logs again but a
/// repeat of the same failure stays quiet until the marker is consumed.
fn defer_transition(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    deferred_marker: &std::path::Path,
    req: &crate::workspace::TransitionRequest,
    stage: &str,
    err: &shelbi_core::Error,
) {
    let token = format!("{stage}:{}", classify_store_error(err));
    let already = crate::workspace::read_deferred_marker(host, deferred_marker)
        .ok()
        .flatten();
    if already.as_deref() == Some(token.as_str()) {
        tracing::debug!(workspace = %workspace.name, task = %req.task_id, reason = %token, "agent transition still deferred");
        return;
    }
    tracing::warn!(workspace = %workspace.name, task = %req.task_id, reason = %token, error = %err, "agent transition deferred; leaving marker in place");
    record_transition_outcome(project, workspace, req, "deferred", &token);
    if let Err(e) = crate::workspace::write_deferred_marker(host, deferred_marker, &token) {
        tracing::debug!(workspace = %workspace.name, task = %req.task_id, error = %e, "write_deferred_marker failed; may re-log next tick");
    }
}

/// Gate the ready handoff on the worktree actually being safe to hand off,
/// *before* any git runs (rebase / push / the edge's `open_pr` / `merge`).
///
/// Returns `true` when the handoff may proceed, `false` when it was refused (the
/// caller returns without advancing, leaving the card in its active status and
/// the ready marker in place so the handoff auto-retries once the worker
/// commits). A refusal:
///
/// - records `handoff ... status=refused reason=<reason>[ files=<n>]` on
///   `events.log` (orchestrator-visible), and
/// - pushes a `directive` message onto the worker's durable message log so the
///   worker sees *why* in its pane and what to do (commit / add a commit),
///
/// both **deduped to once per distinct reason** via the refusal sidecar
/// ([`workspace_ready_refused_marker`]) so an idle worktree doesn't re-log and
/// re-nudge every tick. A passing check clears that sidecar, so a later refusal
/// surfaces afresh.
///
/// The check only runs for a workflow whose forward edge (`from_status ->
/// to_status`) actually touches git (`push_branch` / `open_pr` / `merge`): a
/// pure status-move workflow has nothing to push, so it is never blocked
/// (mirrors the task's "nothing to push" carve-out). Resolution failures
/// (unloadable branch, unresolvable base) and inconclusive git reads degrade to
/// "proceed" — this gate only ever adds a refusal on a positively-confirmed
/// condition, never wedges a handoff on a transport hiccup (the downstream push
/// gate still guards the remote tip).
#[allow(clippy::too_many_arguments)]
fn verify_handoff_or_refuse(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    workflow: &Workflow,
    task: &shelbi_core::Issue,
    from_status: &str,
    to_status: &str,
    task_id: &str,
) -> bool {
    use shelbi_core::TransitionAction;
    use crate::workspace::HandoffReadiness;

    let refused_marker =
        crate::workspace::workspace_ready_refused_marker(machine, workspace);

    // Nothing to push → nothing to verify. A workflow with no `transitions:`
    // block is the implicit flow, whose handoff pushes the branch (it opens no
    // PR and merges nothing), so it is git-bearing unless it says `produces:
    // result`. When transitions ARE declared, only a forward edge that pushes /
    // opens a PR / merges carries git work whose absence (empty branch) or
    // staleness (uncommitted) matters; a pure status-move edge legitimately has
    // nothing to push and is exempt (the task's "nothing to push" carve-out).
    let touches_git = workflow.uses_implicit_flow()
        || workflow
            .actions_for_transition(from_status, to_status)
            .iter()
            .any(|a| {
                matches!(
                    a,
                    TransitionAction::PushBranch
                        | TransitionAction::OpenPr
                        | TransitionAction::Merge
                )
            });
    if !touches_git {
        let _ = crate::workspace::clear_deferred_marker(host, &refused_marker);
        return true;
    }

    // Resolve branch + base exactly as the rebase/push steps do, so the check
    // compares against the same ref the work will merge into. An unresolvable
    // branch means there's nothing we could verify — proceed (don't wedge).
    let branch = match crate::branch::branch_name_for_task(
        project,
        Some(workflow),
        task,
    ) {
        Ok(b) => b,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip handoff verify: branch resolution failed");
            return true;
        }
    };
    let base_branch = workflow
        .resolve_git(&task.string_params())
        .ok()
        .flatten()
        .and_then(|g| g.base_branch)
        .unwrap_or_else(|| project.default_branch.clone());

    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let base_ref =
        crate::workspace::fetch_origin_base_ref(host, &worktree, &base_branch);
    let readiness = crate::workspace::verify_worktree_ready_for_handoff(
        host, &worktree, &branch, &base_ref,
    );

    let Some(reason) = readiness.refusal_reason() else {
        // Ready: clear any prior refusal so a future one logs/nudges afresh.
        let _ = crate::workspace::clear_deferred_marker(host, &refused_marker);
        return true;
    };

    // Refused. Dedupe the log line + worker nudge so an idle worktree doesn't
    // spam every tick; re-surface when the reason changes. Key the sidecar on
    // `<task>:<reason>` so a worktree reused by a *different* task never
    // false-suppresses that task's first refusal.
    let token = format!("{task_id}:{reason}");
    let already_logged = matches!(
        crate::workspace::read_deferred_marker(host, &refused_marker),
        Ok(Some(prev)) if prev == token
    );
    if !already_logged {
        let files = match readiness {
            HandoffReadiness::UncommittedChanges { files } => Some(files),
            _ => None,
        };
        if let Err(e) =
            shelbi_state::append_handoff_refused_event(task_id, &workspace.name, &branch, reason, files)
        {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_handoff_refused_event failed");
        }
        let body = handoff_refusal_message(&readiness, &branch, &base_branch);
        crate::workspace::push_worker_directive(host, &worktree, task_id, &body);
        if let Err(e) =
            crate::workspace::write_deferred_marker(host, &refused_marker, &token)
        {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "write refusal sidecar failed");
        }
    }
    tracing::warn!(
        workspace = %workspace.name,
        task = %task_id,
        branch = %branch,
        reason = %reason,
        "ready handoff refused: worktree not safe to hand off; leaving card in-progress with marker in place",
    );
    false
}

/// True when a ready handoff has no git work to do: the task's workflow says
/// `produces: result`, so it was never cut a branch, or it produces no branch
/// ([`Workflow::produces_no_branch`]) by inference and its branch is confirmed
/// to carry nothing over its base. Anything short of that answers `false`, which
/// keeps the normal rebase and push, so a workflow whose worker did commit still
/// publishes its work.
fn handoff_has_no_branch_work(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    workflow: &Workflow,
    task: &shelbi_core::Issue,
) -> bool {
    if !workflow.produces_no_branch() {
        return false;
    }
    // There is no branch to ask git about, and asking about a missing one reads
    // as "can't tell", which would push it and hold the handoff for good. A
    // commit on the detached checkout was already refused with the result
    // ([`crate::result_handoff::check_result_handoff`]).
    if crate::branch::workflow_has_no_branch(Some(workflow)) {
        return true;
    }
    let Ok(branch) = crate::branch::branch_name_for_task(project, Some(workflow), task) else {
        return false;
    };
    let base_branch = workflow
        .resolve_git(&task.string_params())
        .ok()
        .flatten()
        .and_then(|g| g.base_branch)
        .unwrap_or_else(|| project.default_branch.clone());
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let base_ref = crate::workspace::fetch_origin_base_ref(host, &worktree, &base_branch);
    crate::workspace::branch_has_no_commits_ahead(host, &worktree, &branch, &base_ref)
}

/// The in-pane message a worker gets when its ready handoff is refused — names
/// the reason and the concrete fix so it is actionable without reading
/// `events.log`.
fn handoff_refusal_message(
    readiness: &crate::workspace::HandoffReadiness,
    branch: &str,
    base_branch: &str,
) -> String {
    use crate::workspace::HandoffReadiness;
    match readiness {
        HandoffReadiness::UncommittedChanges { files } => format!(
            "Handoff refused: your worktree has {files} uncommitted change(s). \
             Commit your work on `{branch}` (the ready marker is still in place, \
             so the handoff proceeds automatically once you commit), then it will \
             advance to review on the next poll."
        ),
        HandoffReadiness::NoCommitsAhead => format!(
            "Handoff refused: branch `{branch}` has no commits ahead of `{base_branch}` \
             — handing off now would open an empty, no-op PR. Commit your work on \
             `{branch}` first; the ready marker is still in place, so the handoff \
             proceeds automatically once there's a commit to hand off."
        ),
        HandoffReadiness::Ready => String::new(),
    }
}

/// Resolve the workspace's branch for the in-progress task and rebase it onto
/// the workflow's resolved `git.base_branch` (the branch the work merges
/// into — e.g. `feature/{{feature}}` for a subtask flow), falling back to the
/// project's default branch when the workflow declares none. The base is
/// freshened from origin first (see
/// [`crate::workspace::fetch_origin_base_ref`]) so the ancestry
/// check compares against `origin/<base>` rather than a stale local ref that
/// would wrongly skip the rebase. Records one `rebase` line in `events.log`
/// naming the base branch and the outcome (ok / up-to-date / conflict /
/// skipped). Never blocks the calling handoff — failures here are advisory.
///
/// `branch` uses the same explicit/workflow/project/GitHub fallback resolver
/// as task dispatch when the task frontmatter doesn't pin one explicitly.
fn rebase_workspace_branch_before_handoff(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    task_id: &str,
) {
    let task_file = match load_issue(project, task_id) {
        Ok(tf) => tf,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip rebase: load_task failed");
            return;
        }
    };
    let workflow = match shelbi_state::load_task_workflow(&project.name, project, &task_file.task) {
        Ok(wf) => wf,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip rebase: load_task_workflow failed");
            return;
        }
    };
    let branch = match crate::branch::branch_name_for_task(
        project,
        Some(&workflow),
        &task_file.task,
    ) {
        Ok(branch) => branch,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip rebase: branch resolution failed");
            return;
        }
    };

    // Rebase onto the branch this work will merge into: the workflow's
    // resolved `git.base_branch` when declared (a subtask branch cut from
    // `feature/x` must not be rewritten onto main), else the project
    // default. An unresolvable placeholder skips the (advisory) rebase
    // rather than rebasing onto the wrong base.
    let base_branch = match workflow.resolve_git(&task_file.task.string_params()) {
        Ok(git) => git
            .and_then(|g| g.base_branch)
            .unwrap_or_else(|| project.default_branch.clone()),
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip rebase: workflow git block unresolvable");
            return;
        }
    };

    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    // Compare/rebase against origin's tip of the base, not the hub's local ref
    // (which can lag origin and wrongly report "already up-to-date"). Falls
    // back to the local base name for a repo with no origin.
    let rebase_ref =
        crate::workspace::fetch_origin_base_ref(host, &worktree, &base_branch);
    let outcome = crate::workspace::rebase_workspace_branch_onto_default(
        host,
        &worktree,
        &rebase_ref,
    );

    let status = outcome.status_token();
    let detail = outcome.detail();
    // While the handoff push is blocked (and already surfaced) for the branch's
    // current tip, every tick re-runs this rebase only to change nothing. Logging
    // each of those is the silent `rebase status=up-to-date` loop the block's one
    // event replaces; a rebase that moves the tip still logs (and gives the push
    // a fresh tip to report on).
    let tip_unchanged = !matches!(outcome, crate::workspace::RebaseOutcome::Rebased { .. });
    let quiet = tip_unchanged && push_block_surfaced_for_current_tip(host, machine, workspace, &branch);
    if !quiet {
        if let Err(e) =
            append_rebase_event(task_id, &workspace.name, &branch, &base_branch, status, &detail)
        {
            tracing::warn!(
                workspace = %workspace.name,
                task = %task_id,
                error = %e,
                "append_rebase_event failed",
            );
        }
    }
    match &outcome {
        crate::workspace::RebaseOutcome::Conflict { .. } => {
            tracing::warn!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                base = %base_branch,
                detail = %detail,
                "auto-rebase onto base branch conflicted; worktree returned to pre-rebase state",
            );
        }
        crate::workspace::RebaseOutcome::Skipped { .. } => {
            tracing::info!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                detail = %detail,
                "auto-rebase skipped",
            );
        }
        _ => {
            tracing::info!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                status = %status,
                detail = %detail,
                "auto-rebase outcome",
            );
        }
    }
}

/// True when the [`workspace_push_blocked_marker`] says the handoff push was
/// already surfaced as blocked for `branch`'s current local tip.
fn push_block_surfaced_for_current_tip(
    host: &shelbi_core::Host,
    machine: &shelbi_core::Machine,
    workspace: &shelbi_core::WorkspaceSpec,
    branch: &str,
) -> bool {
    let marker = crate::workspace::workspace_push_blocked_marker(machine, workspace);
    let Some(ledger) = crate::workspace::read_deferred_marker(host, &marker)
        .ok()
        .flatten()
        .and_then(|s| PushRetryLedger::parse(&s))
    else {
        return false;
    };
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let tip = crate::workspace::local_branch_tip(host, &worktree, branch).unwrap_or_default();
    PushRetryLedger::already_surfaced(Some(&ledger), &tip)
}

/// Max transient handoff-push failures for one local tip before the push is
/// declared terminally blocked and retries stop. The common case (a rebased
/// branch leasing against the freshly-read remote tip) lands on the first
/// attempt, so this only bounds a genuinely stuck push — a persistent network
/// outage, or a lease that keeps racing — instead of the unbounded ~every-10s
/// loop the incident showed (482 retries over ~75 minutes before a force
/// finally landed).
const MAX_HANDOFF_PUSH_ATTEMPTS: u32 = 5;

/// Parsed [`workspace_push_blocked_marker`] body: the handoff-push retry state
/// for the current local tip. Encoded as `<tip> <attempts> <retry|blocked>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PushRetryLedger {
    /// The local branch tip these counts apply to. A different tip (the worker
    /// committed a fix) resets the budget.
    tip: String,
    /// Transient failures seen so far for `tip`.
    attempts: u32,
    /// True once the push is terminally blocked for `tip` (a foreign-commit
    /// refusal, or the retry cap exceeded): the poller stops re-attempting.
    blocked: bool,
}

impl PushRetryLedger {
    fn parse(s: &str) -> Option<Self> {
        let mut it = s.split_whitespace();
        let tip = it.next()?.to_string();
        let attempts = it.next()?.parse().ok()?;
        let blocked = matches!(it.next(), Some("blocked"));
        Some(Self { tip, attempts, blocked })
    }

    fn encode(&self) -> String {
        format!(
            "{} {} {}",
            self.tip,
            self.attempts,
            if self.blocked { "blocked" } else { "retry" }
        )
    }

    /// True when a recorded ledger says the push was already surfaced as blocked
    /// for exactly `tip`. The poller still *re-attempts* the push on later ticks
    /// (so an out-of-band origin fix completes the handoff), but treats this as
    /// "quiet mode": it does not re-emit the `push status=blocked` event or
    /// re-nudge the worker. A different tip (the worker committed a fix) is not
    /// quiet — its fresh attempt reports normally.
    fn already_surfaced(prior: Option<&PushRetryLedger>, tip: &str) -> bool {
        matches!(prior, Some(p) if p.blocked && p.tip == tip)
    }
}

/// Parse a [`workspace_pushed_tip_marker`] body (one `<branch> <sha>` line per
/// branch), returning the sha recorded for `branch`. A workspace reused for a
/// later task on a different branch must not inherit another branch's pushed
/// tip (which would let a force-push over a tip that is not this branch's own
/// earlier push), so only a line naming `branch` counts; no such line — or a
/// malformed one — yields `None` and the push falls back to blocking a non-ff
/// remote (unless `events.log` vouches for it). A single-line body written
/// before the marker kept one line per branch parses the same way.
fn parse_pushed_tip(body: &str, branch: &str) -> Option<String> {
    body.lines().rev().find_map(|line| {
        let mut it = line.split_whitespace();
        let recorded_branch = it.next()?;
        let sha = it.next()?;
        (recorded_branch == branch).then(|| sha.to_string())
    })
}

/// Whether `remote`, the live tip of `origin/<branch>`, is a commit Shelbi put
/// there itself, so the handoff may force-with-lease over it. Asked in order of
/// cost, and only when the push is not a fast-forward:
///
/// 1. `recorded_tip`: the workspace's pushed-tip sidecar line for `branch`.
/// 2. `events.log`: the last successful `push` line for `branch`, hub-wide, so
///    it also knows a push made from another workspace. The handoff writes one,
///    and so does `zen pr-create` when it publishes the integration commit.
/// 3. The task's Zen flow record: a `Published` / `CiGreen` record means
///    `pr-create` pushed its `integration_sha`. This covers a commit published
///    before `pr-create` recorded its push, and a rotated-away log line.
///
/// Without (2) and (3) a bounce after `pr-create` blocked: the integration
/// commit (a squash of the reviewed head onto the base) is never an ancestor of
/// the worker's fix, and no record vouched for it.
fn handoff_remote_tip_pushed_by_shelbi(
    project: &Project,
    task_id: &str,
    branch: &str,
    recorded_tip: Option<&str>,
    remote: &str,
) -> bool {
    if recorded_tip == Some(remote) {
        return true;
    }
    // The log carries abbreviated shas (at least 7 hex digits).
    if shelbi_state::last_pushed_tip_from_events(branch)
        .ok()
        .flatten()
        .is_some_and(|short| remote.starts_with(&short))
    {
        return true;
    }
    crate::zen_flow::published_integration(project, task_id, remote)
}

/// What the poller should do with a failed handoff push. Pure decision over the
/// prior ledger, the current tip, and whether the push was *terminally* blocked
/// (a [`PushOutcome::Blocked`] foreign-commit refusal) vs a transient failure.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PushFailureAction {
    /// Keep retrying next tick; emit `push status=failed`. Carries the updated
    /// ledger to persist.
    Retry(PushRetryLedger),
    /// Stop retrying; emit `push status=blocked`, nudge the worker. `cap` is
    /// true when the block is from exhausting [`MAX_HANDOFF_PUSH_ATTEMPTS`]
    /// transient retries (vs an immediate foreign-commit refusal), so the event
    /// reason can say which. Carries the updated (blocked) ledger.
    Block { ledger: PushRetryLedger, cap: bool },
}

/// Pure retry policy: given the prior ledger (if any), the current local `tip`,
/// and whether the outcome was a terminal block, decide the next ledger + the
/// action. A terminal block stops immediately; a transient failure increments
/// the per-tip attempt count and blocks once it reaches
/// [`MAX_HANDOFF_PUSH_ATTEMPTS`]. A failure on a *different* tip than the ledger
/// records starts its count fresh.
fn decide_push_failure(
    prior: Option<&PushRetryLedger>,
    tip: &str,
    terminal_block: bool,
) -> PushFailureAction {
    let prior_attempts = prior.filter(|p| p.tip == tip).map(|p| p.attempts).unwrap_or(0);
    if terminal_block {
        return PushFailureAction::Block {
            ledger: PushRetryLedger {
                tip: tip.to_string(),
                attempts: prior_attempts,
                blocked: true,
            },
            cap: false,
        };
    }
    let attempts = prior_attempts.saturating_add(1);
    if attempts >= MAX_HANDOFF_PUSH_ATTEMPTS {
        PushFailureAction::Block {
            ledger: PushRetryLedger {
                tip: tip.to_string(),
                attempts,
                blocked: true,
            },
            cap: true,
        }
    } else {
        PushFailureAction::Retry(PushRetryLedger {
            tip: tip.to_string(),
            attempts,
            blocked: false,
        })
    }
}

/// The in-pane message a worker gets when its handoff push is terminally
/// blocked — names the branch and why, so it's actionable without reading
/// `events.log`. (Workers can't force-push themselves; this tells them exactly
/// what a human needs to untangle.)
fn push_blocked_message(branch: &str, cap: bool, reason: &str) -> String {
    if cap {
        format!(
            "Handoff push blocked: pushing `{branch}` to origin kept failing \
             ({reason}) and hit the retry cap, so Shelbi stopped retrying. The \
             ready marker is still in place. Check origin / the network; once \
             the cause is resolved, re-touch the branch (a new commit) to retry."
        )
    } else {
        format!(
            "Handoff push blocked: origin/`{branch}` carries commit(s) your local \
             branch does not contain ({reason}), so Shelbi refused to force-push \
             over them (it would clobber that work). A human needs to reconcile \
             origin/`{branch}` with your branch. The ready marker is still in \
             place; once the branch is a clean rebase of origin, the handoff \
             retries automatically."
        )
    }
}

/// Ask the orchestrator (through the same question store and `question=` event
/// a worker's `request-clarification` uses) to resolve a terminally blocked
/// handoff push. Best-effort: a failure only loses the question, never the
/// `push status=blocked` event already on `events.log`.
fn raise_push_blocked_question(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: &str,
    branch: &str,
    tip: &str,
    reason: &str,
) {
    let short = tip.get(..7).unwrap_or(tip);
    let text = format!(
        "Shelbi can't hand off `{task_id}`: pushing `{branch}` (local tip {short}) to origin \
         is blocked ({reason}). Shelbi has no record of pushing origin's current tip, so it \
         won't force over it. Reconcile origin/{branch} with the workspace branch (force-push \
         the local tip if origin's commit is safe to drop, or merge it into the branch); the \
         ready marker is still in place and the handoff completes on the next poll once origin \
         is the local tip or an ancestor of it."
    );
    let stored = shelbi_state::questions::record_question(shelbi_state::questions::NewQuestion {
        project: Some(&project.name),
        task: task_id,
        id: "push-blocked",
        workspace: Some(&workspace.name),
        text: &text,
        context: Some(reason),
    });
    let (id, file) = match &stored {
        Ok(q) => (q.meta.id.as_str(), Some(q.path.as_path())),
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "could not store push-blocked question");
            ("push-blocked", None)
        }
    };
    if let Err(e) = shelbi_state::append_clarification_event(Some(&project.name), id, task_id, &text, file) {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_clarification_event failed");
    }
}

/// Push the workspace's local branch tip to `origin` before the handoff's
/// column move, so review / the PR see the exact reconciled commit rather than
/// a stale pre-rework remote tip.
///
/// Returns `true` when the handoff may proceed — the remote now carries the
/// local tip (`up-to-date`, `pushed`, `force-pushed`) or the repo has no origin
/// to strand it on (`no-remote`). Returns `false` when the push did not hand off
/// the local tip, in which case the caller must NOT advance the task:
///
/// - A **transient** failure (rejected, lease race, network) leaves the ready
///   marker in place and retries next tick, but only up to
///   [`MAX_HANDOFF_PUSH_ATTEMPTS`] times for the same local tip — then it is
///   declared blocked rather than looped forever (the incident this fixes).
/// - A **terminal block** (origin carries a tip Shelbi did not push — foreign
///   work a force would clobber — or the retry cap was hit) emits
///   `push status=blocked` and nudges the worker — exactly **once** per tip.
///   Subsequent ticks still re-attempt the push (cheap: an `ls-remote` + a local
///   provenance check, no actual push while it stays blocked) but stay quiet (no
///   re-emit, no re-nudge). That self-heals the handoff: if a human reconciles
///   `origin/<branch>` out of band so it now equals the local tip, the next
///   tick's re-attempt hands off and the task advances — the incident where an
///   out-of-band fix never completed. The retry/block state is tracked in the
///   per-workspace [`workspace_push_blocked_marker`] sidecar; the last tip Shelbi
///   pushed (the force-provenance) in the [`workspace_pushed_tip_marker`] one.
///
/// Every outcome is written to `events.log` so a blocked handoff is traceable.
///
/// Resolution mirrors [`rebase_workspace_branch_before_handoff`]; a resolution
/// failure (unloadable task/workflow/branch) is treated as non-blocking — there
/// is no branch we could push, so blocking would only wedge the handoff.
fn push_workspace_branch_before_handoff(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    task_id: &str,
) -> bool {
    let task_file = match load_issue(project, task_id) {
        Ok(tf) => tf,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip push: load_task failed");
            return true;
        }
    };
    // Fall back to the default workflow when the task's own can't be loaded —
    // the same tolerance the enclosing handoff path applies. Bailing here would
    // silently skip the push and re-strand the local tip (the very bug this
    // guards against), so branch resolution, not workflow loading, is the only
    // thing that can legitimately skip the push.
    let workflow = shelbi_state::load_task_workflow(&project.name, project, &task_file.task)
        .unwrap_or_else(|_| default_workflow());
    let branch = match crate::branch::branch_name_for_task(
        project,
        Some(&workflow),
        &task_file.task,
    ) {
        Ok(branch) => branch,
        Err(e) => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "skip push: branch resolution failed");
            return true;
        }
    };

    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let marker = crate::workspace::workspace_push_blocked_marker(machine, workspace);
    let pushed_tip_marker = crate::workspace::workspace_pushed_tip_marker(machine, workspace);

    // Key the retry ledger on the exact local tip we're about to push, so a
    // worker that commits a fix gets a fresh retry budget (its new tip won't
    // match a prior tip's give-up verdict). Unreadable tip → empty key: the cap
    // still bounds the loop, we just can't detect a tip change.
    let tip = crate::workspace::local_branch_tip(host, &worktree, &branch)
        .unwrap_or_default();
    let prior = crate::workspace::read_deferred_marker(host, &marker)
        .ok()
        .flatten()
        .and_then(|s| PushRetryLedger::parse(&s));

    // Provenance: the last commit Shelbi itself pushed for this branch (if any).
    // It is what makes a non-fast-forward force safe — we may overwrite a remote
    // tip only when it is that recorded commit, now reworked by the worker. The
    // workspace's own sidecar answers first; `events.log` (hub-wide, so it also
    // knows a push made from a different workspace) answers when the sidecar
    // has no matching line. The log is only read when a force is needed.
    let pushed_tip_body = crate::workspace::read_deferred_marker(host, &pushed_tip_marker)
        .ok()
        .flatten();
    let recorded_tip = pushed_tip_body
        .as_deref()
        .and_then(|body| parse_pushed_tip(body, &branch));
    let pushed_by_shelbi = |remote: &str| {
        handoff_remote_tip_pushed_by_shelbi(project, task_id, &branch, recorded_tip.as_deref(), remote)
    };

    // Whether this exact tip was already surfaced as blocked on a prior tick.
    // We still re-attempt the push below (so an out-of-band origin fix completes
    // the handoff), but if it fails/blocks again we stay quiet — no re-emit, no
    // re-nudge — so a genuinely-stuck block is one event, not a tight loop.
    let already_surfaced = PushRetryLedger::already_surfaced(prior.as_ref(), &tip);

    let outcome = crate::workspace::push_workspace_branch_to_origin(
        host,
        &worktree,
        &branch,
        &pushed_by_shelbi,
    );

    let status = outcome.status_token();
    let detail = outcome.detail();

    if outcome.handed_off_local_tip() {
        // Success (or no-remote): the local tip is on origin. This is also how a
        // previously-blocked tip self-heals — if origin was reconciled out of
        // band so it now equals the local tip, the re-attempt lands here and the
        // handoff completes. Clear any retry ledger so a future failure starts
        // fresh.
        let _ = crate::workspace::clear_deferred_marker(host, &marker);
        // Record what we just put on origin as Shelbi's pushed tip, so a later
        // rework of this exact commit (the bounce-and-rework case) is recognised
        // as our own push and force-pushes rather than blocking. Every
        // handed-off outcome that carries a concrete sha means origin now holds
        // that sha (`Pushed` pushed it; `UpToDate` already matched it);
        // `NoRemote` has nothing to record.
        if let Some(sha) = outcome.handed_off_sha() {
            let _ = crate::workspace::write_deferred_marker(
                host,
                &pushed_tip_marker,
                &upsert_pushed_tip(pushed_tip_body.as_deref(), &branch, sha),
            );
        }
        if let Err(e) = append_push_event(task_id, &workspace.name, &branch, status, &detail) {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_push_event failed");
        }
        tracing::info!(
            workspace = %workspace.name,
            task = %task_id,
            branch = %branch,
            status = %status,
            detail = %detail,
            "handoff push outcome",
        );
        return true;
    }

    // Still not handed off, and this tip was already surfaced as blocked: don't
    // re-emit or re-nudge (the one-event guarantee). Keep the ledger as-is and
    // leave the card in-progress with the ready marker — a later tick re-attempts
    // (self-healing on an out-of-band fix), and a new commit resets the ledger.
    if already_surfaced {
        tracing::debug!(
            workspace = %workspace.name,
            task = %task_id,
            branch = %branch,
            detail = %detail,
            "handoff push still blocked for the current tip; re-attempted quietly (surfaced earlier)",
        );
        return false;
    }

    // Failed or Blocked, first time for this tip. Drive the retry ledger: a
    // transient failure retries (capped), a terminal block (foreign content)
    // stops immediately and surfaces once.
    let action = decide_push_failure(prior.as_ref(), &tip, outcome.is_blocked());
    match action {
        PushFailureAction::Retry(ledger) => {
            let _ = crate::workspace::write_deferred_marker(
                host,
                &marker,
                &ledger.encode(),
            );
            if let Err(e) = append_push_event(task_id, &workspace.name, &branch, "failed", &detail) {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_push_event failed");
            }
            tracing::warn!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                attempts = ledger.attempts,
                detail = %detail,
                "handoff push failed; will retry next tick (capped)",
            );
        }
        PushFailureAction::Block { ledger, cap } => {
            let _ = crate::workspace::write_deferred_marker(
                host,
                &marker,
                &ledger.encode(),
            );
            let reason = if cap {
                format!("retry-cap-exceeded:{detail}")
            } else {
                detail.clone()
            };
            if let Err(e) =
                append_push_event(task_id, &workspace.name, &branch, "blocked", &reason)
            {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_push_event failed");
            }
            let body = push_blocked_message(&branch, cap, &reason);
            crate::workspace::push_worker_directive(host, &worktree, task_id, &body);
            // The worker can't untangle origin itself, so put the block in
            // front of the orchestrator as a question too. Same once-per-tip
            // guarantee as the event above.
            raise_push_blocked_question(project, workspace, task_id, &branch, &tip, &reason);
            tracing::warn!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                cap = cap,
                reason = %reason,
                "handoff push blocked; stopping retries and surfacing for a human",
            );
        }
    }
    false
}

/// Put the assigned workspace's branch on origin for a move to review made by
/// hand (`shelbi issue move`, a card dragged across a board), the way
/// [`push_workspace_branch_before_handoff`] does for a ready marker. It pushes
/// what is there and doesn't rebase first: the mover asked for a move, not for
/// the branch to change.
///
/// `Err` says why the commits in the workspace couldn't be published. With no
/// worktree, no such branch in it, or no branch work, there is nothing to
/// publish. Uncommitted changes don't stop it; the move that follows leaves
/// such a worktree attached.
pub(crate) fn publish_branch_for_hand_move(
    project: &Project,
    workflow: &Workflow,
    task: &shelbi_core::Issue,
) -> std::result::Result<(), String> {
    use crate::workspace::PushOutcome;
    let Some(workspace) = task.assigned_to.as_deref().and_then(|name| project.workspace(name)) else {
        return Ok(());
    };
    let Some(machine) = project.machine(&workspace.machine) else {
        return Ok(());
    };
    // With No Git the changes are already in the folder: only list them, for
    // the review, as a ready handoff does.
    if project.no_git() {
        crate::folder::record_listing(project, workspace, machine, &task.id, shelbi_state::folder_listing::Moment::Handoff);
        return Ok(());
    }
    let host = &machine.host();
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    let branch = crate::branch::branch_name_for_task(project, Some(workflow), task)
        .map_err(|e| format!("couldn't tell which branch it is on: {e}"))?;

    // A machine that can't be reached must not read as one with no worktree.
    let there = |argv: &[&str]| -> std::result::Result<Option<String>, String> {
        let why = match shelbi_ssh::run_with_deadline(host, argv, HAND_MOVE_PROBE_DEADLINE) {
            Ok(o) if o.status.success() => {
                return Ok(Some(String::from_utf8_lossy(&o.stdout).trim().to_string()))
            }
            Ok(o) if host.is_local() || o.status.code() == Some(1) => return Ok(None),
            Ok(o) => {
                let stderr = String::from_utf8_lossy(&o.stderr);
                shelbi_ssh::failure::last_line(&stderr).unwrap_or_else(|| o.status.to_string())
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                format!("no answer in {}s", HAND_MOVE_PROBE_DEADLINE.as_secs())
            }
            Err(e) => e.to_string(),
        };
        let (workspace, machine) = (&workspace.name, &machine.name);
        Err(format!("couldn't check {workspace} on {machine} for commits that aren't pushed ({why})"))
    };
    let wt = worktree.to_string_lossy();
    if there(&["test", "-e", &format!("{wt}/.git")])?.is_none() {
        return Ok(());
    }
    let head = format!("refs/heads/{branch}^{{commit}}");
    let Some(tip) = there(&["git", "-C", &wt, "rev-parse", "--verify", "--quiet", &head])? else {
        return Ok(());
    };
    if handoff_has_no_branch_work(project, workspace, machine, host, workflow, task) {
        return Ok(());
    }

    let pushed_tip_marker = crate::workspace::workspace_pushed_tip_marker(machine, workspace);
    let recorded_tip = crate::workspace::read_deferred_marker(host, &pushed_tip_marker)
        .ok()
        .flatten()
        .and_then(|body| parse_pushed_tip(&body, &branch));
    // Origin has the commit Zen made from this very tip: it is published, and
    // pushing would replace that commit.
    let published = std::cell::Cell::new(false);
    let outcome = crate::workspace::push_workspace_branch_to_origin(host, &worktree, &branch, &|remote| {
        published.set(crate::zen_flow::published_for_head(project, &task.id, &tip, remote));
        !published.get()
            && handoff_remote_tip_pushed_by_shelbi(project, &task.id, &branch, recorded_tip.as_deref(), remote)
    });
    if published.get() {
        return Ok(());
    }
    let (status, detail) = (outcome.status_token(), outcome.detail());
    if let Err(e) = append_push_event(&task.id, &workspace.name, &branch, status, &detail) {
        tracing::warn!(workspace = %workspace.name, task = %task.id, error = %e, "append_push_event failed");
    }
    let why = match &outcome {
        PushOutcome::Blocked { .. } => {
            "origin has commits on that branch that Shelbi didn't push, and pushing would replace them".to_string()
        }
        PushOutcome::Failed { reason } => reason.clone(),
        PushOutcome::UpToDate { .. } | PushOutcome::Pushed { .. } | PushOutcome::NoRemote => {
            let blocked = crate::workspace::workspace_push_blocked_marker(machine, workspace);
            let _ = crate::workspace::clear_deferred_marker(host, &blocked);
            if let Some(sha) = outcome.handed_off_sha() {
                let _ = crate::workspace::record_pushed_tip(host, &worktree, &branch, sha);
            }
            return Ok(());
        }
    };
    Err(format!("couldn't push `{branch}` from {} on {}: {why}", workspace.name, machine.name))
}

/// How long a move made by hand waits for the workspace's machine to say
/// whether there is anything to push.
const HAND_MOVE_PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// Detach the finishing worker's worktree from its task branch after a ready
/// handoff, on the workspace's own host (SSH for a remote machine, local for
/// the hub — resolved through the same `host`/`workspace_worktree` path the
/// rebase step uses). Frees the branch so the review checkout and the later
/// merge / `delete_branch` don't hit `already checked out at <worktree>`.
///
/// Best-effort and non-blocking by contract: the handoff (task already promoted
/// to its handoff status) is the source of truth, so every outcome — success,
/// missing worktree, or a real git failure — is only recorded to `events.log`,
/// never propagated. A failure emits an explicit `reason=worktree-detach-failed`
/// line so a downstream `already checked out` merge error is traceable to a
/// still-held branch rather than looking silent.
fn detach_workspace_worktree_after_handoff(
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    task_id: &str,
) {
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    match crate::workspace::detach_workspace_worktree(host, &worktree) {
        crate::workspace::DetachOutcome::Detached { from_branch } => {
            let branch = from_branch.as_deref().unwrap_or("(already-detached)");
            if let Err(e) = append_worktree_detach_event(task_id, &workspace.name, branch, true, "")
            {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_worktree_detach_event failed");
            }
            tracing::info!(
                workspace = %workspace.name,
                task = %task_id,
                branch = %branch,
                "detached worker worktree from task branch; branch free for review checkout / merge",
            );
        }
        crate::workspace::DetachOutcome::NoWorktree => {
            // No worktree to release (never created or already torn down) — the
            // branch isn't held, so there's nothing to trace. Debug-only.
            tracing::debug!(workspace = %workspace.name, task = %task_id, "no worktree to detach on handoff");
        }
        crate::workspace::DetachOutcome::Skipped { reason } => {
            // The ready-marker path calls the *unconditional*
            // `detach_workspace_worktree`, which never skips — this arm exists
            // only so the enum match stays exhaustive (and honest if this path
            // is ever rerouted through the guarded variant).
            if let Err(e) =
                append_worktree_detach_skipped_event(task_id, &workspace.name, "?", &reason)
            {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_worktree_detach_skipped_event failed");
            }
            tracing::debug!(workspace = %workspace.name, task = %task_id, reason = %reason, "worktree detach skipped on handoff");
        }
        crate::workspace::DetachOutcome::Failed { reason } => {
            if let Err(e) =
                append_worktree_detach_event(task_id, &workspace.name, "?", false, &reason)
            {
                tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_worktree_detach_event failed");
            }
            tracing::warn!(
                workspace = %workspace.name,
                task = %task_id,
                reason = %reason,
                "worktree detach on handoff failed; task branch may still be held by the worktree — a later merge / delete may report `already checked out`",
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PriorState {
    state: WorkspaceState,
    last_transition: Option<DateTime<Utc>>,
}

#[derive(Debug)]
struct PollOutcome {
    transitioned: bool,
    prev_state: Option<WorkspaceState>,
    status: WorkspaceStatus,
}

/// Live working/awaiting state for a Claude pane, read from pane *content*
/// rather than the `shelbi:<state>` title marker.
///
/// Claude overwrites its own `shelbi:working` title with a live activity
/// summary within tens of milliseconds of the `UserPromptSubmit` hook writing
/// it, whereas the `shelbi:idle` a `Stop` hook leaves at the prompt is never
/// clobbered. Deriving state from the title alone therefore latches
/// AwaitingInput: the resume edge's brief `shelbi:working` marker is usually
/// gone by the next poll, so the `?` badge sticks until the next turn ends.
/// The busy footer and ready input box are drawn by Claude itself and are not
/// clobbered, so they track the true working<->awaiting edge every poll.
///
/// Returns `None` when neither signal is present (startup, a modal, a
/// mid-repaint capture) so the caller falls back to the title marker. Busy is
/// checked first, via [`ready::is_claude_working`]: current Claude builds draw
/// the input box footer *even mid-turn* and drop the `esc to interrupt` hint
/// from their compact spinner (`✻ Crunching… (1m · ↓ 39k tokens)`), so the
/// live spinner row — not the footer alone — is what proves a turn is running.
///
/// A turn that ended with background work still in flight (a backgrounded
/// shell, a monitor, a subagent: [`ready::has_background_tasks`]) is
/// `Waiting`, even though Claude draws the ready input box. Claude Code resumes
/// the agent when that work finishes, so nobody needs to answer it: reading it
/// as `AwaitingInput` posted a false "finished a turn and needs input"
/// notification and logged a `working -> awaiting_input` workspace-free edge
/// for a worker that was waiting on its own `cargo test`. `Waiting` is busy for
/// all of that (no notification, no free signal) but shows the user the agent
/// isn't running a turn. When the work exits and the agent resumes, the
/// spinner row reads `Working`; only a turn that ends with nothing in flight
/// goes idle.
/// What a workspace's agent is doing right now, read off its pane: the review
/// bump's "is it mid-turn?" ([`crate::review_bump`]).
///
/// A serving review slot can't answer this from its `status.yaml`: the poller
/// records `Serving` for it whether its agent is mid-turn or not. So this
/// reads the pane the way [`poll_one`] does: Claude's own busy footer / ready
/// input box first, a runner's own state report, then the `shelbi:` title
/// marker, with a turn end folded through the job wake (a turn that ended on a
/// running job it started is still busy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTurn {
    /// The turn ended and nothing will wake it without the user.
    Idle,
    /// Mid-turn, parked on a job or background work, blocked on a dialog, or
    /// not readable this time (never swapped on a guess).
    Busy,
    /// No live session: nothing to interrupt.
    Gone,
}

impl AgentTurn {
    /// Nothing mid-turn would be torn down.
    pub fn can_swap(self) -> bool {
        matches!(self, AgentTurn::Idle | AgentTurn::Gone)
    }
}

/// Sample `workspace`'s agent once: see [`AgentTurn`]. `task` is the issue the
/// slot serves (what a job it started is keyed by).
pub fn sample_agent_turn(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task: Option<&str>,
) -> AgentTurn {
    let Some(machine) = project.machine(&workspace.machine) else {
        return AgentTurn::Busy;
    };
    let host = machine.host();
    let Ok(addr) = crate::workspace::workspace_target(project, workspace) else {
        return AgentTurn::Busy;
    };
    match crate::workspace::workspace_pane_liveness(&host, &addr) {
        Liveness::Alive => {}
        Liveness::Dead => return AgentTurn::Gone,
        Liveness::Unreachable { .. } => return AgentTurn::Busy,
    }
    let runner_is_claude = project
        .default_runner_spec()
        .is_some_and(|runner| shelbi_agent::RunnerAdapter::for_spec(runner).is_claude());
    let live = runner_is_claude
        .then(|| backend().snapshot(&host, &addr).ok())
        .flatten()
        .and_then(|screen| live_workspace_state(&screen));
    let reported = || {
        shelbi_state::read_runner_state(&project.name, &workspace.name)
            .filter(|report| report.is_for_task(task))
            .map(|report| report.state.workspace_state())
    };
    let titled = || {
        backend()
            .title(&host, &addr)
            .ok()
            .and_then(|title| parse_pane_title_marker(&title))
            .map(|marker| marker.workspace_state())
    };
    let Some(state) = live.or_else(reported).or_else(titled) else {
        return AgentTurn::Busy;
    };
    agent_turn_of(state, || {
        shelbi_state::read_turn_end_wake(&project.name, &workspace.name, task, Utc::now())
    })
}

/// Fold one observed state into an [`AgentTurn`]: only a turn end with nothing
/// to wake it (or an open question: that needs the user) is idle.
fn agent_turn_of(state: WorkspaceState, wake: impl FnOnce() -> shelbi_state::TurnEndWake) -> AgentTurn {
    let state = if state.is_turn_end() { state.with_turn_end_wake(wake()) } else { state };
    match state {
        WorkspaceState::AwaitingInput => AgentTurn::Idle,
        _ => AgentTurn::Busy,
    }
}

fn live_workspace_state(screen: &str) -> Option<WorkspaceState> {
    if crate::ready::is_claude_working(screen) {
        Some(WorkspaceState::Working)
    } else if crate::ready::has_background_tasks(screen) {
        Some(WorkspaceState::Waiting)
    } else if crate::ready::is_input_ready(screen) {
        Some(WorkspaceState::AwaitingInput)
    } else {
        None
    }
}

/// Pure transition decision: given the previous state (if any) and a
/// fresh observation, build the [`WorkspaceStatus`] to persist and decide
/// whether the change deserves an `events.log` line.
fn decide(
    workspace: &str,
    current_task: Option<String>,
    prior: Option<PriorState>,
    new_state: WorkspaceState,
    now: DateTime<Utc>,
) -> PollOutcome {
    let prev_state = prior.map(|p| p.state);
    let transitioned = match prev_state {
        Some(p) => p != new_state,
        None => true,
    };
    // Preserve the existing transition timestamp across same-state
    // polls — only `last_seen` should move when nothing changed.
    let last_transition = if transitioned {
        now
    } else {
        prior.and_then(|p| p.last_transition).unwrap_or(now)
    };
    PollOutcome {
        transitioned,
        prev_state,
        status: WorkspaceStatus {
            workspace: workspace.to_string(),
            current_task,
            state: new_state,
            last_transition,
            last_seen: now,
            agent_session: None,
            pause: None,
        },
    }
}

/// Consecutive polls a `Working -> AwaitingInput` observation must persist
/// before the poller commits that idle edge.
///
/// Current Claude builds draw the input-box footer *even mid-turn* (see
/// [`live_workspace_state`]), so [`ready::is_input_ready`] is true throughout a
/// live turn and the live spinner row is the *sole* thing keeping a busy pane
/// out of `AwaitingInput`. That spinner row is a conjunction evaluated against a
/// single instantaneous capture, so any one mis-sampled tick — a mid-repaint
/// frame, a frame where the row isn't drawn yet — makes it false while the
/// footer stays true, and the classifier reports `AwaitingInput` for exactly one
/// poll. With `decide` emitting on any change, that one bad sample becomes a
/// spurious `working -> awaiting_input` edge (a workspace-free signal the
/// orchestrator can act on by dispatching a second task onto a mid-turn pane).
///
/// A dwell of `2` means the idle observation must hold for two consecutive polls
/// before it commits: a single-frame miss is absorbed (the pane is held at
/// `Working` for that one tick), while a genuine turn-end still lands the
/// `awaiting_input` edge on the very next poll — one interval later at most.
const IDLE_DEBOUNCE_MIN_STREAK: u32 = 2;

/// Debounce the false-idle `Working -> AwaitingInput` edge against a single
/// mis-sampled poll tick.
///
/// Only that one direction is held. Every other observation commits immediately
/// and resets the streak: a spinner row that keeps the pane `Working`, a
/// `Blocked` modal, `Paused`, a real turn-end reached from a non-`Working` prior,
/// or the first sighting (`prior` is `None`). A genuine dialog / permission
/// prompt is classified `Blocked` upstream (via `maybe_emit_dialog_event`), not
/// `AwaitingInput`, so it is never delayed by this dwell.
///
/// Returns the state to commit this tick and the updated consecutive-idle
/// streak. The streak lives per workspace thread alongside `last_known`, so a
/// held `Working` on this tick feeds the next tick a `Working` prior and lets the
/// count advance until either the idle observation persists to
/// [`IDLE_DEBOUNCE_MIN_STREAK`] (commit `AwaitingInput`) or a busy frame returns
/// (reset).
///
/// The same dwell covers the turn-end edges [`WorkspaceState::Waiting`] adds:
/// `Working -> Waiting` (the same mis-sampled frame, folded to Waiting because
/// a job is running) and `Waiting -> AwaitingInput` (one frame where the
/// background-work footer didn't read).
fn debounce_idle_edge(
    prior: Option<WorkspaceState>,
    observed: WorkspaceState,
    idle_streak: u32,
) -> (WorkspaceState, u32) {
    let held = match (prior, observed) {
        (
            Some(WorkspaceState::Working),
            WorkspaceState::AwaitingInput | WorkspaceState::Waiting,
        ) => WorkspaceState::Working,
        (Some(WorkspaceState::Waiting), WorkspaceState::AwaitingInput) => WorkspaceState::Waiting,
        _ => return (observed, 0),
    };
    let streak = idle_streak + 1;
    if streak >= IDLE_DEBOUNCE_MIN_STREAK {
        (observed, 0)
    } else {
        // One frame dropped the spinner row: hold the prior state and wait for
        // the observation to repeat before trusting it.
        (held, streak)
    }
}

/// Fold an idle-at-prompt reading on a confirmed-serving review slot back to
/// [`WorkspaceState::Serving`].
///
/// A `review`-tagged slot the poller already confirmed serving (its
/// `.shelbi/shelbi-review-loaded` marker names its task — see
/// [`ensure_review_marker_and_serving_state`]) sits idle at its ready prompt
/// between the human's questions. Claude's ready input box — and the
/// suggested-prompt ghost text it draws under the ready summary (`❯ open it in
/// the browser`) — matches [`ready::is_input_ready`], so [`live_workspace_state`]
/// reports `AwaitingInput`. For a serving review slot that idle-at-prompt *is*
/// the serving state, not a workspace-free await.
///
/// The short-circuit in [`handle_review_slot`] records `Serving` directly on any
/// tick its `ready:` probe passes, so this fold only matters on a tick where the
/// slot fell through to the generic pane observer because the probe *couldn't be
/// re-confirmed this cycle* — a board blip ([`AssignedReviewTask::Unknown`]) or a
/// probe transport hiccup under hub load (`None`). Without the fold those ticks
/// flapped `serving -> awaiting_input` and bounced back to `serving` ~30s later,
/// re-emitting `review-ready` on every bounce. Folding keeps the committed state
/// at `Serving`, so [`decide`] sees no transition and neither the spurious edge
/// nor the repeated signal fires.
///
/// Only the bare idle reading folds: a blocking dialog is classified `Blocked`
/// upstream (via `maybe_emit_dialog_event`) and an active turn is `Working`, so
/// genuine awaiting-input on a review slot (a permission prompt, a live turn) is
/// untouched and still surfaces.
fn fold_review_serving(observed: WorkspaceState, confirmed_serving_review: bool) -> WorkspaceState {
    if confirmed_serving_review && observed.is_turn_end() {
        WorkspaceState::Serving
    } else {
        observed
    }
}

/// The task a `review`-tagged slot is confirmed serving: the one its review-loaded
/// marker names ([`ensure_review_marker_and_serving_state`] writes it), provided
/// that's the task on the slot now. A marker naming anything else is the last
/// task's leftover: counting it would fold the new task's idle reading to
/// `Serving`, so its real serving edge later would be no transition and its
/// `review-ready` would never fire.
fn review_slot_serving_task(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
) -> Option<String> {
    if !project.effective_tags(workspace).contains("review") {
        return None;
    }
    let marker =
        crate::workspace::workspace_review_loaded_marker(machine, workspace);
    let marked = crate::workspace::read_review_loaded_marker(host, &marker).ok().flatten()?;
    (slot_current_review_task(project, &workspace.name).as_deref() == Some(marked.as_str()))
        .then_some(marked)
}

/// The review task on `workspace_name` as best this tick can tell, for holding a
/// state rather than for anything destructive (that's
/// [`assigned_review_task_for`]). The fold exists for the ticks a board can't be
/// read warm, so this can't go blind on them: a stale board is served as is, with
/// ownership from the overlay, and with no board at all (a cold index) the slot's
/// last committed serving task stands.
fn slot_current_review_task(project: &Project, workspace_name: &str) -> Option<String> {
    match shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker) {
        Ok(shelbi_state::BoardState::Warm(board) | shelbi_state::BoardState::Stale(board)) => {
            review_task_on_board(project, board, workspace_name)
        }
        Ok(shelbi_state::BoardState::Cold) | Err(_) => load_workspace_status(&project.name, workspace_name)
            .ok()
            .flatten()
            .filter(|status| status.state == WorkspaceState::Serving)
            .and_then(|status| status.current_task),
    }
}

/// Auto-restart supervision for one workspace's agent pane, run every poll
/// tick off the same `alive` read the poll loop already took.
///
/// Local panes only: a remote workspace has no lifecycle wrapper to drop the
/// no-restart marker, so we couldn't tell a crash from a clean exit there and
/// would risk relaunching a pane the user deliberately closed. When the pane
/// is dead we gather the two discriminators the pure state machine needs —
/// was the shutdown deliberate (a fresh no-restart marker), and is there
/// still an active task to keep it up for — then act on its verdict:
/// relaunch + re-dispatch the same task (the card never leaves its active
/// status), emit a `supervision=gave-up reason=crash-loop` line when the
/// crash-loop cap trips, or do nothing.
/// Reap any "alive but not listening" zombie session sharing this slot's name
/// with a newer live sibling, logging one supervision line per reaped session —
/// `supervision=reap-wedged` for one that accepts connections but never answers,
/// `supervision=reap-zombie` for one whose socket refuses connects. Local panes
/// only (a remote machine reaps its own). Runs every tick but is a no-op unless a
/// real duplicate is present (`rt-re-entering-a-review-fails-to-attach`,
/// `rt-review-session-wedges-after-repeated-attaches`).
/// How often the project-wide supervisor tick prunes dead session directories.
/// Slow — the pile-up is gradual (one dir per relaunch) and the scan touches the
/// filesystem, so there is no need to run it on the 5s tick.
const SESSION_PRUNE_CADENCE: Duration = Duration::from_secs(60);

/// How many *dead* session directories to keep per logical name when pruning, so
/// a just-relaunched session's immediate predecessor stays around for a
/// `final.txt` / crash-record read while older duplicates are reclaimed. Two
/// covers the common "current exited + one before it" without letting the
/// directory grow without bound.
const KEEP_DEAD_SESSION_DIRS_PER_NAME: usize = 2;

/// Prune dead session directories under the global sessions root, keeping the
/// most recent [`KEEP_DEAD_SESSION_DIRS_PER_NAME`] per name. Best-effort: a
/// missing root (no session ever started, or a backend with no session dirs)
/// reaps nothing, and any removal error is swallowed by the client helper.
fn prune_dead_session_dirs() {
    let Ok(root) = shelbi_state::sessions_dir() else {
        return;
    };
    match shelbi_client::reap_dead_keeping_recent(&root, KEEP_DEAD_SESSION_DIRS_PER_NAME) {
        Ok(reaped) if !reaped.is_empty() => {
            tracing::debug!(count = reaped.len(), "pruned dead session directories");
        }
        Ok(_) => {}
        Err(e) => tracing::debug!(error = %e, "pruning dead session directories failed"),
    }
}

fn maybe_reap_zombie_sessions(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    addr: &crate::session_backend::SessionTarget,
    wedged_streak: &mut HashMap<String, u32>,
) {
    if !matches!(host, shelbi_core::Host::Local) {
        return;
    }
    for (short_id, action) in backend().reap_zombie_duplicates(host, addr, wedged_streak) {
        if let Err(e) = shelbi_state::append_supervision_event(
            &project.name,
            Some(&workspace.name),
            action,
            &short_id,
        ) {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_supervision_event failed");
        }
        tracing::info!(
            workspace = %workspace.name,
            session = %short_id,
            action,
            "reaped an alive-but-not-listening zombie session beside its live replacement",
        );
    }
}

fn maybe_supervise_workspace(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    addr: &crate::session_backend::SessionTarget,
    alive: bool,
    state: &mut SupervisionState,
) {
    if !matches!(host, shelbi_core::Host::Local) {
        return;
    }

    // How the slot's session ended, read from its own directory. `Exiting` means
    // the record isn't written yet, so the verdict waits for the next tick.
    let death = if alive {
        SlotDeath::Crash
    } else {
        backend().slot_death(host, addr)
    };
    if !alive && death == SlotDeath::Exiting {
        return;
    }

    // A TUI reopen of a dead worker pane drops a relaunch marker. A live pane
    // needs no reopen, but its marker is spent here too: left in place it could
    // outlive the view that wrote it and override a later deliberate stop.
    let reopened = shelbi_state::supervision_relaunch::consume_supervision_relaunch(
        &project.name,
        &shelbi_state::supervision_relaunch::workspace_supervise_relaunch_key(&workspace.name),
    )
    .unwrap_or(false);

    let task_id = if alive {
        None
    } else {
        current_task_for(project, &workspace.name)
    };

    if !alive && reopened {
        // Re-arm the budget. A crash then restarts on this tick's decision below.
        state.request_relaunch();
        if death.deliberate() {
            // The user asked for a pane back that went down on purpose. There is
            // no crash to recover from, so bring it back with its conversation
            // and count nothing against the budget.
            let why = resume_reason(death, None, None);
            resume_stood_down_workspace(project, workspace, task_id.as_deref(), why);
            return;
        }
    }

    let inputs = SupervisionInputs {
        alive,
        intentional_shutdown: !alive && death.deliberate(),
        has_work: task_id.is_some(),
    };
    match state.decide(&inputs, Instant::now()) {
        SupervisionAction::None => {}
        SupervisionAction::StandDown => {
            // A redispatch's kill is followed by its own spawn and dispatch
            // lines: the slot isn't being left down, so there's nothing to report.
            if death != SlotDeath::Killed(KillReason::Redispatch) {
                log_stand_down(project, &workspace.name, death.stand_down_reason());
            }
        }
        SupervisionAction::Restart => {
            // `Restart` is only returned for a dead pane with work, so a task
            // id is present here; the guard is defensive.
            let Some(task_id) = task_id else { return };
            match redispatch_workspace(project, workspace, &task_id) {
                Ok(Redispatch::Superseded(why)) => {
                    // The index said this slot had work; the task itself says it
                    // doesn't. Not a crash to retry, so drop the budget it spent.
                    state.stand_down();
                    log_stand_down(project, &workspace.name, why);
                }
                Ok(Redispatch::Offline(why)) => {
                    // Not a crash to count. The next tick tries again.
                    state.forget_last_restart();
                    tracing::debug!(workspace = %workspace.name, task = %task_id, "relaunch put off: {why}");
                }
                Ok(Redispatch::StoodAside(why)) => {
                    state.forget_last_restart();
                    tracing::debug!(workspace = %workspace.name, task = %task_id, "relaunch stood aside: {why}");
                }
                Ok(Redispatch::Relaunched) => {
                    if let Err(e) = shelbi_state::append_supervision_event(
                        &project.name,
                        Some(&workspace.name),
                        "restart",
                        "crash",
                    ) {
                        tracing::warn!(workspace = %workspace.name, error = %e, "append_supervision_event failed");
                    }
                    tracing::info!(
                        workspace = %workspace.name,
                        task = %task_id,
                        "supervisor relaunched crashed workspace pane on its task",
                    );
                }
                Err(e) => {
                    if let Err(le) = shelbi_state::append_supervision_event(
                        &project.name,
                        Some(&workspace.name),
                        "restart-failed",
                        &e,
                    ) {
                        tracing::warn!(workspace = %workspace.name, error = %le, "append_supervision_event failed");
                    }
                    tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "supervisor relaunch failed");
                }
            }
        }
        SupervisionAction::GiveUp => {
            if let Err(e) = shelbi_state::append_supervision_event(
                &project.name,
                Some(&workspace.name),
                "gave-up",
                "crash-loop",
            ) {
                tracing::warn!(workspace = %workspace.name, error = %e, "append_supervision_event failed");
            }
            tracing::warn!(
                workspace = %workspace.name,
                "supervisor gave up restarting workspace pane after the crash-loop cap; left for the user",
            );
        }
    }
}

/// Record that the supervisor is leaving a dead pane down although the board
/// shows it with work. Informational for the orchestrator: a stand-down is
/// someone's decision, not a failure to report.
fn log_stand_down(project: &Project, workspace: &str, reason: &str) {
    if let Err(e) =
        shelbi_state::append_supervision_event(&project.name, Some(workspace), "stand-down", reason)
    {
        tracing::warn!(workspace = %workspace, error = %e, "append_supervision_event failed");
    }
    tracing::info!(
        workspace = %workspace,
        reason = %reason,
        "supervisor stood down: pane went down on purpose with a task still on the slot",
    );
}

/// What ended the session a slot is resuming, for the agent and `events.log`.
/// `run` is that session's, where it's known, and `booted` when the machine last
/// started: one launched before that ended with the machine at the latest,
/// whether or not it had time to write how.
fn resume_reason(death: SlotDeath, run: Option<SlotRun>, booted: Option<DateTime<Utc>>) -> ResumeReason {
    match death {
        SlotDeath::Killed(KillReason::Quit) => ResumeReason::Quit,
        SlotDeath::Killed(_) | SlotDeath::CleanExit => ResumeReason::Reopen,
        SlotDeath::Exiting | SlotDeath::Crash => match run {
            None => ResumeReason::Reopen,
            Some(run) if booted.is_some_and(|booted| run.launched < booted) => ResumeReason::Reboot,
            Some(_) => ResumeReason::Crash,
        },
    }
}

/// Bring back a pane the user re-opened after it went down on purpose, with its
/// conversation. A slot with nothing assigned has nothing to
/// resume and stays down.
fn resume_stood_down_workspace(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: Option<&str>,
    why: ResumeReason,
) {
    let Some(task_id) = task_id else { return };
    let (action, reason) = match resume_dev_workspace(project, workspace, task_id, why) {
        Ok(()) => ("restart", "reopen".to_string()),
        Err(e) if e.is_cancelled() => {
            tracing::debug!(workspace = %workspace.name, task = %task_id, "resume of a re-opened pane stood aside: {e}");
            return;
        }
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "resume of a re-opened pane failed");
            ("restart-failed", e.to_string())
        }
    };
    if let Err(e) = shelbi_state::append_supervision_event(
        &project.name,
        Some(&workspace.name),
        action,
        &reason,
    ) {
        tracing::warn!(workspace = %workspace.name, error = %e, "append_supervision_event failed");
    }
}

/// What [`redispatch_workspace`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Redispatch {
    Relaunched,
    /// The task no longer belongs on this slot; nothing was launched. Carries
    /// the `reason=` token for the stand-down line.
    Superseded(&'static str),
    /// The machine is offline, so nothing was tried. Carries the refusal.
    Offline(String),
    /// Another launch had already brought the slot back, or the project was
    /// quit. Carries which.
    StoodAside(String),
}

/// Why a task can't be relaunched on `workspace_name`, read from the task itself
/// rather than the board index the supervisor decided from: the index can lag a
/// `workspace stop`, a reassignment or a move by a tick or more. `None` means it
/// still belongs on the slot.
fn redispatch_superseded(
    project: &Project,
    workspace_name: &str,
    task: &shelbi_core::Issue,
) -> Option<&'static str> {
    if task.assigned_to.as_deref() != Some(workspace_name) {
        return Some("task-reassigned");
    }
    if !task_is_active(project, task) {
        return Some("task-not-active");
    }
    if shelbi_state::is_task_parked(&project.name, &task.id).unwrap_or(false) {
        return Some("task-parked");
    }
    None
}

/// Relaunch `workspace` on `task_id` after a crash, unless the task has since
/// left the slot ([`redispatch_superseded`]). It is the same session coming
/// back, so it keeps its worktree as it is and its conversation where the runner
/// has it ([`crate::workspace::resume_workspace_on_task`]). The card is already
/// in its active status and stays there.
///
/// A review slot is dispatched again instead: only a dispatch gives its agent
/// the port and the serve recipe.
pub(crate) fn redispatch_workspace(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: &str,
) -> std::result::Result<Redispatch, String> {
    let current = shelbi_state::issue_store_for_project(project)
        .and_then(|store| store.get(task_id))
        .map_err(|e| e.to_string())?;
    let Some(tf) = current else {
        return Ok(Redispatch::Superseded("task-gone"));
    };
    if let Some(why) = redispatch_superseded(project, &workspace.name, &tf.task) {
        return Ok(Redispatch::Superseded(why));
    }
    let review = project.effective_tags(workspace).contains("review");
    let started = with_relaunch_spec(project, workspace, &tf, |spec| {
        if review {
            crate::workspace::start_workspace_on_task(spec)
        } else {
            crate::workspace::resume_workspace_on_task(spec, ResumeReason::Crash)
        }
    });
    match started {
        Ok(_) => Ok(Redispatch::Relaunched),
        Err(Error::MachineOffline(why)) => Ok(Redispatch::Offline(why)),
        Err(Error::Cancelled(why)) => Ok(Redispatch::StoodAside(why)),
        Err(e) => Err(e.to_string()),
    }
}

/// Run `launch` with the spec that relaunches `workspace` on the issue it is
/// already on: its branch, active agent and launch settings, resolved now.
fn with_relaunch_spec(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    tf: &shelbi_state::IssueFile,
    launch: impl FnOnce(crate::workspace::StartSpec<'_>) -> shelbi_core::Result<SessionTarget>,
) -> shelbi_core::Result<SessionTarget> {
    let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task)?;
    let checkout = crate::branch::checkout_for_task(project, &workflow, &tf.task)?;
    let agent = crate::dispatch::resolve_active_agent(&project.name, &tf.task);
    launch(crate::workspace::StartSpec {
        project,
        workspace,
        task_id: &tf.task.id,
        checkout: &checkout,
        task_body: &tf.body,
        agent: Some(&agent),
        launch_override: tf.task.launch.as_ref(),
        // The same session coming back.
        fresh_dispatch: false,
        started_by: StartedBy::Shelbi,
    })
}


/// Auto-restart supervision for the project's orchestrator, run every
/// supervisor tick. A relaunch is logged `supervision=restart` only once the
/// new orchestrator session is live; a spawn that errors or never comes up is
/// `supervision=restart-failed reason=<error>` with a matching error-log entry
/// (`orch-relaunch-noop-after-session-death`). Every failure and the crash-loop
/// give-up are also written as the orchestrator's supervision status, which
/// the TUI paints on the sidebar until the orchestrator is seen alive again.
/// `last_failure` carries the most recent relaunch error so the give-up can
/// name it.
fn maybe_supervise_orchestrator(
    project: &Project,
    state: &mut SupervisionState,
    last_failure: &mut Option<String>,
) {
    let alive = crate::orchestrator_pane_alive(&project.name).unwrap_or(true);
    if alive {
        // A live orchestrator answers whatever the sidebar was still showing.
        *last_failure = None;
        let _ = shelbi_state::clear_orchestrator_supervision_status(&project.name);
    }
    // A TUI reopen of a gave-up orchestrator drops a relaunch marker; consume it
    // (only while dead, so a healthy pane's backoff is never reset) and re-arm
    // the budget so this tick relaunches it with a fresh count.
    if !alive
        && shelbi_state::supervision_relaunch::consume_supervision_relaunch(
            &project.name,
            &shelbi_state::supervision_relaunch::orchestrator_relaunch_key(),
        )
        .unwrap_or(false)
    {
        state.request_relaunch();
    }
    let inputs = SupervisionInputs {
        alive,
        intentional_shutdown: false,
        has_work: true,
    };
    match state.decide(&inputs, Instant::now()) {
        // The orchestrator is always wanted, so it never reads as deliberate.
        SupervisionAction::None | SupervisionAction::StandDown => {}
        SupervisionAction::Restart => {
            // A launch like any other, so a quit stops it before it starts: a
            // project mid-quit has just killed this orchestrator on purpose,
            // and the kill reads as a crash here.
            let launch = crate::cancel::register(&project.name, None, crate::cancel::JobKind::Launch);
            if launch.is_cancelled() {
                return;
            }
            // Bring a fresh orchestrator session up (the session half of
            // `ensure_dashboard`, under the dashboard lock) and wait for it to
            // answer. Only a live session is a restart; the layout event then
            // tells an attached client to re-attach to it.
            let outcome = crate::supervise_restart_orchestrator(
                &backend(),
                &project.name,
                || crate::relaunch_orchestrator_session(&project.name),
                crate::OrchRelaunchTiming::default(),
            );
            match outcome {
                Ok(()) => {
                    *last_failure = None;
                    let _ = shelbi_state::clear_orchestrator_supervision_status(&project.name);
                    shelbi_state::publish_layout(
                        &project.name,
                        shelbi_state::LayoutEvent::OrchestratorRestarted,
                    );
                    if let Err(e) = shelbi_state::append_supervision_event(
                        &project.name,
                        None,
                        "restart",
                        "crash",
                    ) {
                        tracing::warn!(project = %project.name, error = %e, "append_supervision_event failed");
                    }
                    tracing::info!(project = %project.name, "supervisor relaunched crashed orchestrator session");
                }
                Err(e) => {
                    let reason = e.to_string();
                    if let Err(le) = shelbi_state::append_supervision_event(
                        &project.name,
                        None,
                        "restart-failed",
                        &reason,
                    ) {
                        tracing::warn!(project = %project.name, error = %le, "append_supervision_event failed");
                    }
                    if let Err(le) = shelbi_state::append_error(
                        &project.name,
                        &format!("orchestrator relaunch failed: {reason}"),
                        Some("supervisor"),
                    ) {
                        tracing::warn!(project = %project.name, error = %le, "append_error failed");
                    }
                    let _ = shelbi_state::write_orchestrator_supervision_status(
                        &project.name,
                        &format!("orchestrator relaunch failed: {reason}"),
                    );
                    tracing::warn!(project = %project.name, error = %reason, "supervisor orchestrator relaunch failed");
                    *last_failure = Some(reason);
                }
            }
        }
        SupervisionAction::GiveUp => {
            if let Err(e) =
                shelbi_state::append_supervision_event(&project.name, None, "gave-up", "crash-loop")
            {
                tracing::warn!(project = %project.name, error = %e, "append_supervision_event failed");
            }
            let status = orchestrator_gave_up_status(last_failure.as_deref());
            if let Err(e) = shelbi_state::append_error(&project.name, &status, Some("supervisor")) {
                tracing::warn!(project = %project.name, error = %e, "append_error failed");
            }
            let _ = shelbi_state::write_orchestrator_supervision_status(&project.name, &status);
            tracing::warn!(project = %project.name, "supervisor gave up relaunching orchestrator pane after the crash-loop cap");
        }
    }
}

/// The user-facing give-up line for the orchestrator: the last relaunch error
/// when the relaunches themselves failed, else the crash loop (each relaunch
/// came up and then died again).
fn orchestrator_gave_up_status(last_failure: Option<&str>) -> String {
    match last_failure {
        Some(reason) => format!("supervisor gave up: {reason}"),
        None => format!(
            "supervisor gave up: the orchestrator crashed {} times in {} minutes",
            crate::supervision::MAX_RESTARTS_IN_WINDOW + 1,
            crate::supervision::CRASH_LOOP_WINDOW.as_secs() / 60,
        ),
    }
}

/// Auto-load queued review tasks onto idle review slots, once per supervisor
/// tick. The headless counterpart to a human pressing Enter on a
/// Queued-for-Review row: while a task sits in Review and a `review`-tagged
/// slot is idle, [`crate::load::autoload_review_queue`] claims
/// the slot and boots the Review agent — the same dispatch and events as the
/// manual path. Re-derives everything from disk, so it fires correctly on the
/// first tick after start / `shelbi reload` / `quit`+restart without any live
/// TUI session having witnessed the enter. The loader holds a project-scoped
/// lock across the batch, so a concurrent manual Enter can't double-load a slot.
/// Best-effort: a failure is logged, not fatal — the next tick retries.
/// Work the project's pending review bumps once ([`crate::review_bump`]).
fn maybe_advance_review_bumps(project: &Project, idle_ticks: &mut HashMap<String, u32>) {
    match crate::review_bump::advance_review_bumps(&project.name, idle_ticks) {
        Ok(done) => {
            for d in done {
                tracing::info!(project = %project.name, outcome = ?d, "review bump");
            }
        }
        Err(e) => tracing::debug!(project = %project.name, error = %e, "review bump pass skipped"),
    }
}

fn maybe_autoload_review_queue(project: &Project) {
    // As in [`maybe_dispatch_parked_active_gates`].
    if project.no_git() {
        return;
    }
    match crate::load::autoload_review_queue(&project.name) {
        Ok(loaded) => {
            for l in loaded {
                tracing::info!(
                    project = %project.name,
                    task = %l.task_id,
                    workspace = %l.workspace,
                    "auto-loaded queued review task onto idle review slot",
                );
            }
        }
        Err(e) => tracing::debug!(
            project = %project.name,
            error = %e,
            "auto review-load pass skipped",
        ),
    }
}

/// Deterministically dispatch the declared agent of any task parked in an
/// agent-owned active **gate** (e.g. `adversarial-review`) with no live worker.
///
/// The daemon-side replacement for relying on the orchestrator model to act on
/// a [`WakePriority::Active`](shelbi_orchestrator) wake. A card promoted into a
/// gate by the ready-marker handoff (or dragged onto an active column) is a
/// fresh dispatch, exactly like a `ready` issue — but the launch had been left
/// to the orchestrator's prose reaction rules, so a wake it acked without
/// dispatching left the card parked with every eligible workspace idle. This
/// pass re-derives from disk each tick, so it fires both as the immediate
/// dispatch after a promotion and as the heartbeat reconciliation backstop.
///
/// A gate is "parked" (needs dispatch) when it has no live worker: its
/// `assigned_to` slot's pane is dead and no dispatch just confirmed it busy
/// ([`gate_task_is_served`]). A stale `assigned_to` still naming the released
/// developer workspace does **not** suppress the dispatch — the dev pane is
/// dead, so the served check fails and the gate launches onto a fresh slot.
/// Warm-board gated (no dispatch off an untrusted stale/cold snapshot, matching
/// every other dispatching poller path) and operator-park aware. The actual
/// launch, workspace selection, and prior-slot release live in
/// [`crate::load::dispatch_active_gate`]; a re-dispatch of an
/// already-served gate is prevented by the served check here plus the
/// dispatch-confirm grace, so the pass is idempotent across ticks.
fn maybe_dispatch_parked_active_gates(project: &Project) {
    // Every start is refused until workspaces can work in a plain folder, so
    // trying each tick would only log the refusal each tick.
    if project.no_git() {
        return;
    }
    let board = match shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker) {
        Ok(shelbi_state::BoardState::Warm(board)) => board,
        // Stale / cold: can't prove a card is still parked in a gate; retry when
        // the index is warm again (the "no destructive action on a stale read"
        // rule the reapers and the review auto-loader follow).
        Ok(_) => return,
        Err(e) => {
            tracing::debug!(project = %project.name, error = %e, "active-gate dispatch pass skipped: board read failed");
            return;
        }
    };

    // The shared ownership gate, index-only so the tick adds no tracker
    // request: a teammate's card parked in a gate on a shared remote tracker is
    // skipped quietly here rather than failing (and logging) every tick.
    let policy = shelbi_state::StartPolicy::from_index(&project.name, &project.issue_tracker)
        .unwrap_or_else(|_| shelbi_state::OwnershipGate::FailClosed.into());

    for tf in board {
        let status_id = tf.task.column.as_str();
        let workflow = shelbi_state::load_task_workflow(&project.name, project, &tf.task)
            .unwrap_or_else(|_| default_workflow());
        if !workflow.is_agent_active_gate(status_id) {
            continue;
        }
        // A local issue on a tracker project is always the user's.
        if !policy.is_mine(&tf) {
            continue;
        }
        // An operator-parked task stays down — dispatching it is the churn loop
        // (matches the dev-resume / review auto-load passes).
        if shelbi_state::is_task_parked(&project.name, &tf.task.id).unwrap_or(false) {
            continue;
        }
        // Already served (a live worker, or a dispatch that just confirmed the
        // slot busy): leave it alone so the pass never clobbers a running gate.
        if gate_task_is_served(project, &tf.task) {
            continue;
        }

        match crate::load::dispatch_active_gate(&project.name, &tf.task.id) {
            Ok(g) => tracing::info!(
                project = %project.name,
                task = %g.task_id,
                workspace = %g.workspace,
                "auto-dispatched a parked agent-owned active gate",
            ),
            // It's tried again when the machine is back, so a line every tick
            // would say nothing.
            Err(Error::MachineOffline(why)) => {
                tracing::debug!(project = %project.name, task = %tf.task.id, "active gate put off: {why}");
            }
            Err(e) => {
                // Surface the failure in events.log, not just the tracing logs —
                // a gate that can't be dispatched (no free workspace) is
                // otherwise invisible, the same gap the review auto-loader closed.
                let _ = shelbi_state::append_dispatch_event(
                    &project.name,
                    &tf.task.id,
                    "-",
                    "active-gate-failed",
                    &e.to_string(),
                );
                tracing::warn!(
                    project = %project.name,
                    task = %tf.task.id,
                    error = %e,
                    "auto-dispatch of a parked active gate failed",
                );
            }
        }
    }
}

/// Whether a task parked in an agent-owned active gate already has a live
/// worker, so the active-gate pass must leave it alone.
///
/// Served = its `assigned_to` slot's pane is alive, OR a dispatch is actively
/// launching that slot or just confirmed it busy ([`DISPATCH_CONFIRM_GRACE`],
/// authoritative over a momentary dead read of a freshly launched pane). A gate
/// with **no** assignment, or one
/// whose assigned developer slot is dead (killed by the ready handoff), is NOT
/// served — the parked case this pass dispatches. A probe *error* reads as
/// served (alive) so a transient tmux hiccup never re-dispatches — and thereby
/// clobbers — a genuinely serving gate; the dead developer pane returns a clean
/// `false`, so a real park is still picked up.
fn gate_task_is_served(project: &Project, task: &shelbi_core::Issue) -> bool {
    let Some(ws_name) = task.assigned_to.as_deref() else {
        return false;
    };
    if shelbi_state::recent_dispatch_active(&project.name, ws_name, DISPATCH_CONFIRM_GRACE) {
        return true;
    }
    let Some(ws) = project.workspace(ws_name) else {
        return false;
    };
    let Some(machine) = project.machine(&ws.machine) else {
        return false;
    };
    let host = machine.host();
    let Ok(addr) = crate::workspace::workspace_target(project, ws) else {
        return false;
    };
    crate::workspace::workspace_pane_alive(&host, &addr).unwrap_or(true)
}

/// How many consecutive **confirmed-dead** polls a stranded slot must show
/// before a resume relaunches it. The hysteresis both resume passes share: a
/// single wedged / "not listening" read (a one-tick hiccup, or the fd-pressure
/// moment just before a real wedge) is not proof the agent is gone, so acting on
/// it relaunches a live slot — the resume half of the loop
/// (`rt-review-slot-relaunch-loop`). Two consecutive confirming polls (a 10s
/// window at the 5s poll cadence) rule that out while still resuming a genuine
/// crash promptly.
const CONSECUTIVE_DEAD_BEFORE_RESUME: u32 = 2;

/// What the resume pass should do for one stranded review slot this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewResumeAction {
    /// Nothing — pane alive, no assigned task, backoff not elapsed, or already
    /// gave up.
    None,
    /// (Re)load the review slot's assigned task onto it now.
    Resume,
    /// The crash-loop cap tripped — emit the gave-up line once and stop.
    GaveUp,
}

/// Per-review-slot crash-loop bookkeeping for [`maybe_resume_stranded_review_slots`].
///
/// A deliberately thinner cousin of
/// [`crate::supervision::SupervisionState`]: it shares the same
/// crash-loop cap + exponential backoff, but has **no** "don't adopt a
/// pre-existing dead pane" guard. Adopting a slot that was already dead when
/// the poller started is exactly the point here — a `quit`+restart leaves the
/// review task assigned on disk with no live pane, and nothing else resumes it
/// (the auto-loader skips a review-slot assignment as "already serving", and
/// the per-workspace supervisor refuses a never-seen-alive pane and treats a
/// handoff task as no-work). The cap still applies so a review agent that
/// can't boot stops being relaunched instead of looping forever.
#[derive(Debug, Default)]
struct ReviewResumeState {
    /// Resume timestamps still inside [`CRASH_LOOP_WINDOW`] (pruned each
    /// decision). Length is the crash-loop counter.
    restarts: Vec<Instant>,
    /// Latched once the gave-up line is emitted, so it neither spams nor
    /// resumes while the slot stays down. Cleared when the slot recovers
    /// (stays alive past [`STABLE_RECOVERY`]) or its task leaves the slot.
    gave_up: bool,
    /// Consecutive polls the slot's pane has read **confirmed dead** (not alive,
    /// not masked by an in-flight dispatch). The hysteresis counter: a resume
    /// fires only once this reaches [`CONSECUTIVE_DEAD_BEFORE_RESUME`], so one
    /// transient wedged/"not listening" read never relaunches a slot whose agent
    /// is actually alive (`rt-review-slot-relaunch-loop`).
    dead_streak: u32,
    /// The stand-down line for this death is already in `events.log`.
    stand_down_logged: bool,
}

impl ReviewResumeState {
    /// The slot's pane is alive (serving or still booting). Breaks the
    /// confirmed-dead streak, and — once it has stayed up past
    /// [`STABLE_RECOVERY`] since our last resume — forgets the crash history so
    /// an unrelated crash much later starts counting from zero.
    fn note_alive(&mut self, now: Instant) {
        self.dead_streak = 0;
        self.stand_down_logged = false;
        match self.restarts.last() {
            Some(&last) if now.duration_since(last) >= STABLE_RECOVERY => {
                self.restarts.clear();
                self.gave_up = false;
            }
            Some(_) => {}
            None => self.gave_up = false,
        }
    }

    /// The pane probed dead but the observation is **not** trustworthy as a
    /// crash: a dispatch is in flight onto the slot (its window is still
    /// spawning). Stand down for the tick without resetting the crash history —
    /// a resume we just issued must still count toward the cap, so the
    /// dispatch-grace latch no longer launders it away
    /// (`rt-review-slot-relaunch-loop`) — but break the confirmed-dead streak,
    /// since this tick did not confirm the slot dead.
    fn note_dispatch_in_flight(&mut self) {
        self.dead_streak = 0;
    }

    /// Record one **confirmed-dead** poll and report whether the hysteresis
    /// threshold ([`CONSECUTIVE_DEAD_BEFORE_RESUME`]) is now met — i.e. whether
    /// the caller should proceed to [`decide_dead`](Self::decide_dead) this tick
    /// rather than wait for another confirming poll.
    fn observe_dead(&mut self) -> bool {
        self.dead_streak = self.dead_streak.saturating_add(1);
        self.dead_streak >= CONSECUTIVE_DEAD_BEFORE_RESUME
    }

    /// Drop the resume [`Self::decide_dead`] just recorded, when the resume
    /// turned out to be unnecessary (a concurrent load had already brought
    /// the slot up), so it doesn't count toward the crash-loop cap.
    fn forget_last_resume(&mut self) {
        self.restarts.pop();
    }

    /// Re-arm after a give-up because the user re-opened the review slot in the
    /// TUI: forget the crash-loop history and un-latch give-up so the next dead
    /// tick resumes the slot immediately with a fresh budget (the client drops a
    /// [`shelbi_state::supervision_relaunch`] marker this pass consumes).
    fn request_relaunch(&mut self) {
        self.restarts.clear();
        self.gave_up = false;
    }

    /// The slot's pane is dead and a review task is assigned to it. Decide
    /// whether to resume now, wait out the backoff, or give up. `now` is
    /// threaded in so the timing is unit-testable.
    fn decide_dead(&mut self, now: Instant) -> ReviewResumeAction {
        if self.gave_up {
            return ReviewResumeAction::None;
        }
        self.restarts
            .retain(|&t| now.duration_since(t) < CRASH_LOOP_WINDOW);
        if self.restarts.len() >= MAX_RESTARTS_IN_WINDOW {
            self.gave_up = true;
            return ReviewResumeAction::GaveUp;
        }
        if let Some(&last) = self.restarts.last() {
            let wait = BASE_BACKOFF * (1u32 << (self.restarts.len() - 1));
            if now.duration_since(last) < wait {
                return ReviewResumeAction::None;
            }
        }
        self.restarts.push(now);
        ReviewResumeAction::Resume
    }
}

/// Resume any review slot whose task is assigned on disk but whose pane is
/// dead — the resume-on-restart / post-crash half of the review auto-load
/// feature the plain auto-loader can't cover.
///
/// The auto-loader ([`maybe_autoload_review_queue`]) fills *idle* review slots
/// from the *queued* column, but deliberately skips a task already assigned to
/// a review slot, on the assumption pane supervision resumes it. It doesn't:
/// the per-workspace supervisor refuses a pane it never saw alive (a
/// `quit`+restart's review pane is dead from the first sighting) and anyway
/// reads a handoff task as no-work. So a task that was serving before a
/// `quit`/crash strands — assigned to a slot whose pane is gone, shown idle,
/// resumed by nobody. This closes that gap.
///
/// For each **local** review-tagged slot (a remote slot's dead pane can't be
/// told apart from a deliberate teardown — the same limitation the pane
/// supervisor keeps; the hub review slots in the bug scenario are local):
/// probe the pane; if it's alive, the slot is serving/booting — leave it and
/// let its crash history age out. If it's dead and a review-column task is
/// still assigned to it, (re)load that task onto the SAME slot (the loader's
/// same-slot guard now allows this resume), crash-loop-capped so a slot that
/// can't boot surfaces a `supervision=gave-up` line rather than relaunching
/// forever. Probe failures read as ALIVE so a transient tmux hiccup never
/// clobbers a genuinely serving review.
fn maybe_resume_stranded_review_slots(
    project: &Project,
    state: &mut HashMap<String, ReviewResumeState>,
) {
    let review_tag: BTreeSet<String> = std::iter::once("review".to_string()).collect();
    for ws in project.workspaces_matching(&review_tag) {
        let Some(machine) = project.machine(&ws.machine) else {
            continue;
        };
        let host = machine.host();
        // Local slots only, same rationale as the pane supervisor.
        if !matches!(host, shelbi_core::Host::Local) {
            continue;
        }
        let Ok(addr) = crate::workspace::workspace_target(project, ws) else {
            continue;
        };
        let now = Instant::now();
        let entry = state.entry(ws.name.clone()).or_default();

        // Uncertainty (a probe error) reads as ALIVE so a transient tmux hiccup
        // never triggers a resume that would clobber a serving review agent.
        let alive =
            crate::workspace::workspace_pane_alive(&host, &addr).unwrap_or(true);
        if alive {
            entry.note_alive(now);
            continue;
        }

        // A dispatch that is actively launching this slot — or just confirmed
        // its pane busy — is authoritative over a momentary dead read of the
        // freshly launched window, the same spurious-resume race the dev pass
        // guards against ([`maybe_resume_stranded_dev_slots`]). The load path
        // runs in the orchestrator pane, a separate process, so the signal
        // reaches this pass only through the durable events log. Crucially this
        // keys off `status=message-channel` (written at the *start* of the
        // launch, before the old pane is even torn down), not just
        // `status=confirmed`: the sweep probes the window *during* the seconds
        // between seed and confirmation, so a confirmation-only check loses the
        // race and relaunches a second "you're being resumed" load on top of the
        // live session (see [`shelbi_state::recent_dispatch_active`]). When the
        // signal is fresh, latch the slot alive and stand down this tick. The
        // grace window keeps a stale pre-`quit` signal from masking a genuinely
        // stranded slot. Checked before the stash-recovery probe below: a slot
        // the dispatcher only just seeded has no parked View-Diff agent to
        // recover. Stand down WITHOUT `note_alive`: a resume we just issued
        // writes these very dispatch lines, so letting the grace latch it alive
        // would launder that resume out of the crash history and the cap would
        // never trip — the relaunch-loop bug (`rt-review-slot-relaunch-loop`).
        // We only break the confirmed-dead streak (this tick did not confirm the
        // slot dead).
        if shelbi_state::recent_dispatch_active(&project.name, &ws.name, DISPATCH_CONFIRM_GRACE) {
            entry.note_dispatch_in_flight();
            continue;
        }

        // Pane dead. Nothing to resume unless a review-column task is still
        // assigned to this slot; if not, drop the crash history.
        let task_id = match assigned_review_task_for(project, &ws.name) {
            AssignedReviewTask::Assigned(id) => id,
            // A warm read proves the slot is idle: drop its crash history.
            AssignedReviewTask::None => {
                state.remove(&ws.name);
                continue;
            }
            // Board not read warm (a rate-limit park serves a stale snapshot):
            // don't drop the crash history off an untrusted read, and don't
            // resume off one either. Leave the state intact and retry next tick.
            AssignedReviewTask::Unknown => continue,
        };

        // A task the operator deliberately unloaded (`shelbi workspace stop` /
        // `task unassign`) must STAY unloaded — resuming it is the churn loop.
        // Parking clears the assignment, so `assigned_review_task_for` above
        // normally already returns `None`; this is the belt-and-suspenders read
        // that makes the parked marker authoritative even if a slot's task is
        // parked without being unassigned. A parked slot is idle, not stranded.
        if shelbi_state::is_task_parked(&project.name, &task_id).unwrap_or(false) {
            state.remove(&ws.name);
            continue;
        }

        // A TUI reopen of a review slot ("Reviewer") that gave up or was left
        // down drops a relaunch marker; re-arm the budget so the slot resumes
        // with a fresh count instead of staying down. It's an explicit request,
        // so it skips the wait for a second confirming poll.
        let reopened = shelbi_state::supervision_relaunch::consume_supervision_relaunch(
            &project.name,
            &shelbi_state::supervision_relaunch::review_resume_relaunch_key(&ws.name),
        )
        .unwrap_or(false);
        if reopened {
            entry.request_relaunch();
            entry.dead_streak = CONSECUTIVE_DEAD_BEFORE_RESUME - 1;
        }

        // A review agent the user `/exit`ed, or a slot stopped or reaped, went
        // down on purpose. Leave it down until someone asks for it back.
        let death = backend().slot_death(&host, &addr);
        if death == SlotDeath::Exiting {
            continue;
        }
        if !reopened && death.keeps_slot_down() {
            if !entry.stand_down_logged {
                entry.stand_down_logged = true;
                log_stand_down(project, &ws.name, death.stand_down_reason());
            }
            continue;
        }

        // Hysteresis: a stranded slot must read confirmed-dead on two
        // consecutive polls before we resume it, so a single transient wedged
        // read never relaunches a slot whose agent is actually alive
        // (`rt-review-slot-relaunch-loop`). Below the threshold we stand down and
        // wait for the next confirming poll.
        if !entry.observe_dead() {
            continue;
        }

        match entry.decide_dead(now) {
            ReviewResumeAction::None => {}
            ReviewResumeAction::Resume => {
                // Why was the slot stranded? A session whose process is still up
                // but whose socket no longer answers is `wedged`; one whose
                // process is gone is a `restart/crash`. Capture it BEFORE the
                // resume kills+respawns the session, so the distinction survives
                // into the log line (`rt-review-slot-relaunch-loop`).
                let reason = if backend().slot_wedged(&host, &addr) {
                    "wedged"
                } else {
                    "restart/crash"
                };
                // Reuse the manual/auto load path: it forces the Review agent,
                // appends the serve recipe, and permits a same-slot resume. The
                // resume variant re-checks liveness under the review-load lock,
                // so a load already in flight on this slot (its assignment
                // written before its pane exists) isn't killed and reseeded.
                match crate::load::resume_review_task(
                    &project.name,
                    &task_id,
                    &ws.name,
                ) {
                    Ok(None) => {
                        // A concurrent load brought the slot up while we waited
                        // on the lock: not a crash, so don't count it.
                        entry.forget_last_resume();
                        entry.note_alive(now);
                    }
                    Ok(Some(_)) => {
                        let _ = shelbi_state::append_dispatch_event(
                            &project.name,
                            &task_id,
                            &ws.name,
                            "review-resume",
                            &format!("resuming stranded review slot reason={reason}"),
                        );
                        tracing::info!(
                            project = %project.name,
                            task = %task_id,
                            workspace = %ws.name,
                            "resumed stranded review slot",
                        );
                        // The relaunch (the session half — `resume_review_task`
                        // returns only once the slot's window is live again)
                        // brings the slot back as a bare agent/server pane. The
                        // layout half — building the review panel beside it so the
                        // resumed window matches a fresh load's `panel | agent`
                        // without the human selecting the task — is the published
                        // `ReviewOpened` event a client reacts to
                        // (`rt-daemon-layout-split`): the poller makes no tmux
                        // split / `review_ui` pane call. On tmux the always-present
                        // sidebar builds the panel no-focus, so the background
                        // resume never steals the user's active window.
                        shelbi_state::publish_layout(
                            &project.name,
                            shelbi_state::LayoutEvent::ReviewOpened {
                                workspace: ws.name.clone(),
                                task: task_id.clone(),
                            },
                        );
                    }
                    Err(e) => {
                        // Observable failure (the gap the bug called out): a
                        // resume that can't dispatch lands in events.log, not
                        // just the logs.
                        let _ = shelbi_state::append_dispatch_event(
                            &project.name,
                            &task_id,
                            &ws.name,
                            "review-load-failed",
                            &e.to_string(),
                        );
                        tracing::warn!(
                            project = %project.name,
                            task = %task_id,
                            workspace = %ws.name,
                            error = %e,
                            "review-slot resume failed",
                        );
                    }
                }
            }
            ReviewResumeAction::GaveUp => {
                if let Err(e) = shelbi_state::append_supervision_event(
                    &project.name,
                    Some(&ws.name),
                    "gave-up",
                    "review-load-crash-loop",
                ) {
                    tracing::warn!(workspace = %ws.name, error = %e, "append_supervision_event failed");
                }
                tracing::warn!(
                    project = %project.name,
                    workspace = %ws.name,
                    "gave up resuming review slot after the crash-loop cap; left for the user",
                );
            }
        }
    }
}

/// The review-column task assignment of a slot, carrying board freshness so a
/// stale or failed read never drives a destructive decision. A false "no task"
/// off a rate-limit-parked snapshot would reap a serving review slot or drop its
/// crash history — the failure this enum exists to prevent.
enum AssignedReviewTask {
    /// A warm read shows this review-column task pinned to the slot.
    Assigned(String),
    /// A warm read shows no review-column task points at the slot — genuinely
    /// idle; a destructive action (reap, drop history) may proceed.
    None,
    /// The board could not be read **warm** this tick (stale cache, cold
    /// process, or a failed read — e.g. a rate-limit park). Neither "assigned"
    /// nor "idle" is proven, so the caller must take no destructive action and
    /// try again next tick.
    Unknown,
}

/// The review-column (handoff) task currently assigned to `workspace_name`, from
/// a **warm** whole-board read, with ownership resolved through the local
/// assignment overlay (the same source `issue show` reads) rather than the raw
/// `assigned_to` baked into the index. The resume and reap passes read this to
/// tell a stranded review slot (its task still pinned to it) from a genuinely
/// idle one — and to *skip* both when the read isn't warm. Filters the same
/// review column the auto-loader routes to.
fn assigned_review_task_for(project: &Project, workspace_name: &str) -> AssignedReviewTask {
    // Warmth-gated read of the daemon-owned index (via [`warm_board`]): a stale,
    // cold, or failed board can't prove the card is still pinned here, so we
    // report Unknown and the resume/reap passes leave the slot alone.
    let Some(board) = warm_board(project) else {
        return AssignedReviewTask::Unknown;
    };
    match review_task_on_board(project, board, workspace_name) {
        Some(task_id) => AssignedReviewTask::Assigned(task_id),
        Option::None => AssignedReviewTask::None,
    }
}

/// The review-column task on `board` pinned to `workspace_name`.
fn review_task_on_board(
    project: &Project,
    mut board: Vec<shelbi_state::IssueFile>,
    workspace_name: &str,
) -> Option<String> {
    // Resolve a tracker issue's owner through the local assignment overlay,
    // NOT the `assigned_to` the index carries. On a remote (GitHub) board,
    // assignment lives in the daemon's overlay marker files, never on the
    // remote; the index's `assigned_to` is a cached fold of that overlay from the
    // last publish. A review load persists the slot assignment to the overlay
    // (`set_fields` -> `set_task_assignment`) *before* spawning the pane, but an
    // overlay write never bumps a GitHub issue's `updatedAt`, so it can lag the
    // published index for a refresh cycle — or indefinitely, since a delta tick
    // only re-reads issues GitHub reports as touched. Trusting the index alone
    // reports the dev slot that handed the card off (or `None`) for a freshly
    // loaded review slot, and the reaper kills its still-booting pane. Folding
    // the overlay resolves the slot the same way `issue show` does, before the
    // index catches up. A local issue (a `file_system` board, or one kept off
    // the tracker) keeps its assignment in the card frontmatter, which the fold
    // leaves as read: the owner follows the issue's home.
    shelbi_state::fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);
    board
        .into_iter()
        .find(|tf| {
            tf.task.column == Column::review()
                && tf.task.assigned_to.as_deref() == Some(workspace_name)
        })
        .map(|tf| tf.task.id)
}

/// The active-category (dev) task assignment of a slot, carrying board freshness
/// so a stale or failed read never drives a resume. The dev analogue of
/// [`AssignedReviewTask`]: a false "in_progress" off a rate-limit-parked
/// snapshot would relaunch a dead dev slot onto a card that has since finished
/// (churning `dev-resume`/`dev-resume-failed` up to the crash-loop cap), and a
/// false "idle" would drop a genuinely stranded slot's crash history — the
/// failures this enum exists to prevent.
enum AssignedDevTask {
    /// A warm read shows an active-category task pinned to the slot.
    Assigned(String),
    /// A warm read shows no active task points at the slot — genuinely idle
    /// (finished, reassigned, or moved out of the active category); dropping the
    /// crash history is safe.
    None,
    /// The board could not be read **warm** this tick (stale cache, cold
    /// process, or a failed read — e.g. a rate-limit park). Neither "assigned"
    /// nor "idle" is proven, so the caller must resume nothing and leave its
    /// crash history untouched until the next tick.
    Unknown,
}

/// The active-category task currently assigned to `workspace_name`, from a
/// **warm** whole-board read through the cached issue store. The dev-slot resume
/// pass reads this rather than [`current_task_for`] (which serves a stale/cold
/// snapshot too), so it acts only on a board fresh enough to prove the card is
/// still active on this slot — never on a rate-limit-parked `board-snapshot.json`.
/// "Active" is resolved through the task's workflow ([`task_is_active`]), so a
/// custom active status still counts and a `done`/backlog card does not. A
/// `file_system` board always reads warm, so it is unaffected.
fn assigned_dev_task_for(project: &Project, workspace_name: &str) -> AssignedDevTask {
    // Warmth-gated read of the daemon-owned index (via [`warm_board`]): only a
    // fresh board proves the card is still active on this slot; a stale/cold
    // read yields Unknown so the dev-resume pass acts on nothing this tick.
    let Some(board) = warm_board(project) else {
        return AssignedDevTask::Unknown;
    };
    match board.into_iter().find(|tf| {
        tf.task.assigned_to.as_deref() == Some(workspace_name) && task_is_active(project, &tf.task)
    }) {
        Some(tf) => AssignedDevTask::Assigned(tf.task.id),
        Option::None => AssignedDevTask::None,
    }
}

/// Per-dev-slot crash-loop bookkeeping for [`maybe_resume_stranded_dev_slots`].
///
/// The dev analogue of [`ReviewResumeState`], with one extra guard that its
/// review cousin doesn't need: an `ever_alive` latch. A dev slot's `in_progress`
/// task is *active*, so the ordinary per-workspace pane supervisor
/// ([`maybe_supervise_workspace`], backed by
/// [`crate::supervision::SupervisionState`]) already relaunches it when it
/// crashes after coming up. This
/// pass exists only for the case that supervisor deliberately refuses: a slot
/// whose pane is dead *from the poller's first sighting* — a `quit`+reopen — has
/// never been seen alive, so `SupervisionState`'s "don't adopt a pre-existing
/// dead pane" guard leaves it stranded. We adopt exactly that pane and bring it
/// back with a conversation-preserving `resume`. Once the
/// pane is alive again we set `ever_alive` and hand all future crashes back to
/// the pane supervisor, so the two never double-launch the same slot.
#[derive(Debug, Default)]
struct DevResumeState {
    /// Seen alive since this poller started. Once set, this pass stands down
    /// for the slot — a later crash is the pane supervisor's to restart.
    ever_alive: bool,
    /// Resume timestamps still inside [`CRASH_LOOP_WINDOW`] (pruned each
    /// decision). Length is the crash-loop counter.
    restarts: Vec<Instant>,
    /// Latched once the gave-up line is emitted, so it neither spams nor resumes
    /// while the slot stays down. Cleared when the slot recovers.
    gave_up: bool,
    /// Consecutive confirmed-dead polls — the hysteresis counter, matching
    /// [`ReviewResumeState::dead_streak`]. A resume fires only once it reaches
    /// [`CONSECUTIVE_DEAD_BEFORE_RESUME`] (`rt-review-slot-relaunch-loop`).
    dead_streak: u32,
    /// The stand-down line for this death is already in `events.log`.
    stand_down_logged: bool,
}

impl DevResumeState {
    /// The slot's pane is alive (booting, or resumed and serving). Latch
    /// `ever_alive` so future crashes belong to the pane supervisor, break the
    /// confirmed-dead streak, and — once it has stayed up past
    /// [`STABLE_RECOVERY`] since our last resume — forget the crash history so
    /// an unrelated crash much later starts from zero.
    fn note_alive(&mut self, now: Instant) {
        self.ever_alive = true;
        self.dead_streak = 0;
        self.stand_down_logged = false;
        match self.restarts.last() {
            Some(&last) if now.duration_since(last) >= STABLE_RECOVERY => {
                self.restarts.clear();
                self.gave_up = false;
            }
            Some(_) => {}
            None => self.gave_up = false,
        }
    }

    /// Record one confirmed-dead poll and report whether the hysteresis
    /// threshold ([`CONSECUTIVE_DEAD_BEFORE_RESUME`]) is now met — the dev
    /// analogue of [`ReviewResumeState::observe_dead`].
    fn observe_dead(&mut self) -> bool {
        self.dead_streak = self.dead_streak.saturating_add(1);
        self.dead_streak >= CONSECUTIVE_DEAD_BEFORE_RESUME
    }

    /// The slot's pane is dead and never seen alive by this pass (the stranded
    /// reopen case). Decide whether to resume now, wait out the backoff, or give
    /// up. `now` is threaded in so the timing is unit-testable.
    fn decide_dead(&mut self, now: Instant) -> ReviewResumeAction {
        if self.gave_up {
            return ReviewResumeAction::None;
        }
        self.restarts
            .retain(|&t| now.duration_since(t) < CRASH_LOOP_WINDOW);
        if self.restarts.len() >= MAX_RESTARTS_IN_WINDOW {
            self.gave_up = true;
            return ReviewResumeAction::GaveUp;
        }
        if let Some(&last) = self.restarts.last() {
            let wait = BASE_BACKOFF * (1u32 << (self.restarts.len() - 1));
            if now.duration_since(last) < wait {
                return ReviewResumeAction::None;
            }
        }
        self.restarts.push(now);
        ReviewResumeAction::Resume
    }

    /// Re-arm after a give-up because the user re-opened the dev slot in the
    /// TUI. Keeps `ever_alive` as-is (a stranded reopen it still owns stays
    /// unadopted-elsewhere) and just forgets the crash history + un-latches
    /// give-up, so the next dead tick resumes it with a fresh budget.
    fn request_relaunch(&mut self) {
        self.restarts.clear();
        self.gave_up = false;
    }
}

/// How recently an active-launch dispatch line (`status=message-channel` /
/// `confirmed` / `unverified`; see [`shelbi_state::recent_dispatch_active`])
/// must sit for [`maybe_resume_stranded_dev_slots`] to treat the slot as alive
/// on the strength of that launch alone. A launch opens its message channel
/// immediately and confirms busy within a few seconds; the dev-resume probe that
/// misfired did so ~2s into that window. This grace comfortably covers dispatch
/// latency plus tick jitter while staying far shorter than any pre-`quit` launch
/// signal, so a genuinely stranded slot (whose last dispatch predates the
/// reopen) is still resumed.
const DISPATCH_CONFIRM_GRACE: Duration = Duration::from_secs(60);

/// How far back a launch still speaks for a slot found dead: normally
/// [`DISPATCH_CONFIRM_GRACE`], but not past the quit or the reboot that ended its
/// session. A worker launched less than that before one would otherwise stay down
/// after it.
fn launch_grace(
    death: SlotDeath,
    run: Option<SlotRun>,
    booted: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Duration {
    let ended = match resume_reason(death, run, booted) {
        ResumeReason::Quit => run.and_then(|run| run.ended),
        ResumeReason::Reboot => booted,
        _ => None,
    };
    ended.map_or(DISPATCH_CONFIRM_GRACE, |at| {
        (now - at).to_std().unwrap_or_default().min(DISPATCH_CONFIRM_GRACE)
    })
}

/// When this machine last started.
fn booted_at() -> Option<DateTime<Utc>> {
    shelbi_core::platform::boot_time().map(DateTime::<Utc>::from)
}

/// Resume any *dev* slot whose `in_progress` task is assigned on disk but whose
/// pane is dead and was never seen alive this session — the `quit`+reopen half
/// of pane recovery that the ordinary supervisor deliberately skips.
///
/// On reopen a stranded dev task is dead from the poller's first sighting, so
/// [`maybe_supervise_workspace`]'s `ever_alive` guard refuses to adopt it and
/// nothing brings the worker back without a hand `shelbi issue resume`. This
/// closes that gap the same way [`maybe_resume_stranded_review_slots`] closes it
/// for review slots — one resume per stranded task, crash-loop-capped — but
/// relaunches through [`resume_workspace_on_task`] so a claude worker reloads
/// its prior conversation.
///
/// For each **local**, non-`review` slot: probe the pane; if alive, latch it and
/// let the pane supervisor own any future crash. If it's dead but a dispatch
/// just confirmed it busy ([`DISPATCH_CONFIRM_GRACE`]), latch it alive too — the
/// launch path's confirmation is authoritative over a momentary dead read of the
/// freshly launched window, which is the spurious-resume race this pass had. If
/// it's dead but this pass has already seen it alive, stand down (a genuine crash
/// is the supervisor's). If it's dead and never seen alive, and a live
/// `in_progress` task is still assigned (and not parked), re-probe once more
/// right before relaunching (the board/park reads aren't free) and resume only
/// if still dead, unless it went down on purpose ([`SlotDeath::keeps_slot_down`]). Probe failures read as ALIVE so a transient tmux hiccup never
/// triggers a resume onto a genuinely working slot.
fn maybe_resume_stranded_dev_slots(
    project: &Project,
    state: &mut HashMap<String, DevResumeState>,
) {
    for ws in &project.workspaces {
        // Review slots have their own resume pass; this one is dev-only.
        if project.effective_tags(ws).contains("review") {
            continue;
        }
        let Some(machine) = project.machine(&ws.machine) else {
            continue;
        };
        let host = machine.host();
        // Local slots only, same rationale as the pane supervisor: a remote
        // dead pane can't be told apart from a deliberate teardown.
        if !matches!(host, shelbi_core::Host::Local) {
            continue;
        }
        let Ok(addr) = crate::workspace::workspace_target(project, ws) else {
            continue;
        };
        let now = Instant::now();
        let entry = state.entry(ws.name.clone()).or_default();

        // Uncertainty (a probe error) reads as ALIVE so a transient tmux hiccup
        // never triggers a resume that would clobber a genuinely working slot.
        let alive =
            crate::workspace::workspace_pane_alive(&host, &addr).unwrap_or(true);
        if alive {
            entry.note_alive(now);
            continue;
        }

        // A dispatch actively launching this slot — or one that just confirmed
        // its pane busy — is authoritative over a momentary dead read of the
        // freshly launched window. `shelbi issue start` runs in the orchestrator
        // pane, a separate process, so the signal reaches this pass only through
        // the durable events log. It keys off `status=message-channel` (written
        // at the start of the launch, before the old pane is torn down), not just
        // `status=confirmed`: the dead read lands in the seconds between seed and
        // confirmation, so a confirmation-only check loses that race and fires a
        // spurious `--continue` ~2s after the launch began (the bug this closes;
        // see [`shelbi_state::recent_dispatch_active`]). When the signal is
        // there, latch the slot alive and hand future crashes to the pane
        // supervisor. The grace window keeps a stale pre-`quit` signal from
        // masking a genuinely stranded slot.
        // A launch from before the quit or reboot that ended it doesn't count.
        let launching = || {
            shelbi_state::recent_dispatch_active(&project.name, &ws.name, DISPATCH_CONFIRM_GRACE) && {
                let (death, run) = (backend().slot_death(&host, &addr), backend().slot_last_run(&host, &addr));
                let grace = launch_grace(death, run, booted_at(), Utc::now());
                shelbi_state::recent_dispatch_active(&project.name, &ws.name, grace)
            }
        };
        if launching() {
            entry.note_alive(now);
            continue;
        }

        // Pane dead. Only the never-seen-alive (reopen) case is ours; a pane
        // that came up and later crashed is the supervisor's fresh-restart job,
        // and acting here too would double-launch the slot.
        if entry.ever_alive {
            continue;
        }

        // Nothing to resume unless a still-active task is assigned to this slot,
        // read through the warm-only gate. A false "in_progress" off a
        // rate-limit-parked snapshot would relaunch this dead slot onto a card
        // that has already finished — the wasted-attempt churn every other
        // destructive/dispatching poller path is gated against (see `warm_board`
        // / `AssignedReviewTask`). This pass was written after that gate and had
        // missed it, reading the cache via `current_task_for` with no freshness
        // check. Both non-`Assigned` arms are a no-op with one debug line.
        let task_id = match assigned_dev_task_for(project, &ws.name) {
            AssignedDevTask::Assigned(id) => id,
            // A warm read proves the slot is idle (task finished, reassigned, or
            // moved out of the active category): drop its crash history.
            AssignedDevTask::None => {
                tracing::debug!(
                    project = %project.name,
                    workspace = %ws.name,
                    "dev-slot resume skipped: no active task assigned on a warm board",
                );
                state.remove(&ws.name);
                continue;
            }
            // Board not read warm (a rate-limit park serves a stale snapshot):
            // neither assigned nor idle is proven. Resume nothing, and don't drop
            // the crash history off an untrusted read — retry on the next warm
            // tick, leaving this slot's state untouched.
            AssignedDevTask::Unknown => {
                tracing::debug!(
                    project = %project.name,
                    workspace = %ws.name,
                    "dev-slot resume skipped: board not read warm this tick",
                );
                continue;
            }
        };

        // A task the operator deliberately parked must STAY down — resuming it
        // is the churn loop. (Belt-and-suspenders: parking normally clears the
        // assignment too, so `assigned_dev_task_for` usually already returns
        // `None`.)
        if shelbi_state::is_task_parked(&project.name, &task_id).unwrap_or(false) {
            state.remove(&ws.name);
            continue;
        }

        // Re-probe liveness right before relaunching. The warm board read and
        // park check above aren't free, and a dispatch can bring the pane up in
        // that gap — so trust a fresh probe (or a confirmation that landed
        // meanwhile) over the earlier one rather than resuming onto a slot that
        // has since come alive. A probe error still reads as ALIVE, and the
        // re-probe runs before `decide_dead` so a slot found alive here doesn't
        // pollute the crash-loop history.
        if crate::workspace::workspace_pane_alive(&host, &addr).unwrap_or(true) || launching() {
            entry.note_alive(now);
            continue;
        }

        // A pane that went down on purpose isn't stranded, even at first sight:
        // a clean `/exit` or a `workspace stop` from before this poller started
        // still stands, and only a quit or bounce is meant to come back. Reopening
        // it is the pane supervisor's to honor, so that marker isn't consumed here.
        let death = backend().slot_death(&host, &addr);
        if death == SlotDeath::Exiting {
            continue;
        }
        if death.keeps_slot_down() {
            if !entry.stand_down_logged {
                entry.stand_down_logged = true;
                log_stand_down(project, &ws.name, death.stand_down_reason());
            }
            continue;
        }

        // A TUI reopen of a gave-up dev slot drops a relaunch marker; re-arm the
        // budget so this stranded slot resumes with a fresh count rather than
        // staying down behind a latched give-up.
        if shelbi_state::supervision_relaunch::consume_supervision_relaunch(
            &project.name,
            &shelbi_state::supervision_relaunch::workspace_resume_relaunch_key(&ws.name),
        )
        .unwrap_or(false)
        {
            entry.request_relaunch();
        }

        // Hysteresis: require two consecutive confirmed-dead polls before a
        // resume, matching the review pass, so a single transient wedged read
        // never relaunches a live slot (`rt-review-slot-relaunch-loop`).
        if !entry.observe_dead() {
            continue;
        }

        // Label the reason `wedged` (process up, socket silent) vs
        // `restart/crash` (process gone), captured before the resume respawns it.
        let reason = if backend().slot_wedged(&host, &addr) {
            "wedged"
        } else {
            "restart/crash"
        };

        let run = backend().slot_last_run(&host, &addr);
        let why = resume_reason(death, run, booted_at());

        match entry.decide_dead(now) {
            ReviewResumeAction::None => {}
            ReviewResumeAction::Resume => match resume_dev_workspace(project, ws, &task_id, why) {
                Err(e) if e.is_cancelled() => {
                    tracing::debug!(workspace = %ws.name, task = %task_id, "dev-slot resume stood aside: {e}");
                }
                Ok(()) => {
                    let _ = shelbi_state::append_dispatch_event(
                        &project.name,
                        &task_id,
                        &ws.name,
                        "dev-resume",
                        &format!("resuming stranded dev slot reason={reason}"),
                    );
                    tracing::info!(
                        project = %project.name,
                        task = %task_id,
                        workspace = %ws.name,
                        "resumed stranded dev slot",
                    );
                }
                Err(e) => {
                    let _ = shelbi_state::append_dispatch_event(
                        &project.name,
                        &task_id,
                        &ws.name,
                        "dev-resume-failed",
                        &e.to_string(),
                    );
                    tracing::warn!(
                        project = %project.name,
                        task = %task_id,
                        workspace = %ws.name,
                        error = %e,
                        "dev-slot resume failed",
                    );
                }
            },
            ReviewResumeAction::GaveUp => {
                if let Err(e) = shelbi_state::append_supervision_event(
                    &project.name,
                    Some(&ws.name),
                    "gave-up",
                    "dev-resume-crash-loop",
                ) {
                    tracing::warn!(workspace = %ws.name, error = %e, "append_supervision_event failed");
                }
                tracing::warn!(
                    project = %project.name,
                    workspace = %ws.name,
                    "gave up resuming dev slot after the crash-loop cap; left for the user",
                );
            }
        }
    }
}

/// Relaunch `workspace` on its stranded `task_id`, in its own conversation where
/// the runner has it. The card is already `in_progress` and assigned to the
/// slot, so no board move is made here. [`Error::Cancelled`] when another launch
/// got there first.
pub(crate) fn resume_dev_workspace(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: &str,
    why: ResumeReason,
) -> shelbi_core::Result<()> {
    let tf = load_issue(project, task_id)?;
    with_relaunch_spec(project, workspace, &tf, |spec| {
        crate::workspace::resume_workspace_on_task(spec, why)
    })
    .map(|_| ())
}

/// Drive a `review`-tagged slot's serving lifecycle for one poll tick. Returns
/// `true` when it took authoritative action (recorded serving, or reaped an
/// orphan) and the caller should skip the rest of the tick; `false` when the
/// slot isn't serving yet and isn't orphaned, so the caller should observe its
/// Review agent pane normally (loading / blocked / paused / dialogs).
///
/// - **Issue assigned + `ready:` probe passes** → the branch is serving: write
///   the `.shelbi/shelbi-review-loaded` marker (so the sidebar promotes it to
///   **Ready for Review**, deterministically) and record the `serving`
///   sub-state (so `shelbi workspace status` no longer reads "hasn't been
///   polled"). Authoritative.
/// - **Issue assigned + probe not yet passing, workflow declares a health
///   check** (the server is still booting) → not authoritative; fall through to
///   observe the pane.
/// - **Issue assigned + workflow declares no health check + agent session live**
///   (a diff-only or URL-less review — nothing to probe) → the live agent is the
///   serving signal: write the marker and record `serving`. Authoritative.
/// - **No review task assigned** → the slot's task is resolved; reap any
///   orphaned server it left listening (see [`maybe_reap_orphaned_review_slot`]).
fn handle_review_slot(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    machine: &shelbi_core::Machine,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
    last_known: &mut Option<WorkspaceState>,
) -> bool {
    let marker =
        crate::workspace::workspace_review_loaded_marker(machine, workspace);
    match assigned_review_task_for(project, &workspace.name) {
        AssignedReviewTask::Assigned(task_id) => {
            // The review agent names the page to open on while it loads the
            // branch: record it whenever it appears, served yet or not.
            crate::review_path_marker::apply_review_path_marker(
                project,
                machine,
                workspace,
                host,
                &task_id,
                crate::review_path_marker::MarkerSource::Reviewer,
            );
            match crate::workspace::probe_review_slot_serving(
                project, workspace, &task_id,
            ) {
                Some(serving) => {
                    ensure_review_marker_and_serving_state(
                        project,
                        workspace,
                        host,
                        &marker,
                        &task_id,
                        serving.url.as_deref(),
                        last_known,
                    );
                    true
                }
                // The `ready:` probe couldn't confirm serving this tick. Split
                // the two reasons:
                //
                // - The workflow declares a health-checkable server but it isn't
                //   up yet (still booting): leave the marker to the probe and let
                //   the caller observe the pane's own loading/blocked state.
                // - The workflow declares no health check at all (a diff-only or
                //   URL-less review — e.g. ContextStore's): there is no server to
                //   wait on, so a live review-agent session is itself the serving
                //   signal. Write the marker (id alone, no URL) and record the
                //   `serving` sub-state so the slot stops reading "Loading"
                //   forever. Without this a fully working URL-less review sits
                //   under Ready for Review with a perpetual loading glyph.
                None => {
                    let no_health_check = !crate::workspace::review_workflow_has_health_check(
                        project, &task_id,
                    );
                    let alive = crate::workspace::workspace_pane_alive(host, addr)
                        .unwrap_or(false);
                    if no_health_check && alive {
                        ensure_review_marker_and_serving_state(
                            project, workspace, host, &marker, &task_id, None, last_known,
                        );
                        true
                    } else {
                        false
                    }
                }
            }
        }
        AssignedReviewTask::None => {
            maybe_reap_orphaned_review_slot(project, workspace, host, addr, &marker)
        }
        // Board not read warm this tick (a rate-limit park serves a stale
        // snapshot): the slot's task can't be resolved, so reaping it would be a
        // destructive action off an untrusted read. Take no authoritative action
        // and let the caller observe the pane normally; retry next tick.
        AssignedReviewTask::Unknown => false,
    }
}

/// Write the review-loaded marker (idempotently — only when it doesn't already
/// name `task_id`, since a slot reused between tasks can still hold the previous
/// task's marker) and persist the `serving` sub-state for a confirmed-serving
/// review slot.
fn ensure_review_marker_and_serving_state(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    marker: &std::path::Path,
    task_id: &str,
    url: Option<&str>,
    last_known: &mut Option<WorkspaceState>,
) {
    let already_marked = matches!(
        crate::workspace::read_review_loaded_marker(host, marker),
        Ok(Some(m)) if m == task_id
    );
    if !already_marked {
        match crate::workspace::write_review_loaded_marker(
            host, marker, task_id, url,
        ) {
            Ok(()) => tracing::info!(
                workspace = %workspace.name,
                task = %task_id,
                "review slot confirmed serving; wrote review-loaded marker",
            ),
            Err(e) => tracing::warn!(
                workspace = %workspace.name,
                error = %e,
                "write_review_loaded_marker failed",
            ),
        }
    }
    record_review_serving(project, workspace, task_id, url, last_known);
}

/// Persist the `serving` sub-state for a review slot, emitting a
/// `... -> serving` event on the edge into it. Rides the same [`decide`]
/// dedupe machinery as the other states: while the slot stays serving only
/// `last_seen` moves and no further event fires.
///
/// On that same edge — and only there — it also emits the `review-ready`
/// signal (task + title + review notes + pane/worktree/url location), so the
/// orchestrator learns WHAT is in review and WHERE without hunting the pane or
/// grepping worktrees. Gating on `outcome.transitioned` is what satisfies the
/// "nothing for the pending-load state, fires once when ready" contract: a slot
/// still booting never reaches here (its probe hasn't passed), and a slot that
/// stays serving across ticks doesn't re-emit.
///
/// The edge is per task. A slot still reading `Serving` from its last task, in
/// the status file or only in `last_known` (the status was cleared by a teardown
/// this loop didn't see), hasn't served this one yet.
fn record_review_serving(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: &str,
    url: Option<&str>,
    last_known: &mut Option<WorkspaceState>,
) {
    let serving_another = match load_workspace_status(&project.name, &workspace.name) {
        Ok(status) => status.and_then(|s| s.current_task).as_deref() != Some(task_id),
        // An unreadable status proves nothing, and treating it as an edge would
        // emit on every tick it stays unreadable.
        Err(_) => false,
    };
    let prior = load_prior(&project.name, &workspace.name, last_known)
        .filter(|p| !(p.state == WorkspaceState::Serving && serving_another));
    let outcome = decide(
        &workspace.name,
        Some(task_id.to_string()),
        prior,
        WorkspaceState::Serving,
        Utc::now(),
    );
    if let Err(e) = save_workspace_status(&project.name, &outcome.status) {
        tracing::warn!(workspace = %workspace.name, error = %e, "save_workspace_status (serving) failed");
    }
    if outcome.transitioned {
        if let Err(e) = append_workspace_event(
            &project.name,
            &workspace.name,
            outcome.prev_state,
            WorkspaceState::Serving,
        ) {
            tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_event (serving) failed");
        }
        emit_review_ready(project, workspace, task_id, url);
        tracing::info!(workspace = %workspace.name, task = %task_id, "review slot serving");
    }
    *last_known = Some(WorkspaceState::Serving);
}

/// Emit the `review-ready` signal for a review slot that just reached serving.
/// Best-effort: every field shelbi already knows internally (the slot's agent
/// session name, worktree path, served port/url, task title/notes) is gathered here so the
/// orchestrator doesn't reverse-engineer them. A failure to resolve the machine
/// or load the task degrades gracefully — the location payload is still worth
/// emitting, so we fall back to an empty title/notes rather than skipping the
/// signal entirely.
fn emit_review_ready(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    task_id: &str,
    url: Option<&str>,
) {
    let Some(machine) = project.machine(&workspace.machine) else {
        tracing::warn!(
            workspace = %workspace.name,
            machine = %workspace.machine,
            "review-ready: unknown machine; skipping signal",
        );
        return;
    };
    let worktree =
        crate::workspace::workspace_worktree(machine, workspace).to_string_lossy().into_owned();
    // The review slot's agent session name (`<project>/ws/<slot>`), derived from
    // the backend-neutral target the same way the session backend keys it — so
    // the orchestrator can `shelbi session snapshot` / `attach` the slot straight
    // from the event rather than rediscovering it. (The old tmux `session:window`
    // target is gone with the cutover.)
    let session = match crate::workspace::workspace_target(project, workspace) {
        Ok(addr) => crate::session_process_backend::session_name(&addr),
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, error = %e, "review-ready: session target resolution failed");
            String::new()
        }
    };
    let port = workspace.slot.and_then(|s| u16::try_from(s).ok());

    // Title + review notes come from the task body; a load failure isn't fatal
    // to the signal (location alone is actionable).
    let (title, notes) = match load_issue(project, task_id) {
        Ok(tf) => (
            tf.task.title.clone(),
            crate::workspace::review_ready_notes(&tf.body),
        ),
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "review-ready: task load failed; emitting location only");
            (String::new(), String::new())
        }
    };

    if let Err(e) = shelbi_state::append_review_ready_event(&shelbi_state::ReviewReadyEvent {
        project: &project.name,
        task_id,
        title: &title,
        workspace: &workspace.name,
        session: &session,
        worktree: &worktree,
        port,
        url,
        notes: &notes,
    }) {
        tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_review_ready_event failed");
    }
}

/// Reap a review slot whose task is resolved — no review-column task points at
/// it, the state a review → done accept (or a bounce / hand move / eviction)
/// leaves behind. Clears any lingering `.shelbi/shelbi-review-loaded` marker (so
/// the sidebar drops the phantom **Ready for Review** row), ends its editor and
/// diff sessions, stops its dev server and, on a live non-user-shell pane, kills
/// it and drops the slot's stale `status.yaml` so it returns to a clean idle. Returns `true` when
/// it took authoritative action (killed the pane, or cleared a marker) so the
/// caller skips the rest of the tick.
///
/// Marker presence is **not** required to reap: a slot that was dispatched a
/// review task but never confirmed serving — e.g. the Review agent blocked on a
/// `dialog:question` before the branch's server came up, so the poller never
/// wrote the loaded marker — leaves no marker behind, yet its agent pane is just
/// as orphaned once the task is accepted. The earlier marker gate stranded
/// exactly that pane as an `orphaned session` (the poller's dev-orphan path,
/// [`maybe_reconcile_orphaned_pane`], deliberately skips `review` slots, so
/// nothing else reclaimed it). The liveness/user-shell probe is the real guard:
/// only a live, non-user-shell agent pane is killed; a user shell (the sidebar's
/// open-idle pane) or an already-dead/unreachable slot is left alone.
///
/// A fresh load does not reach this reap, because review dispatch persists the
/// slot assignment to the local overlay (`set_fields` -> `set_task_assignment`)
/// *before* spawning the pane, and [`assigned_review_task_for`] resolves
/// ownership through that overlay — not the raw `assigned_to` in the
/// daemon-published index. That distinction is load-bearing: on a remote backend
/// the overlay write never bumps the GitHub issue's `updatedAt`, so the index can
/// still show the dev slot that handed the card off for a full refresh cycle (or
/// longer). Trusting the index alone resolved the booting slot as idle and reaped
/// it ~2s after launch; reading the overlay resolves it `Assigned` immediately,
/// so only a slot whose task was genuinely accepted or bounced (its overlay
/// marker cleared) reaches this reap.
fn maybe_reap_orphaned_review_slot(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
    marker: &std::path::Path,
) -> bool {
    // Clear any stale marker first so the Ready row drops even if the reap below
    // can't run (a probe hiccup, or a pane already gone).
    let had_marker = matches!(
        crate::workspace::read_review_loaded_marker(host, marker),
        Ok(Some(_))
    );
    if had_marker {
        if let Err(e) = crate::workspace::clear_review_loaded_marker(host, marker) {
            tracing::warn!(workspace = %workspace.name, error = %e, "clear_review_loaded_marker failed");
        }
    }
    // Its editor and diff sessions go whatever the pane's doing: the next task
    // loaded here must not find them, and a client that went away never asks.
    crate::review_session::kill_content_sessions(&project.name, &workspace.name);
    // So does its dev server: it runs in its own process group, so it outlives
    // a review agent that exited, and the kill below never runs for a dead pane.
    // A no-op when none is recorded.
    crate::workspace::stop_review_server(&project.name, &workspace.name);
    // Kill only a live, non-user-shell pane — the same guard the dev orphan
    // path uses so a user shell opened on the idle slot is never reaped. On a
    // dead / unreachable / user-shell verdict there's nothing to reap: report
    // whether the marker clear above already made this an authoritative tick.
    match crate::workspace::probe_workspace_slot(
        host,
        addr,
        crate::workspace::probe_deadline(),
    ) {
        crate::workspace::SlotProbe::Alive { user_shell: false } => {}
        crate::workspace::SlotProbe::Alive { user_shell: true }
        | crate::workspace::SlotProbe::Dead
        | crate::workspace::SlotProbe::Unreachable { .. } => return had_marker,
    }
    match crate::workspace::kill_workspace_pane(
        &project.name,
        host,
        addr,
        &workspace.name,
        KillReason::Reap,
    ) {
        Ok(()) => {
            // Drop the now-idle slot's stale status.yaml so `shelbi workspace
            // status` stops reporting the agent's last observed state (a killed
            // pane emits no further markers, so the poller could never refresh
            // it — it would stay frozen at `working`/`blocked` for hours).
            if let Err(e) = shelbi_state::clear_workspace_status(&project.name, &workspace.name) {
                tracing::warn!(workspace = %workspace.name, error = %e, "clear_workspace_status failed");
            }
            if let Err(e) = shelbi_state::append_workspace_pane_event(
                &project.name,
                &workspace.name,
                false,
                "orphaned-review-slot-reaped",
            ) {
                tracing::warn!(workspace = %workspace.name, error = %e, "append_workspace_pane_event failed");
            }
            tracing::info!(
                workspace = %workspace.name,
                "reaped orphaned review slot (task resolved); stopped its serving pane",
            );
        }
        Err(e) => {
            tracing::warn!(workspace = %workspace.name, error = %e, "reap of orphaned review slot failed");
        }
    }
    true
}

/// How long the orphaned-by-board condition must hold before the reaper asks
/// whether it is true. This only spaces the attempts out: a warm board can stay
/// wrong for longer than any wait here (a refresh can miss a change until the
/// next full read), so what closes a session is [`confirm_orphaned`].
///
/// The poller reads a remote board through the process-local cache, which
/// serves a snapshot up to [`shelbi_state::BOARD_CACHE_TTL`] old plus one
/// background refresh round trip. A cross-process `shelbi task start` moves the
/// card to `in_progress` on the backend but not in this poller's snapshot, so a
/// just-dispatched slot reads as orphaned for that whole window. Reaping inside
/// it kills the live pane mid-dispatch — the bug this guards against. The grace
/// is three full TTLs: one covers the serve-stale window before this poller
/// even kicks its refresh, the rest covers the refresh completing — including a
/// few 5s-cadence retries if the first background refresh hits a slow or
/// briefly-unreachable backend before one lands. It is comfortably longer than
/// the worst-case staleness yet short enough that a genuinely orphaned pane (a
/// real hand move-away) is still reclaimed on the order of a minute.
const ORPHAN_REAP_GRACE: Duration =
    Duration::from_secs(3 * shelbi_state::BOARD_CACHE_TTL.as_secs());

/// First retry delay after a failed orphan reap. Doubles per consecutive
/// failure up to [`ORPHAN_REAP_RETRY_MAX`], so a remote session that will not
/// die (a SIGTERM-ignoring child, a machine that answers the probe but not the
/// kill) is retried on a widening cadence instead of every poll.
const ORPHAN_REAP_RETRY_BASE: Duration = Duration::from_secs(60);

/// Ceiling on the failed-reap backoff.
const ORPHAN_REAP_RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// The orphan reaper's per-slot state, carried across ticks by the poll thread.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct OrphanReap {
    /// When this slot first read as orphaned-by-board. `None` = not currently
    /// orphaned. The grace clock behind [`ORPHAN_REAP_GRACE`].
    since: Option<Instant>,
    /// Consecutive failed attempts on the current orphan: a kill that did not
    /// take, or an issue that couldn't be read to confirm it.
    failures: u32,
    /// After a failed attempt, the earliest instant the next one may run.
    retry_at: Option<Instant>,
}

impl OrphanReap {
    /// The backoff after the `failures`-th consecutive failure (1-based).
    fn backoff(failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        ORPHAN_REAP_RETRY_BASE
            .saturating_mul(1u32 << shift)
            .min(ORPHAN_REAP_RETRY_MAX)
    }

    /// Count a failed attempt and hold the next one off. Returns the backoff.
    fn back_off(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let backoff = Self::backoff(self.failures);
        self.retry_at = Some(Instant::now() + backoff);
        backoff
    }
}

/// What reading a session's own issue says about closing the session.
#[derive(Debug)]
enum OrphanCheck {
    /// The issue isn't active on this workspace any more: the session is
    /// orphaned, on the strength of this read.
    Orphaned(shelbi_state::OrphanReapRead),
    /// The issue is active and assigned here: the board is behind.
    StillWorking,
    /// The read doesn't settle it, with why.
    Unknown(String),
}

/// Read `issue`, the one `workspace`'s session was launched on, straight from
/// its store and say whether the session is orphaned. One request on a tracker,
/// a file read for a local issue.
///
/// Anything short of an answer is [`OrphanCheck::Unknown`]: a failed read, a
/// workflow that doesn't load (its statuses' categories aren't known), and an
/// issue a tracker doesn't return, which a lost token scope or a changed board
/// filter causes as well as a deletion. Only a file board's missing issue is
/// known to be gone.
fn confirm_orphaned(project: &Project, workspace: &str, issue: &str) -> OrphanCheck {
    let index_age = project
        .issue_tracker
        .backend
        .is_remote()
        .then(|| shelbi_state::read_board_index(&project.name))
        .flatten()
        .and_then(|idx| DateTime::parse_from_rfc3339(&idx.fetched_at).ok())
        .and_then(|at| Utc::now().signed_duration_since(at).to_std().ok());
    // Taken before the read, so the age never understates.
    let asked = Instant::now();
    let found = match shelbi_state::issue_store_for_project(project).and_then(|store| store.get(issue)) {
        Ok(found) => found,
        Err(e) => return OrphanCheck::Unknown(e.to_string()),
    };
    let (status, owner, source) = match found {
        Some(tf) => {
            let owner = tf.task.assigned_to.clone();
            if owner.as_deref() == Some(workspace) {
                match task_activity(project, &tf.task) {
                    Some(true) => return OrphanCheck::StillWorking,
                    Some(false) => {}
                    None => return OrphanCheck::Unknown(format!("the workflow of issue `{issue}` doesn't load")),
                }
            }
            let source = tf.home.backend().unwrap_or(IssueTrackerBackend::FileSystem);
            (Some(tf.task.column.to_string()), owner, source)
        }
        None if project.issue_tracker.backend.is_remote() => {
            return OrphanCheck::Unknown(format!("the tracker returned no issue `{issue}`"));
        }
        None => (None, None, IssueTrackerBackend::FileSystem),
    };
    OrphanCheck::Orphaned(shelbi_state::OrphanReapRead {
        issue: issue.to_string(),
        source: source.to_string(),
        status,
        owner,
        read_age: asked.elapsed(),
        index_age,
    })
}

/// Reap a dev workspace pane orphaned by a manual board move. Fires when a
/// live, non-user-shell pane on a non-`review` workspace has no active
/// (`active`-category) task assigned to it — the state a hand move out of
/// `in_progress` (to review / todo / canceled / backlog) leaves behind, since
/// that path bypasses the ready-marker promotion ([`maybe_apply_ready_handoff`])
/// and the agent-transition marker ([`maybe_apply_transition`]) that would
/// otherwise close the pane. It also catches a workspace left orphaned by any
/// earlier path (its task since reassigned or deleted): the condition is simply
/// "a live agent slot no active task points at", the same thing
/// `shelbi workspace list` renders as `orphaned session`. Returns `true` when
/// it reaped the pane so the caller can short-circuit the tick.
///
/// This does NOT gate on there being committed work to rebase/push: teardown is
/// about the *pane*, not the branch, so a worker that produced zero commits is
/// reaped just the same.
///
/// Called only on a live pane (the caller returned on a dead one). Guards, each
/// erring toward leaving the pane alone:
///  - **`review` workspaces are skipped** — a review slot legitimately holds a
///    loaded (handoff-category) task and keeps its pane; its own serving
///    lifecycle ([`handle_review_slot`]) owns teardown.
///  - **A read failure is not "no task."** [`current_task_for`] collapses a
///    `list_tasks` error into `None`; here we read explicitly and bail on `Err`
///    so a transient FS hiccup never reaps a healthy worker.
///  - **User shells are never reaped** — the sidebar's open-idle-workspace pane
///    carries [`USER_SHELL_OPTION`]; a probe that can't tell is treated as
///    "might be one" and skipped.
///
/// Dispatch persists a task as `in_progress` + assigned *before* it spawns the
/// pane, so on a `file_system` board (a live directory read) a freshly launched
/// worker already has an active task the instant it's alive. A **remote**
/// (`github`) board does not read live: the poller reads it through the
/// process-local board cache ([`shelbi_state::BOARD_CACHE_TTL`]), and a
/// `shelbi task start` in a *separate* CLI process writes the `in_progress`
/// move to the backend without touching this long-lived poller process's
/// snapshot. So for up to one TTL (plus a refresh round trip) after a dispatch,
/// this poller's cached board still shows the just-dispatched card in its old
/// `todo`/unassigned state — the slot *looks* orphaned though its dispatch is in
/// flight. Reaping then kills the live pane out from under the dispatch (the
/// confirm-wait then sees no busy signal and aborts). We therefore debounce:
/// the orphaned-by-board condition must persist past [`ORPHAN_REAP_GRACE`]
/// before we act. `state.since` carries the grace clock across ticks; it is
/// reset whenever the condition clears.
///
/// Waiting isn't confirmation, though: a refresh can miss a change, and the
/// board then reads warm and wrong until the next full read, up to ten minutes
/// later. So the board only *suggests* an orphan. Before closing anything the
/// reaper reads the issue the session was launched on straight from its store
/// ([`confirm_orphaned`]), a read that is always newer than the launch. The
/// session stays open when that issue is still active here, when it can't be
/// read, and when the session records no issue (a user's shell). That is at
/// most one read per attempt, and attempts are at least a grace window or a
/// backoff apart.
///
/// A reap is logged (`pane_alive=false reason=orphaned-slot-reaped`, with the
/// read it relied on and how old that was) only once the kill is confirmed:
/// [`crate::workspace::kill_workspace_pane`] verifies a remote session actually
/// died. A kill that did not take logs a distinct
/// `orphan_reap=failed` line instead (never a `pane_alive=false`, which would
/// read as a death to the orchestrator and crash supervision) and backs off
/// ([`ORPHAN_REAP_RETRY_BASE`], doubling to [`ORPHAN_REAP_RETRY_MAX`]) so a
/// session that will not die is retried on a widening cadence, not every poll.
fn maybe_reconcile_orphaned_pane(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    host: &shelbi_core::Host,
    addr: &SessionTarget,
    state: &mut OrphanReap,
) -> bool {
    // Require a WARM board read: "no active task points here" may only reap when
    // it comes from a trusted read. A stale snapshot (a rate-limit park serving
    // the last board), a cold cache, or a failed read all fail this — reaping on
    // one would kill a live worker whose in_progress card the stale board simply
    // hasn't caught up to. On a non-warm read we can neither confirm nor deny the
    // orphan, so we *hold* any in-flight grace clock steady (not reset it — a
    // remote board goes briefly stale between refreshes on every cycle, and
    // resetting each time would stop the grace from ever accumulating) and bail
    // without acting. The clock is only cleared by a warm read that shows the
    // slot is no longer orphaned, below.
    let Some(tasks) = warm_board(project) else {
        return false;
    };
    if !workspace_orphaned_by_board(project, workspace, &tasks) {
        // An active task points at the slot (or the snapshot just caught up to
        // a dispatch): the slot isn't orphaned, so drop any in-flight grace
        // clock (and failed-reap backoff) and leave the pane alone.
        *state = OrphanReap::default();
        return false;
    }

    // Orphaned by the (possibly stale) cached board. Start — or continue — the
    // grace clock and bail until it elapses, so a dispatch racing a stale
    // remote-board snapshot costs no read of its own. A `file_system` board
    // reads live, so its grace window is spent against an already-authoritative
    // read; the cost is a bounded delay before a genuinely orphaned pane is
    // reclaimed, which teardown tolerates.
    let first_seen = state.since.get_or_insert_with(Instant::now);
    if first_seen.elapsed() < ORPHAN_REAP_GRACE {
        return false;
    }

    // A previous attempt on this orphan failed: hold off until its backoff
    // elapses, so a session that will not die is not re-killed (and re-logged),
    // nor an unreadable issue re-requested, every poll.
    if state.retry_at.is_some_and(|at| Instant::now() < at) {
        return false;
    }

    // Never reap a slot whose current agent pane was launched less than the
    // launch deadline ago. A dispatch that times out and rolls its card back to
    // `todo` (`shelbi issue start`) briefly leaves a live pane on a non-active
    // card, and a dispatch racing a stale remote-board snapshot reads the same;
    // reaping either kills a worker that is fine (the recurring bug). The CLI's
    // own confirm-or-teardown handles the genuine-failure case, and this
    // launch-age grace covers the overlap for as long as a launch is entitled to
    // keep settling. A slot with no stamp (an older shelbi, or a pane not
    // brought up by the dispatch path) carries no age and falls through to the
    // normal probe; session processes keep no such stamp, so today that is
    // every slot, and the read below is what protects a fresh launch. The grace
    // clock is left armed, so once the pane ages past the deadline a genuine
    // orphan is still reclaimed on a later tick.
    if let Some(age) = crate::workspace::workspace_launch_age(host, addr) {
        if age < crate::workspace::launch_timeout() {
            return false;
        }
    }

    // No active task points at this slot. One bounded probe settles both
    // questions that gate a reap: is the slot genuinely alive (the caller only
    // reaches us on a live pane, but re-probing keeps this self-contained and
    // safe if the pane died mid-tick), and is it a genuine agent pane rather
    // than the sidebar's deliberate user shell? Reap ONLY on a live,
    // non-user-shell slot; a dead / unreachable / user-shell verdict leaves it
    // untouched.
    match crate::workspace::probe_workspace_slot(
        host,
        addr,
        crate::workspace::probe_deadline(),
    ) {
        crate::workspace::SlotProbe::Alive { user_shell: false } => {}
        crate::workspace::SlotProbe::Alive { user_shell: true }
        | crate::workspace::SlotProbe::Dead
        | crate::workspace::SlotProbe::Unreachable { .. } => return false,
    }

    // Confirm it against the issue the session was launched on: the board that
    // brought us here can be warm and still be missing the dispatch. A session
    // that records no issue is a shell the user opened, never ours to close.
    let session = crate::session_process_backend::session_name(addr);
    let launched_on = || crate::job_route::live_session_task(host, &session).flatten();
    let Some(issue) = launched_on() else {
        return false;
    };
    let read = match confirm_orphaned(project, &workspace.name, &issue) {
        OrphanCheck::Orphaned(read) => read,
        OrphanCheck::StillWorking => {
            tracing::info!(
                workspace = %workspace.name,
                %issue,
                "the board shows no active issue here, but the session's own issue is active; leaving it open",
            );
            // Start over rather than ask again next poll: if the board is still
            // behind after another grace window, that earns one more read.
            *state = OrphanReap::default();
            return false;
        }
        OrphanCheck::Unknown(why) => {
            let backoff = state.back_off();
            tracing::warn!(
                workspace = %workspace.name,
                %issue,
                retry_in_secs = backoff.as_secs(),
                %why,
                "couldn't confirm that a session is orphaned; leaving it open",
            );
            return false;
        }
    };
    // The read can take a while (a slow tracker, retries). If the slot was
    // dispatched to another issue meanwhile, this is no longer the session it
    // was about.
    if launched_on().as_ref() != Some(&issue) {
        return false;
    }

    // Orphan confirmed. Close the slot and record the reap. Our own
    // `pane_alive=false reason=orphaned-slot-reaped` is the trail the
    // orchestrator (and `shelbi events tail`) sees for the freed slot.
    match crate::workspace::kill_workspace_pane(
        &project.name,
        host,
        addr,
        &workspace.name,
        KillReason::Reap,
    ) {
        Ok(()) => {
            // Drop the freed slot's stale status.yaml (a killed pane emits no
            // further markers, so the poller can't refresh it) so it returns to
            // a clean idle rather than reporting its last observed state.
            if let Err(e) = shelbi_state::clear_workspace_status(&project.name, &workspace.name) {
                tracing::warn!(workspace = %workspace.name, error = %e, "clear_workspace_status failed");
            }
            if let Err(e) = shelbi_state::append_orphan_reaped_event(&project.name, &workspace.name, &read) {
                tracing::warn!(workspace = %workspace.name, error = %e, "append_orphan_reaped_event failed");
            }
            tracing::info!(
                workspace = %workspace.name,
                "reaped orphaned dev pane (no active task assigned); slot returned to idle",
            );
            // Reaped: the slot is idle now, so clear the grace clock. A later
            // re-dispatch to this slot starts its own fresh grace window rather
            // than inheriting this one.
            *state = OrphanReap::default();
            true
        }
        Err(e) => {
            // The kill did not take (or could not be confirmed). Record it once
            // per attempt as a failure, not a death, and back off before the
            // next try. The grace clock stays armed: the slot is still orphaned.
            let backoff = state.back_off();
            if let Err(log_err) = shelbi_state::append_orphan_reap_failed_event(
                &project.name,
                &workspace.name,
                state.failures,
                backoff.as_secs(),
                &e.to_string(),
            ) {
                tracing::warn!(workspace = %workspace.name, error = %log_err, "append_orphan_reap_failed_event failed");
            }
            tracing::warn!(
                workspace = %workspace.name,
                attempt = state.failures,
                retry_in_secs = backoff.as_secs(),
                error = %e,
                "reap of orphaned dev pane failed; backing off",
            );
            false
        }
    }
}

/// Pure board-side half of [`maybe_reconcile_orphaned_pane`]: is `workspace` a
/// dev slot with no active task pointing at it? A `review`-tagged workspace is
/// never orphaned by this rule (it holds a loaded handoff-category task, and its
/// own serving lifecycle in [`handle_review_slot`] owns teardown). Split out so
/// the decision is unit-testable without touching tmux.
fn workspace_orphaned_by_board(
    project: &Project,
    workspace: &shelbi_core::WorkspaceSpec,
    tasks: &[shelbi_state::IssueFile],
) -> bool {
    if project.effective_tags(workspace).contains("review") {
        return false;
    }
    !tasks.iter().any(|tf| {
        tf.task.assigned_to.as_deref() == Some(workspace.name.as_str())
            && task_is_active(project, &tf.task)
    })
}

pub(crate) fn current_task_for(project: &Project, workspace_name: &str) -> Option<String> {
    // Only an active card counts here, so the open board (which the index is) is
    // enough — no reason to reach the terminal history.
    //
    // Read from the daemon-owned `board-index.json` (§5) via the shared helper,
    // not the backend: on a lagging daemon the poller keeps observing the slot's
    // last-known task from the published index rather than reading empty, and
    // the pane spawns no `gh api` of its own. (Unlike [`assigned_dev_task_for`]
    // this is not warmth-gated — it serves the last-known board even when
    // stale, for callers that only need a best-effort current assignment.)
    shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)
        .ok()?
        .into_issues()
        .into_iter()
        .find(|tf| {
            tf.task.assigned_to.as_deref() == Some(workspace_name)
                && task_is_active(project, &tf.task)
        })
        .map(|tf| tf.task.id)
}

/// Resolve task activity from its workflow, not from the literal
/// `in-progress` storage id. Custom workflows may call their active status
/// `coding`, `research`, or anything else. A configured workflow that cannot
/// be loaded fails closed; only the legacy implicit `default` workflow uses
/// the built-in fallback.
fn task_is_active(project: &Project, task: &shelbi_core::Issue) -> bool {
    task_activity(project, task).unwrap_or(false)
}

/// [`task_is_active`], or `None` when the issue's workflow can't be loaded, for
/// a caller that must not take "can't tell" for "not active".
fn task_activity(project: &Project, task: &shelbi_core::Issue) -> Option<bool> {
    let workflow = match shelbi_state::load_task_workflow(&project.name, project, task) {
        Ok(workflow) => workflow,
        Err(_)
            if shelbi_state::resolve_task_workflow_name(project, task)
                == shelbi_core::DEFAULT_WORKFLOW_NAME =>
        {
            default_workflow()
        }
        Err(_) => return None,
    };
    Some(workflow_status_is_active(&workflow, task.column.clone()))
}

fn workflow_status_is_active(workflow: &Workflow, column: Column) -> bool {
    let status = resolve_current_status_id(workflow, column);
    workflow
        .status(&status)
        .is_some_and(|status| status.category == StatusCategory::Active)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use shelbi_state::TurnEndWake;

    fn ts(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).unwrap()
    }

    fn ev(kind: &str, blocked: bool) -> DialogEvent {
        DialogEvent {
            kind: kind.to_string(),
            blocked,
        }
    }

    // -- review-slot resume state machine -----------------------------------

    #[test]
    fn review_resume_adopts_a_pre_existing_dead_slot() {
        // The crux of the fix: unlike SupervisionState, the very first
        // observation of a dead-but-assigned slot (a quit+restart leaves the
        // pane dead from the first sighting) must resume it, not refuse to
        // "adopt" it.
        let mut s = ReviewResumeState::default();
        let t = Instant::now();
        assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
    }

    #[test]
    fn review_resume_backs_off_then_caps_into_gave_up() {
        let mut s = ReviewResumeState::default();
        let mut t = Instant::now();

        // The slot resumes on its own MAX_RESTARTS_IN_WINDOW times, each after
        // its exponential backoff (0s, then 5s, 10s, 20s, 40s…) has elapsed.
        for n in 0..MAX_RESTARTS_IN_WINDOW {
            assert_eq!(
                s.decide_dead(t),
                ReviewResumeAction::Resume,
                "resume {n} should fire"
            );
            // Still dead a moment later — inside the backoff window → wait.
            // (Skipped once the count has reached the cap, where the next
            // evaluation gives up rather than waiting.)
            if n + 1 < MAX_RESTARTS_IN_WINDOW {
                assert_eq!(s.decide_dead(t + Duration::from_secs(1)), ReviewResumeAction::None);
            }
            t += BASE_BACKOFF * (1u32 << n) + Duration::from_secs(2);
        }
        // The next evaluation trips the cap → give up, once, then stay quiet.
        assert_eq!(s.decide_dead(t), ReviewResumeAction::GaveUp);
        assert_eq!(
            s.decide_dead(t + Duration::from_secs(1)),
            ReviewResumeAction::None
        );
    }

    #[test]
    fn review_resume_clears_history_once_the_slot_recovers() {
        let mut s = ReviewResumeState::default();
        let t0 = Instant::now();
        assert_eq!(s.decide_dead(t0), ReviewResumeAction::Resume);

        // Alive again but only briefly (before STABLE_RECOVERY) keeps history.
        s.note_alive(t0 + Duration::from_secs(1));
        assert_eq!(s.restarts.len(), 1);

        // Alive well past STABLE_RECOVERY → forget the crash history, so a
        // later unrelated death starts a fresh count and resumes at once.
        s.note_alive(t0 + STABLE_RECOVERY + Duration::from_secs(1));
        assert!(s.restarts.is_empty());
        assert_eq!(
            s.decide_dead(t0 + STABLE_RECOVERY + Duration::from_secs(2)),
            ReviewResumeAction::Resume
        );
    }

    #[test]
    fn review_resume_requires_two_consecutive_dead_observations() {
        // Hysteresis: one confirmed-dead poll is not enough to resume — the
        // streak must reach CONSECUTIVE_DEAD_BEFORE_RESUME. A single transient
        // wedged read therefore never relaunches a live slot.
        let mut s = ReviewResumeState::default();
        assert_eq!(CONSECUTIVE_DEAD_BEFORE_RESUME, 2);
        assert!(!s.observe_dead(), "first dead poll: stand down");
        assert!(s.observe_dead(), "second consecutive dead poll: proceed");
        // An alive reading breaks the streak, so the next dead poll starts over.
        s.note_alive(Instant::now());
        assert!(!s.observe_dead(), "streak reset by a live reading");
    }

    #[test]
    fn review_dispatch_in_flight_keeps_the_crash_history() {
        // The crash-loop-cap fix: the dispatch-grace latch stands the tick down
        // and breaks the dead streak, but must NOT clear the restart history —
        // otherwise a resume (whose own dispatch lines trigger the grace) would
        // launder itself out of the cap and loop forever.
        let mut s = ReviewResumeState::default();
        let t = Instant::now();
        assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
        assert_eq!(s.restarts.len(), 1);
        s.observe_dead();
        assert_eq!(s.dead_streak, 1);
        s.note_dispatch_in_flight();
        assert_eq!(s.dead_streak, 0, "in-flight breaks the confirmed-dead streak");
        assert_eq!(s.restarts.len(), 1, "but the crash history survives the grace");
    }

    #[test]
    fn review_resume_caps_without_a_full_recovery_between_resumes() {
        // A fast resume loop that never recovers past STABLE_RECOVERY still trips
        // the cap: brief in-flight ticks (as every resume produces) break the
        // dead streak but leave the crash history intact, so the resumes
        // accumulate to supervision=gave-up.
        let mut s = ReviewResumeState::default();
        let mut t = Instant::now();
        for n in 0..MAX_RESTARTS_IN_WINDOW {
            // Two confirming dead polls, then the resume fires.
            assert!(!s.observe_dead());
            assert!(s.observe_dead());
            assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume, "resume {n}");
            // The relaunch's dispatch lines land: an in-flight tick, not a real
            // recovery. It must not clear the history.
            s.note_dispatch_in_flight();
            t += BASE_BACKOFF * (1u32 << n) + Duration::from_secs(2);
        }
        assert!(!s.observe_dead());
        assert!(s.observe_dead());
        assert_eq!(s.decide_dead(t), ReviewResumeAction::GaveUp);
    }

    #[test]
    fn review_resume_stands_down_while_a_dispatch_is_in_flight() {
        // The REAL spurious-resume race on a review slot, driven end-to-end
        // through `maybe_resume_stranded_review_slots`. A review task is being
        // loaded onto `alpha`: the launch has opened its hub→pane message channel
        // (`status=message-channel`) but has NOT confirmed the pane busy yet — it
        // is still spawning the window. The stranded sweep fires in that gap and
        // probes the not-yet-live window dead (as it does on a tmux-less box).
        //
        // This is the ordering the earlier confirmation-only guard missed: the
        // confirmation it looked for does not exist during the launch gap, so the
        // sweep would fall through to `decide_dead` → Resume and relaunch a second
        // "you're being resumed" load on top of the launch in flight. The board
        // is set up as a genuinely stranded slot (a review-column task still
        // assigned to `alpha` on a warm board) so that WITHOUT an in-flight-aware
        // guard the resume fires. `recent_dispatch_active` keys off the
        // `message-channel` line (written before the pane exists), so the pass
        // latches the slot alive and stands down, emitting no `review-resume`
        // (nor a failed `review-load-failed` attempt) and recording no crash.
        //
        // Removing the guard — or narrowing it back to `status=confirmed` only —
        // makes this test fail (the sweep resumes), which is exactly the hole the
        // confirmation-only guard left open.
        let _env = crate::test_lock::acquire();
        let home = gh_guard_home("review-inflight-race");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-review-inflight-race";
        let project = gh_review_project(&work_dir, name);

        // A review-column task still pinned to the slot on a warm board: the
        // stranded scenario the guard must not resume through while a dispatch is
        // in flight. (Only read in the counterfactual where the guard is absent;
        // present here so this reproduces the real race.)
        seed_warm_index(name, vec![idx_issue("t-rev", "review", Some("alpha"))]);
        shelbi_state::set_task_assignment(name, "t-rev", Some("alpha")).unwrap();

        // The launch's FIRST dispatch line — the message channel opened before the
        // pane is spawned. No `status=confirmed` yet: the sweep races the launch.
        shelbi_state::append_dispatch_event(
            name,
            "t-rev",
            "alpha",
            "message-channel",
            "mode=hooks runner=claude",
        )
        .unwrap();

        let mut state: HashMap<String, ReviewResumeState> = HashMap::new();
        maybe_resume_stranded_review_slots(&project, &mut state);

        let log =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(
            !log.contains("status=review-resume"),
            "a slot with a dispatch in flight must not be resumed; log:\n{log}"
        );
        assert!(
            !log.contains("status=review-load-failed"),
            "the pass must stand down, not even attempt a (failing) resume; log:\n{log}"
        );
        assert!(
            state
                .get("alpha")
                .map(|s| s.restarts.is_empty())
                .unwrap_or(true),
            "standing down on an in-flight launch records no restart",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- dev-slot resume state machine --------------------------------------

    #[test]
    fn dev_resume_adopts_a_pane_dead_from_the_first_sighting() {
        // The reopen case: a dev slot dead the first time this pass looks at it
        // (never seen alive) is exactly the pane `SupervisionState` refuses to
        // adopt, so this pass must resume it.
        let mut s = DevResumeState::default();
        let t = Instant::now();
        assert!(!s.ever_alive);
        assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
    }

    #[test]
    fn dev_resume_stands_down_once_the_pane_has_been_seen_alive() {
        // After the resumed pane comes up, this pass latches `ever_alive` and
        // hands future crashes to the pane supervisor's fresh-restart path — so
        // the two never double-launch the same slot. The caller enforces the
        // hand-off by skipping `decide_dead` while `ever_alive` is set; this
        // asserts the latch that gates it.
        let mut s = DevResumeState::default();
        let t = Instant::now();
        assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
        s.note_alive(t + Duration::from_secs(1));
        assert!(s.ever_alive, "a live sighting must latch the hand-off guard");
    }

    #[test]
    fn dev_resume_stands_down_when_a_dispatch_confirmed_the_slot_this_tick() {
        // The spurious-resume race: a slot never seen alive is dispatched onto,
        // the launch confirms busy, and the very next tick the pass probes the
        // freshly launched window and (momentarily) reads it dead. Without the
        // confirmation guard this would `decide_dead` → Resume and relaunch the
        // live pane. `maybe_resume_stranded_dev_slots` calls
        // `note_alive` on a `recent_dispatch_active` hit *before* it consults
        // `ever_alive`, so the pass stands down. This asserts that ordering on
        // the state machine: a confirmation latches the hand-off guard, which
        // then gates `decide_dead` out.
        let mut s = DevResumeState::default();
        let t = Instant::now();
        // Never alive: absent the confirmation, this slot would resume now.
        assert!(!s.ever_alive);

        // A dispatch confirmed the pane busy this tick → the pass latches it.
        s.note_alive(t);
        assert!(
            s.ever_alive,
            "a dispatch confirmation must latch the slot alive",
        );

        // With `ever_alive` set the caller skips `decide_dead` entirely, so no
        // resume is issued and the crash history stays empty — nothing to age
        // out into a later spurious relaunch.
        assert!(
            s.restarts.is_empty(),
            "standing down on a confirmation records no restart",
        );
    }

    #[test]
    fn dev_resume_backs_off_then_caps_into_gave_up() {
        // Same crash-loop cap + exponential backoff as the review pass, so a
        // dev slot that can't boot stops relaunching after the cap.
        let mut s = DevResumeState::default();
        let mut t = Instant::now();
        for n in 0..MAX_RESTARTS_IN_WINDOW {
            assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume, "resume {n}");
            if n + 1 < MAX_RESTARTS_IN_WINDOW {
                assert_eq!(
                    s.decide_dead(t + Duration::from_secs(1)),
                    ReviewResumeAction::None,
                    "inside the backoff window → wait"
                );
            }
            t += BASE_BACKOFF * (1u32 << n) + Duration::from_secs(2);
        }
        assert_eq!(s.decide_dead(t), ReviewResumeAction::GaveUp);
        assert_eq!(
            s.decide_dead(t + Duration::from_secs(1)),
            ReviewResumeAction::None,
            "give-up is emitted once, then quiet"
        );
    }

    #[test]
    fn review_resume_request_relaunch_rearms_after_give_up() {
        // After the cap trips, a reopen marker's `request_relaunch` clears the
        // budget so the next dead tick resumes the slot again.
        let mut s = ReviewResumeState::default();
        let mut t = Instant::now();
        for n in 0..MAX_RESTARTS_IN_WINDOW {
            assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
            t += BASE_BACKOFF * (1u32 << n) + Duration::from_secs(2);
        }
        assert_eq!(s.decide_dead(t), ReviewResumeAction::GaveUp);
        assert_eq!(s.decide_dead(t), ReviewResumeAction::None, "stays down");
        s.request_relaunch();
        assert_eq!(
            s.decide_dead(t),
            ReviewResumeAction::Resume,
            "reopen re-arms and resumes at once"
        );
    }

    #[test]
    fn dev_resume_request_relaunch_rearms_after_give_up() {
        let mut s = DevResumeState::default();
        let mut t = Instant::now();
        for n in 0..MAX_RESTARTS_IN_WINDOW {
            assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
            t += BASE_BACKOFF * (1u32 << n) + Duration::from_secs(2);
        }
        assert_eq!(s.decide_dead(t), ReviewResumeAction::GaveUp);
        assert_eq!(s.decide_dead(t), ReviewResumeAction::None);
        s.request_relaunch();
        assert_eq!(s.decide_dead(t), ReviewResumeAction::Resume);
    }

    #[test]
    fn dev_resume_clears_history_once_the_slot_recovers() {
        let mut s = DevResumeState::default();
        let t0 = Instant::now();
        assert_eq!(s.decide_dead(t0), ReviewResumeAction::Resume);
        // Briefly alive (before STABLE_RECOVERY) keeps the history…
        s.note_alive(t0 + Duration::from_secs(1));
        assert_eq!(s.restarts.len(), 1);
        // …alive past STABLE_RECOVERY forgets it.
        s.note_alive(t0 + STABLE_RECOVERY + Duration::from_secs(1));
        assert!(s.restarts.is_empty());
    }

    /// A unique temp SHELBI_HOME for a serving test, keyed by pid+nanos.
    fn review_serving_home() -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "shelbi-review-serving-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn record_review_serving_persists_serving_state_and_dedupes() {
        // Criterion 1: a serving review slot is polled to a `serving` sub-state
        // (not "hasn't been polled"), and while it stays serving only last_seen
        // moves — the ordinary decide() dedupe, so the feed isn't spammed.
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name = "demo".into();
        project.workspaces[0].tags = vec!["review".into()];
        project.workspaces[0].slot = Some(4310);
        shelbi_state::save_project(&project).unwrap();

        let ws = project.workspaces[0].clone();
        let mut last_known = None;
        record_review_serving(&project, &ws, "t-serve", None, &mut last_known);

        let s = shelbi_state::load_workspace_status(&project.name, &ws.name)
            .unwrap()
            .expect("status.yaml written");
        assert_eq!(s.state, WorkspaceState::Serving);
        assert_eq!(s.current_task.as_deref(), Some("t-serve"));
        assert_eq!(last_known, Some(WorkspaceState::Serving));
        let first_transition = s.last_transition;

        // Same state again → not a transition; last_transition is preserved.
        record_review_serving(&project, &ws, "t-serve", None, &mut last_known);
        let s2 = shelbi_state::load_workspace_status(&project.name, &ws.name).unwrap().unwrap();
        assert_eq!(s2.state, WorkspaceState::Serving);
        assert_eq!(s2.last_transition, first_transition);

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn record_review_serving_emits_review_ready_once_on_the_serving_edge() {
        // Criterion: the review-ready signal fires exactly once — on the edge
        // into serving — and carries the task title + notes + pane/worktree/url
        // location. A second (deduped) tick emits no further review-ready line,
        // so the pending/steady-state case stays silent.
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name = "demo".into();
        project.workspaces[0].tags = vec!["review".into()];
        project.workspaces[0].slot = Some(4310);
        shelbi_state::save_project(&project).unwrap();

        // A task with an Acceptance Criteria section to distill (the column is
        // irrelevant here — the emitter reads only the title + body).
        let mut task = in_progress_task("t-serve", "alpha");
        task.title = "Fix the login redirect loop".into();
        let body = "\
Intro prose.

## Acceptance Criteria
- The redirect resolves once
- No loop on refresh
";
        shelbi_state::save_task(&project.name, &task, body).unwrap();

        let ws = project.workspaces[0].clone();
        let mut last_known = None;
        record_review_serving(
            &project,
            &ws,
            "t-serve",
            Some("http://localhost:4310"),
            &mut last_known,
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let rr: Vec<&str> = log
            .lines()
            .filter(|l| l.contains(" review-ready "))
            .collect();
        assert_eq!(rr.len(), 1, "exactly one review-ready line: {log}");
        let line = rr[0];
        assert!(line.contains(" task=t-serve "), "line: {line}");
        assert!(line.contains(" workspace=alpha "), "line: {line}");
        assert!(line.contains(" state=serving "), "line: {line}");
        // The slot's agent session name + worktree path shelbi already knows internally.
        assert!(line.contains(" session=demo/ws/alpha "), "line: {line}");
        let wt_tail = std::path::Path::new(".shelbi").join("wt").join("alpha");
        assert!(
            line.contains(" worktree=") && line.contains(&format!("{}{} ", std::path::MAIN_SEPARATOR, wt_tail.display())),
            "line: {line}"
        );
        assert!(line.contains(" port=4310 "), "line: {line}");
        assert!(line.contains(" url=http://localhost:4310 "), "line: {line}");
        assert!(line.contains("title=Fix_the_login_redirect_loop"), "line: {line}");
        assert!(
            line.contains("notes=The_redirect_resolves_once;_No_loop_on_refresh"),
            "line: {line}"
        );

        // Deduped tick: no second review-ready line.
        record_review_serving(
            &project,
            &ws,
            "t-serve",
            Some("http://localhost:4310"),
            &mut last_known,
        );
        let log2 = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert_eq!(
            log2.lines().filter(|l| l.contains(" review-ready ")).count(),
            1,
            "steady-state serving must not re-emit: {log2}"
        );

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_reap_orphaned_review_slot_clears_a_stale_marker() {
        // Criterion 5: a review slot whose task is resolved but whose
        // review-loaded marker lingers is an orphan — the marker is cleared so
        // the sidebar drops the phantom Ready row. (Pane teardown needs a live
        // tmux; here the bogus addr probes Dead, so we assert the marker clear,
        // which happens before any kill.)
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name = "demo".into();
        project.workspaces[0].tags = vec!["review".into()];
        project.workspaces[0].slot = Some(4310);
        shelbi_state::save_project(&project).unwrap();
        let ws = project.workspaces[0].clone();

        // Plant a stale review-loaded marker naming a (now-resolved) task.
        let marker_dir = work_dir.join(".shelbi");
        std::fs::create_dir_all(&marker_dir).unwrap();
        let marker = work_dir.join(".shelbi").join("shelbi-review-loaded");
        std::fs::write(&marker, "gone-task http://localhost:4310\n").unwrap();

        let host = Host::Local;
        let addr = SessionTarget::slot("shelbi-nonexistent-review-reap", "review-1");
        let acted = maybe_reap_orphaned_review_slot(&project, &ws, &host, &addr, &marker);
        assert!(acted, "a lingering marker with no assigned task must be reaped");
        assert!(!marker.exists(), "the stale marker must be cleared");

        // No marker AND a dead pane (the bogus addr probes Dead) → nothing to do.
        // (A *live* non-user-shell pane with no marker is now reaped anyway —
        // covered by `reaps_markerless_review_pane_and_clears_status`, which
        // needs a real tmux slot.)
        let again = maybe_reap_orphaned_review_slot(&project, &ws, &host, &addr, &marker);
        assert!(!again, "no marker + dead pane leaves the slot untouched");

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_dialog_event_reports_detected_kind_for_the_state_fold() {
        // Fix for the wedged poller: `poll_one` folds this return value into the
        // persisted state so a pane parked on a `dialog:question` records Blocked
        // (and keeps `last_seen` advancing) instead of returning early on a
        // markerless title and freezing status.yaml. A benign screen must report
        // no dialog so the live/title path keeps owning the state.
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        let ws = project.workspaces[0].clone();

        let question = "\
╭─── Question ──────────────────────────────────────╮
│ Which scope should this change target?            │
│ ❯ 1. Just the poller                              │
╰───────────────────────────────────────────────────╯
 Enter to select · ↑/↓ to navigate · n to add notes · Esc to cancel";

        let mut last_dialog = None;
        let mut unknown_streak = 0;
        let detected =
            maybe_emit_dialog_event(&project, &ws, Some(question), &mut last_dialog, &mut unknown_streak);
        assert_eq!(
            detected.as_deref(),
            Some("question"),
            "a question modal must be reported so poll_one can persist Blocked",
        );
        assert_eq!(last_dialog.as_deref(), Some("question"));

        // The modal clears (a plain shell prompt) → no detection; the caller
        // falls back to its live/title state resolution.
        let cleared = maybe_emit_dialog_event(
            &project,
            &ws,
            Some("➜  repo $ "),
            &mut last_dialog,
            &mut unknown_streak,
        );
        assert_eq!(cleared, None, "a benign screen reports no dialog");
        assert_eq!(last_dialog, None);

        // A capture failure (no sample) reports no fresh detection either, so the
        // title path — not a latched Blocked — owns the tick.
        let mut stuck = Some("question".to_string());
        let no_sample =
            maybe_emit_dialog_event(&project, &ws, None, &mut stuck, &mut unknown_streak);
        assert_eq!(no_sample, None, "no sample reports no fresh dialog");
        assert_eq!(stuck.as_deref(), Some("question"), "no sample leaves the stuck-state untouched");

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An OpenCode pane's asks normally arrive through Shelbi's plugin, so no
    /// screen is matched. Once the dispatch found the plugin silent (the
    /// workspace's observation is degraded), OpenCode's own "Permission
    /// required" dialog on screen reads as a blocking permission dialog.
    #[test]
    fn opencode_permission_dialog_is_read_off_the_screen_only_when_degraded() {
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.agent_runners.insert(
            "opencode".into(),
            AgentRunnerSpec {
                command: "opencode".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        project.orchestrator = OrchestratorSpec::new("opencode");
        let ws = project.workspaces[0].clone();
        let ask = "  △ Permission required\n  shell: rm -rf build\n  Allow once   Always allow   Reject";

        let (mut last, mut streak) = (None, 0);
        assert_eq!(maybe_emit_dialog_event(&project, &ws, Some(ask), &mut last, &mut streak), None);

        shelbi_state::mark_observation_degraded("demo", "alpha", "opencode-plugin-silent").unwrap();
        assert_eq!(
            maybe_emit_dialog_event(&project, &ws, Some(ask), &mut last, &mut streak).as_deref(),
            Some("permission"),
        );
        // A numbered menu with no named dialog isn't guessed at.
        let menu = "Pick one\n❯ 1. Yes\n  2. No\n";
        for _ in 0..5 {
            assert_eq!(maybe_emit_dialog_event(&project, &ws, Some(menu), &mut last, &mut streak), None);
        }

        shelbi_state::clear_observation_degraded("demo", "alpha").unwrap();
        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A runner that reports its own state over the hub (`runner-state`) is
    /// read from that report, not the pane: paused with its reason, blocked
    /// as a `dialog:<reason>` the orchestrator sees, and a report for another
    /// task ignored. No title marker exists for these panes at all.
    #[test]
    fn poll_one_prefers_the_runners_own_state_report() {
        use crate::session_backend::Liveness;
        use shelbi_state::{RunnerState, RunnerStateReport};

        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.agent_runners.insert(
            "opencode".into(),
            AgentRunnerSpec {
                command: "opencode".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        project.orchestrator = OrchestratorSpec::new("opencode");
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        let report = |state, reason: Option<&str>, task: &str| RunnerStateReport {
            state,
            reason: reason.map(str::to_string),
            until: None,
            task: Some(task.to_string()),
            at: Utc::now(),
        };
        let mut last_known = None;
        let mut last_dialog = None;
        let (mut dialog_streak, mut idle_streak, mut exited) = (0, 0, false);
        let mut tick = |last_known: &mut Option<WorkspaceState>, last_dialog: &mut Option<String>| {
            poll_one(
                &project,
                &project.workspaces[0],
                last_known,
                last_dialog,
                &mut dialog_streak,
                &mut idle_streak,
                &mut exited,
                &mut SupervisionState::default(),
                &mut LimitResumeState::default(),
                &mut OrphanReap::default(),
                &mut HashMap::new(),
            );
        };
        let state = || {
            shelbi_state::load_workspace_status("demo", "alpha")
                .unwrap()
                .map(|s| (s.state, s.current_task))
        };
        let log = || std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        crate::workspace::set_test_pane_liveness(Some(Liveness::Alive));

        // No report and no marker: the tick records nothing.
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state(), None);

        shelbi_state::write_runner_state("demo", "alpha", &report(RunnerState::Working, None, "fix-login")).unwrap();
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state(), Some((WorkspaceState::Working, Some("fix-login".into()))));

        let mut paused = report(RunnerState::Paused, Some("provider.free-limit"), "fix-login");
        paused.until = Some("2026-11-24T12:00:05Z".parse().unwrap());
        shelbi_state::write_runner_state("demo", "alpha", &paused).unwrap();
        tick(&mut last_known, &mut last_dialog);
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state().unwrap().0, WorkspaceState::Paused);
        let lines = log();
        assert_eq!(
            lines
                .matches(
                    " project=demo workspace=alpha working -> paused reason=provider.free-limit \
                     until=2026-11-24T12:00:05+00:00"
                )
                .count(),
            1,
            "one pause line, with the runner's reason; log:\n{lines}"
        );

        // Blocked on a permission ask: the same `dialog:permission` lines a
        // screen-read dialog produces, and they clear when the ask is answered.
        shelbi_state::write_runner_state("demo", "alpha", &report(RunnerState::Blocked, Some("permission"), "fix-login")).unwrap();
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state().unwrap().0, WorkspaceState::Blocked);
        assert_eq!(last_dialog.as_deref(), Some("permission"));
        assert!(log().contains("working -> blocked reason=dialog:permission"), "{}", log());
        shelbi_state::write_runner_state("demo", "alpha", &report(RunnerState::Working, None, "fix-login")).unwrap();
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state().unwrap().0, WorkspaceState::Working);
        assert_eq!(last_dialog, None);
        assert!(log().contains("blocked -> working reason=dialog:permission:cleared"), "{}", log());

        // Idle reads as awaiting input at once (no debounce on a report).
        shelbi_state::write_runner_state("demo", "alpha", &report(RunnerState::Idle, None, "fix-login")).unwrap();
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state().unwrap().0, WorkspaceState::AwaitingInput);

        // A report left by another task speaks for nothing: the state stands.
        shelbi_state::write_runner_state("demo", "alpha", &report(RunnerState::Working, None, "older-task")).unwrap();
        tick(&mut last_known, &mut last_dialog);
        assert_eq!(state().unwrap().0, WorkspaceState::AwaitingInput);

        crate::workspace::set_test_pane_liveness(None);
        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A Claude worker stopped at its weekly limit (screens recorded
    /// 2026-12-07) reads Paused with the limit and its reset on file, keeps
    /// its task, gets no Shelbi nudge while Claude continues by itself, and
    /// clears the moment the pane works again, though the old limit lines
    /// stay in its scrollback.
    #[test]
    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    fn poll_one_pauses_a_weekly_limit_and_clears_on_resume() {
        use crate::session_backend::Liveness;

        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("weekly", "alpha"), "body").unwrap();

        let rule = "─".repeat(72);
        let banner = "  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits\n\n\
∷ Usage limit reached · set to continue automatically at 11pm\n";
        let waiting = format!(
            "{banner}\n{rule}\n❯\n{rule}\n  ⚠ Usage limit reached · limit resets 11pm\n    \
Continuing automatically at 11pm · Esc to cancel · /usage-credits to continue now\n  \
⏵⏵ auto mode on (shift+tab to cycle)"
        );
        let menu = format!(
            "{banner}\n❯ /rate-limit-options\n\n{rule}\n  What do you want to do?\n\n  \
❯ 1. Stop and wait for limit to reset\n    2. Wait here, then continue automatically at 11pm\n    \
3. Add funds to continue with usage credits\n    4. Upgrade your plan\n\n  Enter to confirm · Esc to cancel"
        );
        let working = format!(
            "{banner}\n⏺ Continuing.\n\n✻ Crunching… (12s · ↓ 1.2k tokens)\n\n{rule}\n❯ \n{rule}\n  \
⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt"
        );
        let idle = format!("{banner}\n⏺ Done.\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)");

        let mut last_known = None;
        let mut last_dialog = None;
        let mut limit_resume = LimitResumeState::default();
        let (mut dialog_streak, mut idle_streak, mut exited) = (0, 0, false);
        let mut tick = |screen: &str, last_known: &mut Option<WorkspaceState>, limit_resume: &mut LimitResumeState| {
            crate::session_backend::set_test_snapshot(Some(screen));
            poll_one(
                &project,
                &project.workspaces[0],
                last_known,
                &mut last_dialog,
                &mut dialog_streak,
                &mut idle_streak,
                &mut exited,
                &mut SupervisionState::default(),
                limit_resume,
                &mut OrphanReap::default(),
                &mut HashMap::new(),
            );
        };
        let status = || shelbi_state::load_workspace_status("demo", "alpha").unwrap().unwrap();
        let log = || std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        crate::workspace::set_test_pane_liveness(Some(Liveness::Alive));

        // Waiting it out at the prompt: paused on the weekly limit, twice
        // over without a second event, and nothing scheduled to type.
        tick(&waiting, &mut last_known, &mut limit_resume);
        tick(&waiting, &mut last_known, &mut limit_resume);
        let paused = status();
        assert_eq!(paused.state, WorkspaceState::Paused);
        assert_eq!(paused.current_task.as_deref(), Some("weekly"));
        assert_eq!(
            paused.pause,
            Some(shelbi_state::PauseDetail {
                limit: Some("weekly".into()),
                resets: Some("11pm (America/New_York)".into()),
                continues_automatically: true,
            })
        );
        assert_eq!(limit_resume, LimitResumeState::Idle, "Claude continues by itself");
        assert_eq!(log().matches("-> paused reason=usage-limit").count(), 1, "{}", log());
        // The task keeps its slot and its status: still active, still here.
        let task = shelbi_state::load_task("demo", "weekly").unwrap();
        assert_eq!(task.task.assigned_to.as_deref(), Some("alpha"));
        assert_eq!(task.task.column, Column::in_progress());
        let occupancy = shelbi_state::BoardOccupancy::read(&project).unwrap();
        assert!(occupancy.of("alpha").is_busy(), "a limited slot is not free for dispatch");

        // Back to work at the reset: the old limit lines above the box don't
        // hold the pause, and the detail goes with it.
        tick(&working, &mut last_known, &mut limit_resume);
        assert_eq!(status().state, WorkspaceState::Working);
        assert_eq!(status().pause, None);
        // Its turn over, it idles at the prompt, still not limited.
        tick(&idle, &mut last_known, &mut limit_resume);
        tick(&idle, &mut last_known, &mut limit_resume);
        assert_eq!(status().state, WorkspaceState::AwaitingInput);
        assert_eq!(status().pause, None);

        // The menu form waits for a choice, so Shelbi schedules its own
        // resume at the reset; choosing to wait in place drops that schedule.
        tick(&menu, &mut last_known, &mut limit_resume);
        assert_eq!(status().state, WorkspaceState::Paused);
        assert!(!status().pause.unwrap().continues_automatically);
        assert!(matches!(limit_resume, LimitResumeState::Scheduled { .. }), "{limit_resume:?}");
        tick(&waiting, &mut last_known, &mut limit_resume);
        assert_eq!(limit_resume, LimitResumeState::Idle);
        assert!(log().contains("reason=runner-continues-automatically"), "{}", log());
        assert!(status().pause.unwrap().continues_automatically);

        crate::session_backend::set_test_snapshot(None);
        crate::workspace::set_test_pane_liveness(None);
        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_dialog_event_debounces_then_reports_an_unknown_selection_menu() {
        // An unrecognized selection menu (the Claude Code onboarding prompt) is
        // reported as `dialog:unknown` — but only after it persists across
        // `UNKNOWN_DIALOG_MIN_STREAK` polls, so a menu that flashes for one
        // sample (or an ordinary pause, which draws no menu) never fires.
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        let ws = project.workspaces[0].clone();

        // None of the curated signatures match this; only its numbered-option
        // shape does. Uses the `❯` cursor Claude Code actually renders.
        let onboarding = "\
Teach auto mode about your environment?
Auto mode works better when it knows your environment. Takes about a minute.
❯ 1. Yes
  2. Not now
  3. Don't show again";

        let mut last_dialog = None;
        let mut streak = 0;

        // First sighting: below the streak threshold, so nothing is reported yet
        // and no stuck-state is latched.
        let first = maybe_emit_dialog_event(&project, &ws, Some(onboarding), &mut last_dialog, &mut streak);
        assert_eq!(first, None, "an unknown menu is not reported on its first sample");
        assert_eq!(last_dialog, None);
        assert_eq!(streak, 1);

        // Second consecutive sighting reaches the threshold → reported.
        let second = maybe_emit_dialog_event(&project, &ws, Some(onboarding), &mut last_dialog, &mut streak);
        assert_eq!(
            second.as_deref(),
            Some("unknown"),
            "a persistent unknown menu must surface as dialog:unknown",
        );
        assert_eq!(last_dialog.as_deref(), Some("unknown"));

        // It clears when the menu goes away (a live ready input box); the streak
        // resets and a recovery is emitted.
        let cleared = maybe_emit_dialog_event(
            &project,
            &ws,
            Some("⏺ Done.\n  ? for shortcuts"),
            &mut last_dialog,
            &mut streak,
        );
        assert_eq!(cleared, None, "a ready pane clears the unknown dialog");
        assert_eq!(last_dialog, None);
        assert_eq!(streak, 0);

        // Sanity: an ordinary pause (ready input box, no menu) never even builds
        // the streak.
        let pause = maybe_emit_dialog_event(
            &project,
            &ws,
            Some("⏺ Done.\n  ? for shortcuts"),
            &mut last_dialog,
            &mut streak,
        );
        assert_eq!(pause, None);
        assert_eq!(streak, 0, "an ordinary pause must not build the unknown streak");

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn decide_dialog_emits_block_once_and_recovery_on_clear() {
        // Nothing → nothing: silent.
        let (out, next) = decide_dialog(None, None);
        assert!(out.is_empty());
        assert_eq!(next, None);

        // Newly blocked: one `blocked` line, remember the kind.
        let (out, next) = decide_dialog(None, Some("usage-limit"));
        assert_eq!(out, vec![ev("usage-limit", true)]);
        assert_eq!(next.as_deref(), Some("usage-limit"));

        // Still stuck on the SAME dialog: deduped — no event, kind retained.
        // This is the "emitted once per incident" guarantee across heartbeats.
        let (out, next) = decide_dialog(Some("usage-limit"), Some("usage-limit"));
        assert!(out.is_empty(), "same dialog must not re-emit: {out:?}");
        assert_eq!(next.as_deref(), Some("usage-limit"));

        // Cleared: one recovery line, forget the kind.
        let (out, next) = decide_dialog(Some("usage-limit"), None);
        assert_eq!(out, vec![ev("usage-limit", false)]);
        assert_eq!(next, None);
    }

    #[test]
    fn decide_dialog_rebalances_when_kind_changes_without_clearing() {
        // A trust prompt is replaced by a permission confirm with no
        // in-between clear: emit a recovery for the old kind then a block for
        // the new so the blocked/recovery stream stays balanced.
        let (out, next) = decide_dialog(Some("trust"), Some("permission"));
        assert_eq!(out, vec![ev("trust", false), ev("permission", true)]);
        assert_eq!(next.as_deref(), Some("permission"));
    }

    #[test]
    fn live_workspace_state_reads_pane_content_not_title() {
        // A busy footer means the turn is running, even if the pane title still
        // carries the stale `shelbi:idle` a prior Stop hook left behind.
        assert_eq!(
            live_workspace_state("· Booping… (10s · ↑ 2k tokens)  esc to interrupt"),
            Some(WorkspaceState::Working)
        );
        // The ready input-box footer means the worker is genuinely at the prompt.
        assert_eq!(
            live_workspace_state("> \n  shift+tab to cycle"),
            Some(WorkspaceState::AwaitingInput)
        );
        // Neither signal (startup, a modal, a mid-repaint capture) → fall back
        // to the title marker at the call site.
        assert_eq!(live_workspace_state("Do you trust the files?"), None);
    }

    /// Run a sequence of captured frames through the same classify → debounce →
    /// decide path `poll_one` takes, returning every committed transition as
    /// `(from, to)`. The prior starts at `Working` (a worker mid-turn).
    fn transitions_for(frames: &[&str]) -> Vec<(Option<WorkspaceState>, WorkspaceState)> {
        let frames: Vec<(&str, TurnEndWake)> =
            frames.iter().map(|f| (*f, TurnEndWake::default())).collect();
        transitions_with(&frames)
    }

    /// [`transitions_for`] with what the hub knows beyond the pane on each
    /// frame (a running job, an open question), folded as `poll_one` does.
    fn transitions_with(
        frames: &[(&str, TurnEndWake)],
    ) -> Vec<(Option<WorkspaceState>, WorkspaceState)> {
        let mut prior = Some(PriorState {
            state: WorkspaceState::Working,
            last_transition: Some(ts(0)),
        });
        let mut streak = 0;
        let mut edges = Vec::new();
        for (i, (frame, wake)) in frames.iter().enumerate() {
            let observed = live_workspace_state(frame)
                .expect("every frame classifies")
                .with_turn_end_wake(*wake);
            let (state, next_streak) =
                debounce_idle_edge(prior.map(|p| p.state), observed, streak);
            streak = next_streak;
            let out = decide("alpha", Some("t".into()), prior, state, ts(100 + i as i64));
            if out.transitioned {
                edges.push((out.prev_state, out.status.state));
            }
            prior = Some(PriorState {
                state: out.status.state,
                last_transition: Some(out.status.last_transition),
            });
        }
        edges
    }

    const MID_TURN: &str = "\
⏺ Bash(cargo test --workspace) running in background
· Sautéing… (6m 10s · ↓ 2.1k tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on · 1 shell";

    /// The 2026-11-03 false positive: turn over, `cargo test` still running.
    const TURN_END_BACKGROUND_SHELL: &str = "\
⏺ Committed. Waiting on the root cargo test --workspace run before rebasing and writing the marker.

✻ Sautéed for 6m 20s · done 11:32 AM · 1 shell still running

────────────────────────────────────────────────────
❯ Show me the test results when they finish
────────────────────────────────────────────────────
  Model: Opus 5.5 | Ctx: 103.9k | ⎇ jlong/panel-description-plain-text | (+0,-0)
  ⏵⏵ auto mode on · 1 shell";

    /// The job exited and Claude resumed the agent on its own.
    const RESUMED_AFTER_JOB: &str = "\
⏺ Background command \"cargo test --workspace\" completed (exit code 0)
✻ Pondering… (4s · ↓ 120 tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)";

    /// A turn that ends with nothing in flight: really waiting on a person.
    const TURN_END_NOTHING_PENDING: &str = "\
⏺ Tests pass. Rebased and wrote the marker.

✻ Sautéed for 8m 2s · done 11:40 AM

────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)";

    #[test]
    fn turn_end_with_a_background_shell_is_waiting() {
        // One `working -> waiting` edge and no `awaiting_input`: no
        // notification, no workspace-free event, however long the job runs.
        assert_eq!(
            live_workspace_state(TURN_END_BACKGROUND_SHELL),
            Some(WorkspaceState::Waiting)
        );
        let edges = transitions_for(&[
            MID_TURN,
            TURN_END_BACKGROUND_SHELL,
            TURN_END_BACKGROUND_SHELL,
            TURN_END_BACKGROUND_SHELL,
            TURN_END_BACKGROUND_SHELL,
        ]);
        assert_eq!(edges, vec![(Some(WorkspaceState::Working), WorkspaceState::Waiting)]);
    }

    #[test]
    fn background_job_exit_and_resume_does_not_flap() {
        // The job exits, Claude resumes the agent, and the agent then ends a turn
        // with nothing pending: waiting, back to working, then the real idle edge.
        let edges = transitions_for(&[
            MID_TURN,
            TURN_END_BACKGROUND_SHELL,
            TURN_END_BACKGROUND_SHELL,
            RESUMED_AFTER_JOB,
            RESUMED_AFTER_JOB,
            TURN_END_NOTHING_PENDING,
            TURN_END_NOTHING_PENDING,
        ]);
        assert_eq!(
            edges,
            vec![
                (Some(WorkspaceState::Working), WorkspaceState::Waiting),
                (Some(WorkspaceState::Waiting), WorkspaceState::Working),
                (Some(WorkspaceState::Working), WorkspaceState::AwaitingInput),
            ]
        );
    }

    const JOB: TurnEndWake = TurnEndWake { job_pending: true, question_open: false };
    const QUESTION: TurnEndWake = TurnEndWake { job_pending: false, question_open: true };
    const NOTHING: TurnEndWake = TurnEndWake { job_pending: false, question_open: false };

    #[test]
    fn turn_end_with_a_shelbi_job_running_is_waiting_then_working_when_it_reports() {
        // alpha ran `shelbi job run`, ended its turn: the pane shows a bare
        // prompt, but the job's result will wake it. Waiting, not `?`. The
        // result prompt lands and it works again; no awaiting_input edge.
        let edges = transitions_with(&[
            (MID_TURN, JOB),
            (TURN_END_NOTHING_PENDING, JOB),
            (TURN_END_NOTHING_PENDING, JOB),
            (TURN_END_NOTHING_PENDING, JOB),
            (RESUMED_AFTER_JOB, NOTHING),
        ]);
        assert_eq!(
            edges,
            vec![
                (Some(WorkspaceState::Working), WorkspaceState::Waiting),
                (Some(WorkspaceState::Waiting), WorkspaceState::Working),
            ]
        );
    }

    #[test]
    fn job_ends_and_the_worker_sits_idle_becomes_awaiting_input() {
        let edges = transitions_with(&[
            (MID_TURN, JOB),
            (TURN_END_NOTHING_PENDING, JOB),
            (TURN_END_NOTHING_PENDING, JOB),
            (TURN_END_NOTHING_PENDING, NOTHING),
            (TURN_END_NOTHING_PENDING, NOTHING),
        ]);
        assert_eq!(
            edges,
            vec![
                (Some(WorkspaceState::Working), WorkspaceState::Waiting),
                (Some(WorkspaceState::Waiting), WorkspaceState::AwaitingInput),
            ]
        );
    }

    #[test]
    fn an_open_question_is_awaiting_input_even_with_work_pending() {
        for frame in [TURN_END_NOTHING_PENDING, TURN_END_BACKGROUND_SHELL] {
            let edges = transitions_with(&[
                (MID_TURN, QUESTION),
                (frame, TurnEndWake { job_pending: true, ..QUESTION }),
                (frame, TurnEndWake { job_pending: true, ..QUESTION }),
            ]);
            assert_eq!(
                edges,
                vec![(Some(WorkspaceState::Working), WorkspaceState::AwaitingInput)],
                "frame {frame:?}"
            );
        }
    }

    #[test]
    fn a_waiting_slot_is_debounced_against_one_missed_footer() {
        // Waiting on background work; one frame misses the footer and reads as
        // a bare prompt. The next frame shows the work again: no edge.
        let edges = transitions_with(&[
            (TURN_END_BACKGROUND_SHELL, NOTHING),
            (TURN_END_BACKGROUND_SHELL, NOTHING),
            (TURN_END_NOTHING_PENDING, NOTHING),
            (TURN_END_BACKGROUND_SHELL, NOTHING),
        ]);
        assert_eq!(edges, vec![(Some(WorkspaceState::Working), WorkspaceState::Waiting)]);
    }

    #[test]
    fn a_serving_review_slot_holds_serving_while_waiting() {
        assert_eq!(fold_review_serving(WorkspaceState::Waiting, true), WorkspaceState::Serving);
        assert_eq!(fold_review_serving(WorkspaceState::Waiting, false), WorkspaceState::Waiting);
    }

    #[test]
    fn turn_end_with_nothing_pending_still_awaits_input() {
        assert_eq!(
            live_workspace_state(TURN_END_NOTHING_PENDING),
            Some(WorkspaceState::AwaitingInput)
        );
        let edges = transitions_for(&[MID_TURN, TURN_END_NOTHING_PENDING, TURN_END_NOTHING_PENDING]);
        assert_eq!(
            edges,
            vec![(Some(WorkspaceState::Working), WorkspaceState::AwaitingInput)]
        );
    }

    #[test]
    fn live_busy_clears_latched_awaiting_input() {
        // The regression: after a turn ends the pane latches `shelbi:idle`
        // (AwaitingInput) because Claude clobbers the resume edge's brief
        // `shelbi:working` title. On resume, the live busy footer — not the
        // clobbered title — drives the `awaiting_input -> working` edge so the
        // `?` badge clears.
        let prior = Some(PriorState {
            state: WorkspaceState::AwaitingInput,
            last_transition: Some(ts(50)),
        });
        let resumed = live_workspace_state("· Working… esc to interrupt").unwrap();
        let out = decide("alpha", Some("t".into()), prior, resumed, ts(200));
        assert!(out.transitioned);
        assert_eq!(out.prev_state, Some(WorkspaceState::AwaitingInput));
        assert_eq!(out.status.state, WorkspaceState::Working);
        assert_eq!(out.status.last_transition, ts(200));
    }

    #[test]
    fn live_compact_spinner_clears_latched_awaiting_input() {
        // THE MISSED REAL-WORLD EDGE (captured live 2026-08-11): current Claude
        // builds draw the input-box footer even mid-turn and drop `esc to
        // interrupt` from the compact spinner, so the resumed pane matches
        // `is_input_ready` while a turn runs. Before this fix `live_workspace_state`
        // read that as AwaitingInput and the `?` never cleared even as the worker
        // ground away. The live spinner row must drive `awaiting_input -> working`.
        let resumed_screen = "\
✻ Crunching… (2m 3s · ↓ 12.4k tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";
        let prior = Some(PriorState {
            state: WorkspaceState::AwaitingInput,
            last_transition: Some(ts(50)),
        });
        let resumed = live_workspace_state(resumed_screen)
            .expect("a live spinner row must resolve to a state");
        assert_eq!(resumed, WorkspaceState::Working);
        let out = decide("alpha", Some("t".into()), prior, resumed, ts(200));
        assert!(out.transitioned);
        assert_eq!(out.prev_state, Some(WorkspaceState::AwaitingInput));
        assert_eq!(out.status.state, WorkspaceState::Working);
        assert_eq!(out.status.last_transition, ts(200));
    }

    // An idle review agent parked at its ready summary, as `capture-pane` sees
    // it: the ready input box plus the suggested-prompt ghost text Claude Code
    // draws under the summary (`❯ open it in the browser`). No live spinner row,
    // no interrupt footer — so `is_claude_working` is false and `is_input_ready`
    // is true. This is the exact frame from the flap report (serving the
    // `review-flow-vignette` branch, idle since its ready summary).
    const IDLE_REVIEW_PANE_WITH_GHOST_TEXT: &str = "\
● Ready for review. The dev server is up on :4310; open it in the browser to
  walk the mirrored review panel.
────────────────────────────────────────────────────
❯ open it in the browser
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ? for shortcuts";

    #[test]
    fn idle_serving_review_pane_with_ghost_text_holds_serving() {
        // THE FLAP this task fixes: a loaded, serving review slot whose agent
        // sits idle at its ready prompt (with suggested-prompt ghost text) was
        // read as AwaitingInput by the generic pane observer on any tick
        // `handle_review_slot` fell through — a board blip or a probe transport
        // hiccup — flapping `serving -> awaiting_input` and bouncing back ~30s
        // later with a fresh `review-ready`.
        let observed = live_workspace_state(IDLE_REVIEW_PANE_WITH_GHOST_TEXT)
            .expect("the ready input box resolves to a live state");
        // The classifier still reads the bare idle pane as AwaitingInput…
        assert_eq!(observed, WorkspaceState::AwaitingInput);

        // …but a confirmed-serving review slot folds it back to Serving, so a
        // slot already at Serving sees no transition and emits no event.
        let folded = fold_review_serving(observed, true);
        assert_eq!(folded, WorkspaceState::Serving);
        let prior = Some(PriorState {
            state: WorkspaceState::Serving,
            last_transition: Some(ts(50)),
        });
        let out = decide("bravo", Some("t".into()), prior, folded, ts(200));
        assert!(
            !out.transitioned,
            "an idle serving review slot must not flap serving -> awaiting_input",
        );
        assert_eq!(out.status.state, WorkspaceState::Serving);
        assert_eq!(out.status.last_transition, ts(50));
    }

    #[test]
    fn fold_review_serving_only_touches_an_idle_review_slot() {
        // Folds only when the slot is a confirmed-serving review slot AND the
        // bare idle reading is what the generic observer produced.
        assert_eq!(
            fold_review_serving(WorkspaceState::AwaitingInput, true),
            WorkspaceState::Serving,
        );
        // Not a confirmed-serving review slot → untouched (a dev slot idle at
        // its prompt is genuinely AwaitingInput).
        assert_eq!(
            fold_review_serving(WorkspaceState::AwaitingInput, false),
            WorkspaceState::AwaitingInput,
        );
        // A live turn and a blocking dialog are never folded, so genuine
        // awaiting-input on a review slot (a permission prompt -> Blocked) and an
        // active turn (-> Working) still surface even while the marker is present.
        for state in [
            WorkspaceState::Working,
            WorkspaceState::Blocked,
            WorkspaceState::Serving,
        ] {
            assert_eq!(fold_review_serving(state, true), state);
        }
    }

    #[test]
    fn idle_debounce_absorbs_a_single_mis_sampled_mid_turn_frame() {
        // THE REGRESSION (captured live 2026-09-18 on alpha/bravo/golf): current
        // Claude draws the input-box footer even mid-turn, so `is_input_ready`
        // stays true for a whole turn and the live spinner row is the sole busy
        // discriminator. A lone mid-repaint capture that misses the spinner row
        // flips a busy pane to AwaitingInput for exactly one poll, and `decide`
        // logs a spurious `working -> awaiting_input` edge (a documented
        // workspace-free signal). The debounce must hold `Working` on that frame.
        //
        // Feed a sequence of captures for a multi-minute turn: spinner, spinner,
        // one dropped-spinner frame (input box only), spinner. Only the third
        // frame reads idle, and it must be absorbed.
        let spinner = "\
✻ Deliberating… (12m 25s · ↓ 30.8k tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";
        // Mid-repaint: the spinner row hasn't been drawn yet, only the input box.
        let dropped_spinner = "\
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

        let frames = [spinner, spinner, dropped_spinner, spinner];
        let mut prior: Option<WorkspaceState> = None;
        let mut streak = 0u32;
        let mut t = 0i64;
        for frame in frames {
            let observed = live_workspace_state(frame)
                .expect("every frame here carries a live busy or ready signal");
            let (state, next_streak) = debounce_idle_edge(prior, observed, streak);
            streak = next_streak;
            let prior_st = prior.map(|s| PriorState {
                state: s,
                last_transition: Some(ts(t)),
            });
            let out = decide("alpha", Some("task-1".into()), prior_st, state, ts(t));
            assert!(
                !(prior == Some(WorkspaceState::Working)
                    && out.status.state == WorkspaceState::AwaitingInput),
                "a single mis-sampled mid-turn frame must not emit working -> awaiting_input",
            );
            prior = Some(out.status.state);
            t += 100;
        }
        // The pane never left Working across the whole turn.
        assert_eq!(prior, Some(WorkspaceState::Working));
    }

    #[test]
    fn idle_debounce_commits_a_real_turn_end_one_poll_later() {
        // A genuine turn-end shows the ready input box with no spinner row on
        // consecutive polls. The first idle sample is held (a possible one-frame
        // miss), the second commits `awaiting_input` — one interval later at
        // most, so the badge still clears and a real dialog/prompt is not
        // starved. This is the "stays fast when it is real" half of the spec.
        let mut prior = Some(WorkspaceState::Working);
        let mut streak = 0u32;

        // Poll 1: first idle observation is debounced — held at Working.
        let (s1, streak1) = debounce_idle_edge(prior, WorkspaceState::AwaitingInput, streak);
        assert_eq!(s1, WorkspaceState::Working);
        assert_eq!(streak1, 1);
        streak = streak1;
        prior = Some(s1);

        // Poll 2: the idle observation persisted — commit AwaitingInput.
        let (s2, streak2) = debounce_idle_edge(prior, WorkspaceState::AwaitingInput, streak);
        assert_eq!(s2, WorkspaceState::AwaitingInput);
        assert_eq!(streak2, 0, "the streak resets once the edge commits");
        let prior_st = prior.map(|s| PriorState {
            state: s,
            last_transition: Some(ts(50)),
        });
        let out = decide("alpha", Some("task-1".into()), prior_st, s2, ts(200));
        assert!(out.transitioned);
        assert_eq!(out.status.state, WorkspaceState::AwaitingInput);
    }

    #[test]
    fn idle_debounce_leaves_non_idle_edges_immediate() {
        // The dwell is scoped to the false-idle direction only. A recovery edge
        // (AwaitingInput -> Working) and the first sighting both commit at once,
        // and any streak carried in is cleared.
        let (state, streak) = debounce_idle_edge(
            Some(WorkspaceState::AwaitingInput),
            WorkspaceState::Working,
            1,
        );
        assert_eq!(state, WorkspaceState::Working);
        assert_eq!(streak, 0);

        let (state, streak) = debounce_idle_edge(None, WorkspaceState::AwaitingInput, 0);
        assert_eq!(
            state,
            WorkspaceState::AwaitingInput,
            "first sighting is not a working -> awaiting_input edge",
        );
        assert_eq!(streak, 0);

        // A busy frame between two idle samples resets the count, so a later
        // one-frame miss is fully re-debounced rather than committing early.
        let (_, streak) = debounce_idle_edge(
            Some(WorkspaceState::Working),
            WorkspaceState::AwaitingInput,
            0,
        );
        assert_eq!(streak, 1);
        let (state, streak) =
            debounce_idle_edge(Some(WorkspaceState::Working), WorkspaceState::Working, streak);
        assert_eq!(state, WorkspaceState::Working);
        assert_eq!(streak, 0);
    }

    #[test]
    fn live_context_tip_row_under_spinner_reads_working() {
        // THE REGRESSION (captured live 2026-09-08 on golf): a large-context
        // pane draws its context-pressure tip row (`⎿  Tip: …`) between the
        // spinner and the input box. The last-non-empty scan landed on the tip,
        // not the spinner, so the sidebar read a hard-working slot as
        // AwaitingInput for its whole turn. The tip-tolerant spinner scan must
        // classify this as Working.
        let screen = "\
· Metamorphosing… (45m 35s · ↓ 154.6k tokens · thinking with high effort)
  ⎿  Tip: Use /clear to start fresh when switching topics and free up context
────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────
  Model: Opus 4.8 | Ctx: 338.6k | ⎇ jlong/gh-cache-p0 | (+767,-93)";
        assert_eq!(
            live_workspace_state(screen),
            Some(WorkspaceState::Working)
        );

        // A completed `⏺` turn followed by the same tip row is still idle:
        // skipping the tip row must not promote the finished-turn row.
        let done = "\
⏺ Done. (1m 4s · 12.0k tokens)
  ⎿  Tip: Use /clear to start fresh when switching topics and free up context
────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────
  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents";
        assert_eq!(
            live_workspace_state(done),
            Some(WorkspaceState::AwaitingInput)
        );
    }

    #[test]
    fn first_observation_is_a_transition_from_none() {
        let out = decide("alpha", None, None, WorkspaceState::Working, ts(100));
        assert!(out.transitioned);
        assert!(out.prev_state.is_none());
        assert_eq!(out.status.state, WorkspaceState::Working);
        assert_eq!(out.status.last_transition, ts(100));
        assert_eq!(out.status.last_seen, ts(100));
    }

    #[test]
    fn same_state_observation_bumps_last_seen_only() {
        // Prior state already on disk from an earlier transition. Same
        // marker on the next poll: keep `last_transition` put, bump
        // `last_seen` to now.
        let prior = Some(PriorState {
            state: WorkspaceState::Working,
            last_transition: Some(ts(50)),
        });
        let out = decide("alpha", None, prior, WorkspaceState::Working, ts(120));
        assert!(!out.transitioned);
        assert_eq!(out.status.last_transition, ts(50));
        assert_eq!(out.status.last_seen, ts(120));
    }

    #[test]
    fn state_change_records_previous_and_resets_transition() {
        // Working → AwaitingInput → Blocked.
        let prior = Some(PriorState {
            state: WorkspaceState::Working,
            last_transition: Some(ts(50)),
        });
        let out = decide(
            "alpha",
            Some("task-1".into()),
            prior,
            WorkspaceState::AwaitingInput,
            ts(200),
        );
        assert!(out.transitioned);
        assert_eq!(out.prev_state, Some(WorkspaceState::Working));
        assert_eq!(out.status.state, WorkspaceState::AwaitingInput);
        assert_eq!(out.status.last_transition, ts(200));
        assert_eq!(out.status.current_task.as_deref(), Some("task-1"));
    }

    #[test]
    fn usage_limit_pause_transitions_and_clears_via_decide() {
        // Into the stall: Working -> Paused is a transition (the poller emits
        // the `-> paused reason=usage-limit` line on this edge).
        let prior = Some(PriorState {
            state: WorkspaceState::Working,
            last_transition: Some(ts(50)),
        });
        let paused = decide(
            "alpha",
            Some("t".into()),
            prior,
            WorkspaceState::Paused,
            ts(100),
        );
        assert!(paused.transitioned);
        assert_eq!(paused.prev_state, Some(WorkspaceState::Working));
        assert_eq!(paused.status.state, WorkspaceState::Paused);
        assert_eq!(paused.status.last_transition, ts(100));

        // Still stalled: Paused -> Paused is deduped (only last_seen moves), so
        // a long limit produces exactly one event per incident.
        let still = Some(PriorState {
            state: WorkspaceState::Paused,
            last_transition: Some(ts(100)),
        });
        let out = decide(
            "alpha",
            Some("t".into()),
            still,
            WorkspaceState::Paused,
            ts(160),
        );
        assert!(!out.transitioned);
        assert_eq!(out.status.last_transition, ts(100));
        assert_eq!(out.status.last_seen, ts(160));

        // Resume: the limit lifts, the live marker reads working again, and
        // Paused -> Working transitions — this is the clear-on-resume edge the
        // title path emits (`paused -> working`) so the ✋ badge reverts.
        let resumed = decide(
            "alpha",
            Some("t".into()),
            still,
            WorkspaceState::Working,
            ts(200),
        );
        assert!(resumed.transitioned);
        assert_eq!(resumed.prev_state, Some(WorkspaceState::Paused));
        assert_eq!(resumed.status.state, WorkspaceState::Working);
        assert_eq!(resumed.status.last_transition, ts(200));
    }

    #[test]
    fn workflow_status_activity_uses_custom_status_category() {
        let mut workflow = default_workflow();
        let active = workflow
            .statuses
            .iter_mut()
            .find(|status| status.category == StatusCategory::Active)
            .unwrap();
        active.id = "coding".into();

        assert!(workflow_status_is_active(
            &workflow,
            Column::from_status_id("coding")
        ));
        assert!(!workflow_status_is_active(
            &workflow,
            Column::from_status_id("review")
        ));
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn limit_resume_schedules_once_then_attempts_at_due_with_backoff() {
        // The observed incident: alpha stalled at 02:28 UTC on a banner whose
        // reset ("2:20am America/New_York") is 06:20 UTC later that morning.
        let now = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let reset = Utc.with_ymd_and_hms(2026, 7, 11, 6, 20, 0).unwrap();
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit-2:20".into(),
            reset_hint: Some("2:20am (America/New_York)".into()),
        };
        let mut state = LimitResumeState::default();

        // First stall tick: schedule at reset + grace, emit once.
        let due = reset + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
        assert_eq!(
            advance_limit_resume(&mut state, &incident, now, now, true),
            LimitResumeAction::Scheduled { due },
        );
        // Subsequent ticks on the same banner before due: silent — no
        // re-schedule spam and, crucially, no re-parse (which would roll the
        // occurrence to tomorrow once the time passes).
        assert_eq!(
            advance_limit_resume(
                &mut state,
                &incident,
                now,
                now + chrono::Duration::minutes(5),
                true,
            ),
            LimitResumeAction::None,
        );
        // Due passes and the banner is still up: attempt the nudge.
        let tick = due + chrono::Duration::seconds(5);
        assert_eq!(
            advance_limit_resume(&mut state, &incident, now, tick, true),
            LimitResumeAction::Attempt {
                incident: incident.clone()
            },
        );
        // Right after a (failed) attempt: backed off, not hammering.
        assert_eq!(
            advance_limit_resume(
                &mut state,
                &incident,
                now,
                tick + chrono::Duration::seconds(10),
                true,
            ),
            LimitResumeAction::None,
        );
        // Retries fire on the backoff cadence until the cap…
        let mut tick = tick;
        for _ in 1..LIMIT_RESUME_MAX_ATTEMPTS {
            tick += chrono::Duration::seconds(LIMIT_RESUME_RETRY_SECS + 5);
            assert_eq!(
                advance_limit_resume(&mut state, &incident, now, tick, true),
                LimitResumeAction::Attempt {
                    incident: incident.clone()
                },
            );
        }
        // …then the banner is handed to a human, once, and goes quiet.
        tick += chrono::Duration::seconds(LIMIT_RESUME_RETRY_SECS + 5);
        assert_eq!(
            advance_limit_resume(&mut state, &incident, now, tick, true),
            LimitResumeAction::NeedsHuman {
                reason: "resume-attempts-exhausted"
            },
        );
        assert_eq!(
            advance_limit_resume(
                &mut state,
                &incident,
                now,
                tick + chrono::Duration::minutes(10),
                true,
            ),
            LimitResumeAction::None,
        );
    }

    #[test]
    fn limit_resume_unparseable_banner_warns_once_never_guesses() {
        let now = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let mut state = LimitResumeState::default();
        let invalid_zone = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "bad-zone".into(),
            reset_hint: Some("7:20am (ET)".into()),
        };

        // A zone we can't resolve must not drive a wrong-time resume.
        assert_eq!(
            advance_limit_resume(&mut state, &invalid_zone, now, now, true),
            LimitResumeAction::NeedsHuman {
                reason: "unparseable-reset"
            },
        );
        // Same banner keeps quiet — one warning per incident.
        assert_eq!(
            advance_limit_resume(&mut state, &invalid_zone, now, now, true),
            LimitResumeAction::None,
        );
        // A banner with no reset wording at all takes the same path.
        let mut state = LimitResumeState::default();
        let no_hint = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "no-hint".into(),
            reset_hint: None,
        };
        assert_eq!(
            advance_limit_resume(&mut state, &no_hint, now, now, true),
            LimitResumeAction::NeedsHuman {
                reason: "unparseable-reset"
            },
        );
        assert_eq!(
            advance_limit_resume(&mut state, &no_hint, now, now, true),
            LimitResumeAction::None
        );
    }

    #[test]
    fn limit_resume_remote_banner_without_timezone_needs_human() {
        let now = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "remote-no-zone".into(),
            reset_hint: Some("7:20am".into()),
        };
        let mut state = LimitResumeState::default();
        assert_eq!(
            advance_limit_resume(&mut state, &incident, now, now, false),
            LimitResumeAction::NeedsHuman {
                reason: "missing-timezone-remote"
            },
        );
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn limit_resume_restart_rebuilds_due_from_persisted_stall_time() {
        let stalled_at = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let restarted_at = Utc.with_ymd_and_hms(2026, 7, 11, 10, 30, 0).unwrap();
        let due = Utc.with_ymd_and_hms(2026, 7, 11, 6, 20, 0).unwrap()
            + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit-2:20".into(),
            reset_hint: Some("2:20am (America/New_York)".into()),
        };
        let mut state = LimitResumeState::default();

        assert_eq!(
            advance_limit_resume(&mut state, &incident, stalled_at, restarted_at, true),
            LimitResumeAction::Scheduled { due },
        );
        assert_eq!(
            advance_limit_resume(&mut state, &incident, stalled_at, restarted_at, true),
            LimitResumeAction::Attempt {
                incident: incident.clone()
            },
        );
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn limit_resume_dated_reset_waits_for_its_date_and_survives_a_restart() {
        let stalled_at = Utc.with_ymd_and_hms(2026, 12, 27, 19, 17, 0).unwrap();
        let due = Utc.with_ymd_and_hms(2026, 12, 29, 4, 0, 0).unwrap()
            + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "weekly-limit-dec-28".into(),
            reset_hint: Some("Dec 28 at 11pm (America/New_York)".into()),
        };
        let attempt = LimitResumeAction::Attempt {
            incident: incident.clone(),
        };
        let mut state = LimitResumeState::default();
        let mut tick = |now| advance_limit_resume(&mut state, &incident, stalled_at, now, false);
        assert_eq!(tick(stalled_at), LimitResumeAction::Scheduled { due });
        // 11pm on the 27th is not the reset.
        assert_eq!(tick(due - chrono::Duration::days(1)), LimitResumeAction::None);
        assert_eq!(tick(due), attempt);

        // A hub that comes back days after the reset resumes at once.
        let restarted_at = due + chrono::Duration::days(3);
        let mut state = LimitResumeState::default();
        let mut tick = |now| advance_limit_resume(&mut state, &incident, stalled_at, now, false);
        assert_eq!(tick(restarted_at), LimitResumeAction::Scheduled { due });
        assert_eq!(tick(restarted_at), attempt);
    }

    #[test]
    fn limit_resume_uncertain_dated_reset_needs_human() {
        let now = Utc.with_ymd_and_hms(2026, 12, 27, 19, 17, 0).unwrap();
        for hint in [
            "Feb 30 at 11pm (America/New_York)",
            "Dec 28 at 11pm (ET)",
            "Dec 28 at 11pm or later (America/New_York)",
        ] {
            let incident = LimitResumeIncident {
                task_id: "task-a".into(),
                banner: hint.into(),
                reset_hint: Some(hint.into()),
            };
            assert_eq!(
                advance_limit_resume(&mut LimitResumeState::default(), &incident, now, now, true),
                LimitResumeAction::NeedsHuman {
                    reason: "unparseable-reset"
                },
                "{hint}"
            );
        }
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn limit_resume_fresh_banner_restarts_the_cycle() {
        // Worker resumed, worked, and hit the NEXT window: the new banner
        // carries a different reset time and must re-schedule from scratch —
        // even from the needs-human latch.
        let now = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let old = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "bad-zone".into(),
            reset_hint: Some("7:20am (ET)".into()),
        };
        let mut state = LimitResumeState::NeedsHuman { incident: old };
        let current = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit-7:20".into(),
            reset_hint: Some("7:20am (America/New_York)".into()),
        };
        let due = Utc.with_ymd_and_hms(2026, 7, 11, 11, 20, 0).unwrap()
            + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS);
        assert_eq!(
            advance_limit_resume(&mut state, &current, now, now, true),
            LimitResumeAction::Scheduled { due },
        );
        // And a different hint while Scheduled also re-schedules (the stall
        // rolled to a new window before the old due fired).
        let next = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit-11:20".into(),
            reset_hint: Some("11:20am (America/New_York)".into()),
        };
        assert_eq!(
            advance_limit_resume(&mut state, &next, now, now, true),
            LimitResumeAction::Scheduled {
                due: Utc.with_ymd_and_hms(2026, 7, 11, 15, 20, 0).unwrap()
                    + chrono::Duration::seconds(LIMIT_RESUME_GRACE_SECS)
            },
        );
    }

    #[test]
    fn limit_resume_needs_human_survives_banner_free_ticks_until_live_recovery() {
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit-7:20".into(),
            reset_hint: Some("7:20am (America/New_York)".into()),
        };
        let mut uncertain = LimitResumeState::NeedsHuman {
            incident: incident.clone(),
        };
        assert_eq!(
            advance_limit_resume_without_banner(&mut uncertain, false),
            None
        );
        assert!(matches!(uncertain, LimitResumeState::NeedsHuman { .. }));

        // A human resumed before the scheduled due tick. Invalidating the
        // unfired schedule is what prevents its later prompt from duplicating
        // that manual recovery.
        let mut unfired = LimitResumeState::Scheduled {
            incident: incident.clone(),
            due: Utc::now() + chrono::Duration::minutes(5),
            attempts: 0,
        };
        assert_eq!(
            advance_limit_resume_without_banner(&mut unfired, false),
            None
        );
        assert_eq!(unfired, LimitResumeState::Idle);

        // The exact modal was present when the safe retry outcome returned,
        // then disappeared before the next heartbeat. Surface that ambiguity
        // once and retain it rather than silently becoming Idle.
        let mut attempted = LimitResumeState::Scheduled {
            incident,
            due: Utc::now(),
            attempts: 1,
        };
        assert_eq!(
            advance_limit_resume_without_banner(&mut attempted, false),
            Some("banner-gone-after-retryable-attempt")
        );
        assert!(matches!(attempted, LimitResumeState::NeedsHuman { .. }));
        assert_eq!(
            advance_limit_resume_without_banner(&mut attempted, false),
            None
        );

        advance_limit_resume_without_banner(&mut attempted, true);
        assert_eq!(attempted, LimitResumeState::Idle);
    }

    #[test]
    fn limit_resume_schedule_caps_slow_polling_and_wakes_at_due_time() {
        let now = Utc.with_ymd_and_hms(2026, 7, 11, 6, 0, 0).unwrap();
        let configured = Duration::from_secs(10 * 60);
        let incident = LimitResumeIncident {
            task_id: "task-a".into(),
            banner: "session-limit".into(),
            reset_hint: Some("2:20am (America/New_York)".into()),
        };
        let scheduled = |due| LimitResumeState::Scheduled {
            incident: incident.clone(),
            due,
            attempts: 0,
        };

        assert_eq!(
            limit_resume_sleep_interval(
                &scheduled(now + chrono::Duration::minutes(5)),
                configured,
                now,
            ),
            LIMIT_RESUME_MAX_POLL_SLEEP
        );
        assert_eq!(
            limit_resume_sleep_interval(
                &scheduled(now + chrono::Duration::seconds(10)),
                configured,
                now,
            ),
            Duration::from_secs(10)
        );
        assert_eq!(
            limit_resume_sleep_interval(
                &scheduled(now - chrono::Duration::seconds(1)),
                configured,
                now,
            ),
            Duration::from_secs(1)
        );
        assert_eq!(
            limit_resume_sleep_interval(&LimitResumeState::Idle, configured, now),
            configured
        );
    }

    use shelbi_core::{
        AgentRunnerSpec, Host, Machine, MachineKind, OrchestratorSpec, Issue,
        WorkspaceSpec,
    };
    use std::collections::BTreeMap;

    /// A local-machine project with a single workspace whose worktree lives
    /// under `work_dir`, so the marker path is a real writable local file.
    fn local_project(work_dir: &std::path::Path) -> Project {
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "demo".into(),
            label: None,
            display_name: None,
            repo: "git@example:demo.git".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: work_dir.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "alpha".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: shelbi_core::ZenConfig::default(),
            heartbeat: shelbi_core::HeartbeatConfig::default(),
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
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

    #[test]
    fn low_disk_free_bytes_warns_under_threshold_and_is_quiet_above() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let dir = std::env::temp_dir();

        // Threshold logic, checked deterministically with an *injected* probe
        // returning a fixed free count — never a second live read of a real
        // volume that another process could change between the two reads (the
        // old flake: `left: Some(88282615808), right: Some(88282619904)`, a
        // 4 KiB write landing between them).
        let mut p = local_project(&dir);

        // Free below the threshold → warn, reporting exactly the probed bytes.
        p.disk.low_free_gib = Some(100);
        assert_eq!(low_disk_free_bytes_with(&p, |_| Some(GIB)), Some(GIB));

        // Free above the threshold → quiet.
        p.disk.low_free_gib = Some(1);
        assert_eq!(low_disk_free_bytes_with(&p, |_| Some(50 * GIB)), None);

        // Free exactly at the threshold → quiet (the comparison is strict `<`).
        let at = p.disk.low_free_bytes();
        assert_eq!(low_disk_free_bytes_with(&p, |_| Some(at)), None);

        // An unprobeable volume → quiet.
        assert_eq!(low_disk_free_bytes_with(&p, |_| None), None);

        // Smoke the real probe against live thresholds, with no exact-value
        // race: a threshold far above any real volume warns (`is_some`), and a
        // 1 GiB threshold on a host with far more free stays quiet (`None`).
        let mut warn = local_project(&dir);
        warn.disk.low_free_gib = Some(1_000_000); // ~1 PiB, above any real volume
        assert!(low_disk_free_bytes(&warn).is_some());

        if shelbi_state::disk::free_space_bytes(&dir).is_some_and(|f| f > GIB) {
            let mut quiet = local_project(&dir);
            quiet.disk.low_free_gib = Some(1);
            assert_eq!(low_disk_free_bytes(&quiet), None);
        }
    }

    #[test]
    fn low_disk_free_bytes_is_none_without_a_local_machine() {
        let dir = std::env::temp_dir();
        let mut p = local_project(&dir);
        p.machines.clear();
        assert_eq!(low_disk_free_bytes(&p), None);
    }

    // --- freshness-guard tests: no destructive action on a stale/failed board ---
    //
    // These drive the two poller reaper inputs — `assigned_review_task_for` (the
    // review-slot reaper/resume) and `warm_board` (the dev orphan reaper) —
    // against a `github` board via the injectable fake `gh` runner. A cold or
    // failed read must resolve to "unknown" / `None` so no reap or history-drop
    // fires; a warm read must resolve to a definite answer so the paths still act
    // normally. A `file_system` board is always warm, so it is unaffected.

    /// A `github`-backed project named `name` with a review workspace, persisted
    /// to disk (so `issue_store_for` reads it back) and returned for the in-memory
    /// half a reaper input needs.
    fn gh_review_project(work_dir: &std::path::Path, name: &str) -> Project {
        let mut project = local_project(work_dir);
        project.name = name.into();
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        project.workspaces[0].tags = vec!["review".into()];
        shelbi_state::save_project(&project).unwrap();
        project
    }

    fn gh_guard_home(tag: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "shb-gh-guard-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    /// An index `IssueFile` for `id` in `column`, with the assignment overlay
    /// already folded in (as the daemon's `list_open` does), so the poller's
    /// board reads carry the owning workspace. Bypasses the backend entirely —
    /// the whole point of the §5 switch is that these functions read the file.
    fn idx_issue(id: &str, column: &str, assigned: Option<&str>) -> shelbi_state::IssueFile {
        let now = Utc::now();
        let task = Issue {
            id: id.into(),
            title: id.into(),
            column: Column::from_status_id(column),
            priority: 0,
            assigned_to: assigned.map(str::to_string),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        };
        shelbi_state::IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    /// Publish a fresh (warm) board index for `name`, as the daemon would.
    fn seed_warm_index(name: &str, board: Vec<shelbi_state::IssueFile>) {
        let mut idx = shelbi_state::BoardIndex::fresh(board);
        // Stamp the identity the `github`-backed test project (`owner/repo`)
        // reads validate against, so the index reads Warm rather than being
        // treated as another repository's board.
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index(name, &idx).unwrap();
    }

    /// Publish a **stale**-flagged index for `name` — the "not warm" state a
    /// lagging/rate-limited daemon leaves behind (a failed refresh carrying the
    /// previous board forward). `warm_board` and the assigned-task gates must
    /// refuse to act on it.
    fn seed_stale_index(name: &str) {
        let fetched_at = chrono::Utc::now().to_rfc3339();
        let idx = shelbi_state::BoardIndex {
            settings: Default::default(),
            board: vec![idx_issue("t", "review", Some("alpha"))],
            numbers: std::collections::BTreeMap::new(),
            last_cold_read: Some(fetched_at.clone()),
            fetched_at,
            stale: true,
            remaining: None,
            reset: None,
            rest_fallback: false,
            // No recorded cadence: freshness falls back to the configured interval,
            // but this index is explicitly flagged stale so age never matters here.
            interval_secs: None,
            // Stamp the matching identity so this reads as genuinely Stale (the
            // state under test), not Cold-by-identity-mismatch.
            repo: Some(shelbi_state::github_board_repo("owner/repo")),
            schema_version: shelbi_state::BOARD_INDEX_SCHEMA_VERSION,
            viewer_login: None,
            rules_fingerprint: None,
            matched: Default::default(),
            held: Default::default(),
            left: Default::default(),
            rule_notices: Vec::new(),
            rules: Vec::new(),
            rules_resolution: None,
            facts: Default::default(),
            read_strategy: None,
            shared_ids: Default::default(),
        };
        shelbi_state::write_board_index(name, &idx).unwrap();
    }

    #[test]
    fn assigned_review_task_for_is_unknown_on_a_cold_or_failed_board() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("art-cold");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = gh_review_project(&work_dir, "ghguard-art-cold");
        // A stale index (a lagging daemon) is not a trustworthy read → Unknown,
        // so the reaper/resume takes no destructive action this tick. (A cold
        // index — none published — behaves the same via `warm_board`.)
        seed_stale_index("ghguard-art-cold");

        assert!(
            matches!(
                assigned_review_task_for(&project, "alpha"),
                AssignedReviewTask::Unknown
            ),
            "a stale/cold board must resolve to Unknown, never a false None"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn assigned_review_task_for_resolves_definitely_on_a_warm_board() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("art-warm");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-art-warm";
        let project = gh_review_project(&work_dir, name);
        // A review-column issue assigned to `alpha`, published to the daemon-owned
        // index — the file the function now reads (no backend touch). On a remote
        // backend the index's `assigned_to` is a fold of the local overlay, so a
        // steady-state board carries the matching overlay marker too; write it so
        // the fixture matches how a real published board looks.
        seed_warm_index(name, vec![idx_issue("t", "review", Some("alpha"))]);
        shelbi_state::set_task_assignment(name, "t", Some("alpha")).unwrap();

        match assigned_review_task_for(&project, "alpha") {
            AssignedReviewTask::Assigned(id) => assert_eq!(id, "t"),
            AssignedReviewTask::None => panic!("expected Assigned(t) on a warm board, got None"),
            AssignedReviewTask::Unknown => {
                panic!("expected Assigned(t) on a warm board, got Unknown")
            }
        }
        // A workspace with no review task points at it resolves to a definite
        // None on the same warm read — not Unknown.
        assert!(
            matches!(
                assigned_review_task_for(&project, "not-a-slot"),
                AssignedReviewTask::None
            ),
            "a warm board with no match must be a definite None"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn assigned_review_task_for_prefers_the_overlay_over_a_stale_index_owner() {
        // The bug this fixes: loading a handed-off card onto a review slot from
        // the sidebar wrote the slot assignment only to the local overlay, but
        // the daemon-published index still carried the dev slot that handed the
        // card off (an overlay write never bumps a GitHub `updatedAt`, so it
        // never rides a delta tick). Reading only the index resolved the booting
        // review slot as idle and the reaper killed its pane. Resolving through
        // the overlay — as `issue show` does — must report the review slot.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("art-overlay");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-art-overlay";
        let project = gh_review_project(&work_dir, name);

        // The index still shows the card in review, owned by the dev slot
        // `alpha` that handed it off — the exact stale-owner state seen live.
        seed_warm_index(name, vec![idx_issue("t", "review", Some("alpha"))]);
        // The review load wrote the slot assignment to the overlay before
        // spawning the pane.
        shelbi_state::set_task_assignment(name, "t", Some("review")).unwrap();

        // The freshly loaded review slot resolves Assigned off the overlay, so
        // its booting pane is never reaped.
        match assigned_review_task_for(&project, "review") {
            AssignedReviewTask::Assigned(id) => assert_eq!(id, "t"),
            AssignedReviewTask::None => {
                panic!("expected Assigned(t) off the overlay, got None (index owner used)")
            }
            AssignedReviewTask::Unknown => {
                panic!("expected Assigned(t) off the overlay, got Unknown")
            }
        }
        // The dev slot the stale index still names is superseded by the overlay,
        // so it does not falsely resolve as owning the review card.
        assert!(
            matches!(
                assigned_review_task_for(&project, "alpha"),
                AssignedReviewTask::None
            ),
            "the overlay owner supersedes the stale index `assigned_to`"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn assigned_review_task_for_reaps_when_the_overlay_marker_is_cleared() {
        // The counterpart guard: a card genuinely accepted or bounced has its
        // overlay marker cleared, so the slot must still resolve None (idle) even
        // if a stale index momentarily still names it — the reaper must reclaim
        // the pane it left listening.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("art-cleared");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-art-cleared";
        let project = gh_review_project(&work_dir, name);

        // Index still lists the card in review pinned to `review`, but the
        // overlay marker is gone (accepted/bounced clears it).
        seed_warm_index(name, vec![idx_issue("t", "review", Some("review"))]);
        // No `set_task_assignment` — the overlay has no marker for `t`.

        assert!(
            matches!(
                assigned_review_task_for(&project, "review"),
                AssignedReviewTask::None
            ),
            "a cleared overlay marker resolves idle so the reaper can reclaim the slot"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- review-loaded marker: it only counts for the slot's current task ----

    /// A file-system project whose only workspace is a review slot, in a fresh
    /// `SHELBI_HOME`. Restores the env when dropped.
    struct ReviewSlotHome {
        home: std::path::PathBuf,
        prior: Option<std::ffi::OsString>,
    }

    impl ReviewSlotHome {
        fn new() -> Self {
            Self::at(review_serving_home())
        }

        fn at(home: std::path::PathBuf) -> Self {
            let prior = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &home);
            Self { home, prior }
        }

        fn project(&self) -> Project {
            let work_dir = self.home.join("repo");
            std::fs::create_dir_all(&work_dir).unwrap();
            let mut project = local_project(&work_dir);
            project.name = "demo".into();
            project.workspaces[0].tags = vec!["review".into()];
            project.workspaces[0].slot = Some(4310);
            shelbi_state::save_project(&project).unwrap();
            project
        }
    }

    impl Drop for ReviewSlotHome {
        fn drop(&mut self) {
            match self.prior.take() {
                Some(h) => std::env::set_var("SHELBI_HOME", h),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn save_review_task(project: &Project, id: &str, column: Column) {
        let mut task = in_progress_task(id, "alpha");
        task.column = column;
        shelbi_state::save_task(&project.name, &task, "body").unwrap();
    }

    fn plant_review_marker(project: &Project, body: &str) -> std::path::PathBuf {
        let marker = crate::workspace::workspace_review_loaded_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, body).unwrap();
        marker
    }

    fn serving_task(project: &Project) -> Option<String> {
        review_slot_serving_task(
            project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
        )
    }

    fn review_ready_tasks() -> Vec<String> {
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        log.lines()
            .filter(|l| l.contains(" review-ready "))
            .filter_map(|l| l.split_whitespace().find_map(|f| f.strip_prefix("task=")))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_review_marker_counts_only_when_it_names_the_slots_task() {
        let _g = crate::test_lock::acquire();
        let home = ReviewSlotHome::new();
        let project = home.project();
        save_review_task(&project, "task-a", Column::done());
        save_review_task(&project, "task-b", Column::review());

        // No marker: nothing is confirmed.
        assert_eq!(serving_task(&project), None);

        // The last task's leftover, on a slot now holding the next one.
        plant_review_marker(&project, "task-a http://localhost:4310\n");
        assert_eq!(serving_task(&project), None);

        // The current task's own marker.
        plant_review_marker(&project, "task-b http://localhost:4310\n");
        assert_eq!(serving_task(&project).as_deref(), Some("task-b"));

        // The right name, but the task has since left the slot.
        save_review_task(&project, "task-b", Column::done());
        assert_eq!(serving_task(&project), None);
    }

    #[test]
    fn the_review_marker_check_holds_on_a_stale_board() {
        // The fold exists for ticks like this one, when the board can't be read
        // warm: going by the warm read would flap serving -> awaiting_input.
        let _g = crate::test_lock::acquire();
        let gh_home = gh_guard_home("marker-stale");
        let prior = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &gh_home);
        let work_dir = gh_home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-marker-stale";
        let project = gh_review_project(&work_dir, name);
        seed_stale_index(name);
        shelbi_state::set_task_assignment(name, "t", Some("alpha")).unwrap();

        plant_review_marker(&project, "t\n");
        assert!(matches!(
            assigned_review_task_for(&project, "alpha"),
            AssignedReviewTask::Unknown
        ));
        assert_eq!(serving_task(&project).as_deref(), Some("t"));
        plant_review_marker(&project, "other\n");
        assert_eq!(serving_task(&project), None);

        match prior {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&gh_home);
    }

    #[test]
    fn with_no_board_a_review_marker_counts_for_the_task_status_says_is_serving() {
        let _g = crate::test_lock::acquire();
        let gh_home = gh_guard_home("marker-cold");
        let prior = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &gh_home);
        let work_dir = gh_home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        // No index published: the board is cold.
        let project = gh_review_project(&work_dir, "ghguard-marker-cold");
        plant_review_marker(&project, "t\n");

        // Nothing committed: nothing to hold.
        assert_eq!(serving_task(&project), None);

        let status = |state, task: &str| WorkspaceStatus {
            workspace: "alpha".into(),
            current_task: Some(task.into()),
            state,
            last_transition: Utc::now(),
            last_seen: Utc::now(),
            agent_session: None,
            pause: None,
        };
        save_workspace_status(&project.name, &status(WorkspaceState::Serving, "t")).unwrap();
        assert_eq!(serving_task(&project).as_deref(), Some("t"));

        // Serving something else, or not serving: the marker doesn't count.
        save_workspace_status(&project.name, &status(WorkspaceState::Serving, "other")).unwrap();
        assert_eq!(serving_task(&project), None);
        save_workspace_status(&project.name, &status(WorkspaceState::AwaitingInput, "t")).unwrap();
        assert_eq!(serving_task(&project), None);

        match prior {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&gh_home);
    }

    /// Once a task is done, the poller's archive pass archives every OpenCode
    /// session Shelbi launched for it (each generation), and only once; a task
    /// still in progress keeps its session. A failed archive is retried, up to
    /// a cap.
    #[test]
    fn a_done_tasks_opencode_sessions_are_archived_once() {
        use shelbi_core::RunnerKind;

        use crate::opencode_sessions::{archive_done_sessions, ArchiveOutcome, SessionArchiver, MAX_ARCHIVE_ATTEMPTS};
        struct Fake {
            calls: std::sync::Mutex<Vec<(String, String)>>,
            fail: bool,
        }
        impl SessionArchiver for Fake {
            fn archive(&self, _host: &Host, command: &str, id: &str) -> ArchiveOutcome {
                self.calls.lock().unwrap().push((command.into(), id.into()));
                if self.fail {
                    ArchiveOutcome::Failed("unreachable".into())
                } else if id.ends_with('0') {
                    ArchiveOutcome::Missing
                } else {
                    ArchiveOutcome::Archived
                }
            }
        }
        let fake = |fail| Fake { calls: Default::default(), fail };

        let _g = crate::test_lock::acquire();
        let home = ReviewSlotHome::new();
        let project = home.project();
        save_review_task(&project, "landed", Column::done());
        save_review_task(&project, "switched", Column::done());
        save_review_task(&project, "busy", Column::in_progress());
        // `landed` was started fresh twice (two sessions), `busy` once.
        let launch = |task: &str, runner: RunnerKind| {
            let launch = shelbi_state::SessionLaunch {
                runner,
                command: runner.as_str(),
                machine: "hub",
                cwd: std::path::Path::new("/wt"),
                resume: None,
                mint: false,
            };
            shelbi_state::begin_agent_session(&project.name, "alpha", task, &launch).unwrap();
        };
        launch("landed", RunnerKind::OpenCode);
        launch("landed", RunnerKind::OpenCode);
        launch("busy", RunnerKind::OpenCode);
        // `switched` moved from OpenCode to Claude before it was done.
        launch("switched", RunnerKind::OpenCode);
        launch("switched", RunnerKind::Claude);

        let live = fake(false);
        archive_done_sessions(&project, &live);
        let archived: Vec<_> = [("landed", 0), ("landed", 1), ("switched", 0)]
            .map(|(task, g)| {
                ("opencode".to_string(), shelbi_core::opencode_session_id(&project.name, "alpha", task, g))
            })
            .to_vec();
        assert_eq!(*live.calls.lock().unwrap(), archived, "every session of the done tasks, none of the busy one's");
        let ledger = shelbi_state::load_agent_sessions(&project.name, "alpha").unwrap();
        assert!(ledger.tasks["landed"].archived);
        assert!(!ledger.tasks["busy"].archived);
        assert!(ledger.earlier["switched"][0].archived);

        // Already archived: the next pass leaves it alone.
        let again = fake(false);
        archive_done_sessions(&project, &again);
        assert!(again.calls.lock().unwrap().is_empty());

        // A failure is retried on later passes, then given up.
        save_review_task(&project, "busy", Column::done());
        for _ in 0..MAX_ARCHIVE_ATTEMPTS + 2 {
            archive_done_sessions(&project, &fake(true));
        }
        let ledger = shelbi_state::load_agent_sessions(&project.name, "alpha").unwrap();
        assert!(!ledger.tasks["busy"].archived);
        assert_eq!(ledger.tasks["busy"].archive_attempts, MAX_ARCHIVE_ATTEMPTS);
    }

    #[test]
    fn the_next_tasks_review_ready_fires_over_a_leftover_marker() {
        let _g = crate::test_lock::acquire();
        let home = ReviewSlotHome::new();
        let project = home.project();
        let ws = project.workspaces[0].clone();
        save_review_task(&project, "task-a", Column::review());
        let marker = crate::workspace::workspace_review_loaded_marker(&project.machines[0], &ws);

        // Task A reaches serving and leaves its marker behind when it's approved.
        let mut last_known = None;
        ensure_review_marker_and_serving_state(
            &project, &ws, &Host::Local, &marker, "task-a", None, &mut last_known,
        );
        assert_eq!(review_ready_tasks(), ["task-a"]);
        save_review_task(&project, "task-a", Column::done());
        save_review_task(&project, "task-b", Column::review());

        // B sitting idle at its prompt isn't serving yet: A's marker must not
        // fold it, or B's real edge below would be no transition at all.
        let folded = fold_review_serving(
            WorkspaceState::AwaitingInput,
            serving_task(&project).is_some(),
        );
        assert_eq!(folded, WorkspaceState::AwaitingInput);

        // A review with nothing to probe goes straight to serving on its first
        // tick, still reading A's `Serving`. That's B's edge all the same.
        ensure_review_marker_and_serving_state(
            &project, &ws, &Host::Local, &marker, "task-b", None, &mut last_known,
        );
        assert_eq!(review_ready_tasks(), ["task-a", "task-b"]);
        assert_eq!(
            crate::workspace::read_review_loaded_marker(&Host::Local, &marker).unwrap().as_deref(),
            Some("task-b"),
        );
        let status = load_workspace_status(&project.name, &ws.name).unwrap().unwrap();
        assert_eq!(status.current_task.as_deref(), Some("task-b"));

        // Only the edge fires: B staying serving is silent.
        ensure_review_marker_and_serving_state(
            &project, &ws, &Host::Local, &marker, "task-b", None, &mut last_known,
        );
        assert_eq!(review_ready_tasks(), ["task-a", "task-b"]);
    }

    #[test]
    fn review_ready_fires_when_a_teardown_cleared_the_status_under_last_known() {
        // A close clears status.yaml from another thread, leaving this loop's
        // `last_known` at the last task's `Serving`.
        let _g = crate::test_lock::acquire();
        let home = ReviewSlotHome::new();
        let project = home.project();
        let ws = project.workspaces[0].clone();
        let mut last_known = None;
        record_review_serving(&project, &ws, "task-a", None, &mut last_known);
        shelbi_state::clear_workspace_status(&project.name, &ws.name).unwrap();
        assert_eq!(last_known, Some(WorkspaceState::Serving));

        record_review_serving(&project, &ws, "task-b", None, &mut last_known);
        assert_eq!(review_ready_tasks(), ["task-a", "task-b"]);
    }

    /// A stand-in for a live session (see [`stand_in_session`]). Dropping it
    /// ends its listener and closes its files, which Windows wants before the
    /// home they are in is removed.
    struct StandInSession {
        _lock: shelbi_session::lock::SessionLock,
        /// One message per kill it was sent.
        kills: std::sync::mpsc::Receiver<()>,
        sock: std::path::PathBuf,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        listener: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for StandInSession {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            // The connect wakes the accept, which then sees `stop`.
            if shelbi_core::platform::ipc::UnixStream::connect(&self.sock).is_ok() {
                let _ = self.listener.take().map(std::thread::JoinHandle::join);
            }
        }
    }

    /// Stand in for the live session `name` under the current `SHELBI_HOME`:
    /// answers the hello and reports each kill it's sent.
    fn stand_in_session(id: &str, name: &str) -> StandInSession {
        use std::io::{Read, Write};
        let dir = shelbi_state::sessions_dir().unwrap().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let meta = shelbi_session::Meta {
            pane: None,
            id: id.into(),
            name: name.into(),
            argv: vec!["cat".into()],
            cwd: dir.clone(),
            task: Some("task-a".into()),
            launched_at: Utc::now().to_rfc3339(),
            protocol_version: shelbi_proto::PROTOCOL_VERSION,
            pid: 0,
        };
        std::fs::write(dir.join("meta.json"), meta.to_json().unwrap()).unwrap();
        let lock = shelbi_session::lock::SessionLock::acquire(&dir.join("lock")).unwrap();
        let sock = dir.join("sock");
        let listener = shelbi_core::platform::ipc::UnixListener::bind(&sock).unwrap();
        let (killed, kills) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let listener = std::thread::spawn(move || {
            let hello = shelbi_proto::Frame::Hello(shelbi_proto::Hello {
                protocol_version: shelbi_proto::PROTOCOL_VERSION,
                colors: None,
                capabilities: Vec::new(),
            })
            .encode()
            .unwrap();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let _ = stream.write_all(&hello);
                // One client at a time, so a close Windows lost would stall
                // every client after it.
                let mut reader = shelbi_core::platform::ipc::PeerReader(&stream);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 256];
                while let Ok(n @ 1..) = reader.read(&mut chunk) {
                    buf.extend_from_slice(&chunk[..n]);
                    while let Ok((frame, used)) = shelbi_proto::Frame::decode(&buf) {
                        buf.drain(..used);
                        if matches!(frame, shelbi_proto::Frame::Kill(_)) {
                            let _ = killed.send(());
                        }
                    }
                }
            }
        });
        StandInSession { _lock: lock, kills, sock, stop, listener: Some(listener) }
    }

    #[test]
    fn reaping_a_review_slot_ends_its_content_sessions() {
        // No marker and a dead pane: the state a client gone before the decision
        // leaves, where nothing else would ever end the editor and diff.
        let _g = crate::test_lock::acquire();
        // A home short enough for the stand-ins' socket paths (SUN_LEN).
        let home = ReviewSlotHome::at(
            std::path::Path::new("/tmp").join(format!("shelbi-rap-{}", std::process::id())),
        );
        let project = home.project();
        let ws = project.workspaces[0].clone();
        let marker = crate::workspace::workspace_review_loaded_marker(&project.machines[0], &ws);
        let editor = stand_in_session("rev-editor", "demo/review/alpha/editor");
        let diff = stand_in_session("rev-diff", "demo/review/alpha/diff");
        let other = stand_in_session("rev-other", "demo/review/beta/diff");

        let addr = SessionTarget::slot("shelbi-nonexistent-review-reap", "alpha");
        maybe_reap_orphaned_review_slot(&project, &ws, &Host::Local, &addr, &marker);

        let wait = crate::TEST_WAIT;
        assert!(editor.kills.recv_timeout(wait).is_ok(), "the editor session is ended");
        assert!(diff.kills.recv_timeout(wait).is_ok(), "the diff session is ended");
        assert!(
            other.kills.try_recv().is_err(),
            "another slot's session is none of this reap's business",
        );
    }

    /// Under Zen the orchestrator accepts an issue a review slot has loaded: the
    /// `issue move --to done` merges the branch, and the slot's next tick stops
    /// what it was running and frees it, whether its review agent is still up or
    /// already gone.
    #[test]
    fn moving_a_loaded_review_issue_to_done_merges_it_and_frees_the_slot() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        for agent_up in [true, false] {
            // A home short enough for the stand-in's socket path (SUN_LEN). On
            // Windows it can't be `/tmp`: git gets this path as a remote, and
            // Git for Windows reads `/tmp` as another folder than Rust does.
            let tmp = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
            let home = ReviewSlotHome::at(
                tmp.join(format!("shelbi-rdn-{}-{agent_up}", std::process::id())),
            );
            let home_dir = home.home.clone();
            let branch = "shelbi/fix-login";
            let (mut project, wt, bare) = push_fixture(&home.home, branch);
            project.workspaces[0].tags = vec!["review".into()];
            project.workspaces[0].slot = Some(4310);
            shelbi_state::save_project(&project).unwrap();
            write_project_workflow("task", TASK_WORKFLOW);

            // Handed off and loaded: the branch is on origin, the slot is
            // detached at it, its server is recorded and it reads as serving.
            assert!(git_in(&wt, &["push", "-q", "origin", branch]).status.success());
            assert!(git_in(&wt, &["checkout", "-q", "--detach"]).status.success());
            let mut task = in_progress_task("fix-login", "alpha");
            task.workflow = Some("task".into());
            task.branch = Some(branch.into());
            task.column = Column::review();
            shelbi_state::save_task("demo", &task, "body").unwrap();
            let marker = plant_review_marker(&project, "fix-login http://localhost:4310\n");
            let mut server = spawn_review_server();
            let addr = SessionTarget::slot("shelbi-demo", "alpha");
            let agent = agent_up.then(|| {
                stand_in_session("rev-agent", &crate::session_process_backend::session_name(&addr))
            });
            assert_eq!(serving_task(&project).as_deref(), Some("fix-login"));

            let outcome = crate::transition::move_issue(
                &crate::transition::MoveRequest {
                    project: "demo",
                    id: "fix-login",
                    to: "done",
                    reason: "orchestrator:zen-merge",
                    workspace_fallback: "cli",
                    skip_transition_actions: false,
                },
                &mut |warning| panic!("unexpected warning: {warning:?}"),
            )
            .unwrap();
            assert_eq!(outcome.column, Column::done());
            let landed = git_in(&bare, &["show", "main:work.txt"]);
            assert_eq!(String::from_utf8_lossy(&landed.stdout).trim(), "v0", "{:?}", task_events("fix-login"));

            // The slot's next tick.
            let acted = handle_review_slot(
                &project,
                &project.workspaces[0],
                &project.machines[0],
                &Host::Local,
                &addr,
                &mut Some(WorkspaceState::Serving),
            );
            assert!(acted, "agent up: {agent_up}");
            if let Some(agent) = &agent {
                assert!(agent.kills.recv_timeout(crate::TEST_WAIT).is_ok(), "the review agent is ended");
            }
            assert!(!marker.exists(), "agent up: {agent_up}: the slot reads as free");
            assert_eq!(serving_task(&project), None);
            assert!(
                shelbi_state::read_review_serve_pgid("demo", "alpha").unwrap().is_none(),
                "agent up: {agent_up}: no server is left recorded on the slot"
            );
            // The tick killed it; left alone, it would outlast the test.
            let deadline = Instant::now() + crate::TEST_WAIT;
            let ended = loop {
                match server.0.try_wait().unwrap() {
                    Some(status) => break Some(status),
                    None if Instant::now() > deadline => break None,
                    None => std::thread::sleep(Duration::from_millis(25)),
                }
            };
            assert!(ended.is_some(), "agent up: {agent_up}: the server is still running");

            drop(agent);
            drop(home);
            assert!(!home_dir.exists(), "agent up: {agent_up}: the home is left behind");
        }
    }

    /// The stand-in dev server's process. Dropping it ends one that is still
    /// running, so a failed test leaves none behind.
    struct ReviewServer(std::process::Child);

    impl Drop for ReviewServer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Stand in for the slot's dev server: a long-lived process leading its own
    /// group, recorded the way `shelbi __review-serve` records it.
    fn spawn_review_server() -> ReviewServer {
        let mut cmd = if cfg!(windows) {
            let mut ping = std::process::Command::new("ping");
            ping.args(["-n", "600", "127.0.0.1"]);
            ping
        } else {
            let mut sleep = std::process::Command::new("sleep");
            sleep.arg("600");
            sleep
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        shelbi_core::platform::new_process_group(&mut cmd);
        let server = ReviewServer(cmd.spawn().expect("spawn stub server"));
        let pid = server.0.id();
        // Windows only kills a pid whose start time matches the record.
        let start = if cfg!(windows) {
            format!("{}\n", shelbi_core::platform::process_start_time(pid).expect("start time"))
        } else {
            String::new()
        };
        let path = shelbi_state::review_serve_pgid_path("demo", "alpha").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{pid}\n{start}")).unwrap();
        server
    }

    /// The shipped `task` workflow's shape: accepting an issue merges it.
    const TASK_WORKFLOW: &str = r#"
name: task
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review,      owner: user, agent: review, tags: [review] }
  - { id: done,        owner: user }
  - { id: canceled,    owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch] }
  - { from: review,      to: done,   actions: [push_branch, merge, delete_branch] }
"#;

    #[test]
    fn warm_board_is_none_on_a_cold_board_and_some_when_warm() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("wb");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();

        // Cold: no index published → None, so the dev orphan reaper cannot reap
        // off it. (`warm_board` reads the file, never the backend.)
        let cold = gh_review_project(&work_dir, "ghguard-wb-cold");
        assert!(warm_board(&cold).is_none(), "a cold/failed board is not warm");

        // Warm: publish an index with one issue → Some(board) with that issue.
        let warm = gh_review_project(&work_dir, "ghguard-wb-warm");
        seed_warm_index("ghguard-wb-warm", vec![idx_issue("t", "review", None)]);
        let board = warm_board(&warm).expect("a primed board reads warm");
        assert!(board.iter().any(|tf| tf.task.id == "t"), "warm board carries the issue");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A `github`-backed project named `name` with a single **dev** (non-`review`)
    /// workspace `alpha`, persisted to disk so `issue_store_for` reads it back.
    /// The dev-slot resume gate ([`assigned_dev_task_for`]) reads this board.
    fn gh_dev_project(work_dir: &std::path::Path, name: &str) -> Project {
        let mut project = local_project(work_dir);
        project.name = name.into();
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };
        // Leave `alpha`'s tags empty: a plain dev slot, not a review slot.
        shelbi_state::save_project(&project).unwrap();
        project
    }

    #[test]
    fn assigned_dev_task_for_is_unknown_on_a_cold_or_failed_board() {
        // The stale-skip case: on a rate-limit park (or any non-warm read) the
        // dev-slot resume gate must resolve to Unknown, so the pass resumes
        // nothing and leaves its crash history untouched.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("adt-cold");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = gh_dev_project(&work_dir, "ghguard-adt-cold");
        // A stale index is not a trustworthy read → Unknown, so the dev-slot
        // resume gate resumes nothing and leaves its crash history untouched.
        seed_stale_index("ghguard-adt-cold");

        assert!(
            matches!(
                assigned_dev_task_for(&project, "alpha"),
                AssignedDevTask::Unknown
            ),
            "a stale/cold board must resolve to Unknown, never a false Assigned/None"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn assigned_dev_task_for_resolves_assigned_for_an_active_task_on_a_warm_board() {
        // The warm-resume case: an `in_progress` (active-category) task pinned to
        // the slot on a warm board resolves to Assigned, so the pass resumes it
        // exactly as before the gate.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("adt-warm");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-adt-warm";
        let project = gh_dev_project(&work_dir, name);
        // An active (in-progress) card assigned to `alpha`, published to the
        // daemon-owned index — the file the gate now reads.
        seed_warm_index(name, vec![idx_issue("t", "in-progress", Some("alpha"))]);

        match assigned_dev_task_for(&project, "alpha") {
            AssignedDevTask::Assigned(id) => assert_eq!(id, "t"),
            AssignedDevTask::None => {
                panic!("expected Assigned(t) for an active task on a warm board, got None")
            }
            AssignedDevTask::Unknown => {
                panic!("expected Assigned(t) on a warm board, got Unknown")
            }
        }
        // A slot with no active task pointed at it resolves to a definite None on
        // the same warm read — not Unknown.
        assert!(
            matches!(
                assigned_dev_task_for(&project, "not-a-slot"),
                AssignedDevTask::None
            ),
            "a warm board with no match must be a definite None"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn assigned_dev_task_for_is_none_for_a_done_task_on_a_warm_board() {
        // The done-no-op case: a card assigned to the slot but sitting in `done`
        // (a non-active category) resolves to None on a warm board, so the pass
        // does nothing and drops the slot's crash history. (The open index would
        // not normally carry a done card; a warm index that still does must
        // resolve None, not Assigned.)
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("adt-done");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-adt-done";
        let project = gh_dev_project(&work_dir, name);
        seed_warm_index(name, vec![idx_issue("t", "done", Some("alpha"))]);

        assert!(
            matches!(
                assigned_dev_task_for(&project, "alpha"),
                AssignedDevTask::None
            ),
            "a done (non-active) task on a warm board must resolve to None, not Assigned"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dev_resume_stands_down_while_a_dispatch_is_in_flight() {
        // The REAL spurious-resume race on a dev slot, driven end-to-end through
        // `maybe_resume_stranded_dev_slots`. A task is being dispatched onto
        // `alpha`: the launch has opened its hub→pane message channel
        // (`status=message-channel`) but has NOT confirmed the pane busy yet — it
        // is still spawning the window. The stranded sweep fires in that gap and
        // probes the not-yet-live window dead (as it does on a tmux-less box).
        //
        // This reproduces the ordering the confirmation-only guard missed: the
        // `status=confirmed` line it looked for is not written until seconds after
        // the pane comes up, so during the launch gap the sweep found no
        // confirmation, fell through to `decide_dead` → Resume, and fired a
        // spurious `--continue` on top of the launch in flight (the bug this task
        // closes; see `~/.shelbi/events.log` alpha 2026-09-25). The slot is a
        // genuine strand (an in-progress task still assigned to `alpha` on a warm
        // board, dev slot never seen alive) so that WITHOUT an in-flight-aware
        // guard the resume fires. `recent_dispatch_active` keys off the
        // `message-channel` line (written before the pane exists), so the pass
        // latches the slot alive and stands down — no `dev-resume` and no
        // `dev-resume-failed` attempt.
        //
        // On current `main` (`recent_dispatch_confirmed`, which matches
        // `status=confirmed` only) this test fails: the guard sees no confirmation
        // and the pass resumes the slot.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("dev-inflight-race");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-dev-inflight-race";
        let project = gh_dev_project(&work_dir, name);

        // An in-progress task still pinned to the dev slot on a warm board: the
        // stranded scenario the guard must not resume through while a dispatch is
        // in flight. (Read only in the counterfactual where the guard is absent;
        // present here so this reproduces the real race.)
        seed_warm_index(name, vec![idx_issue("t-dev", "in-progress", Some("alpha"))]);
        shelbi_state::set_task_assignment(name, "t-dev", Some("alpha")).unwrap();

        // The dispatch's FIRST line — the message channel opened before the pane
        // is spawned. No `status=confirmed` yet: the sweep races the launch.
        shelbi_state::append_dispatch_event(
            name,
            "t-dev",
            "alpha",
            "message-channel",
            "mode=hooks runner=claude",
        )
        .unwrap();

        let mut state: HashMap<String, DevResumeState> = HashMap::new();
        maybe_resume_stranded_dev_slots(&project, &mut state);

        let log =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(
            !log.contains("status=dev-resume "),
            "a slot with a dispatch in flight must not be resumed; log:\n{log}"
        );
        assert!(
            !log.contains("status=dev-resume-failed"),
            "the pass must stand down, not even attempt a (failing) resume; log:\n{log}"
        );
        assert!(
            state
                .get("alpha")
                .map(|s| s.restarts.is_empty())
                .unwrap_or(true),
            "standing down on an in-flight launch records no restart",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dev_resume_still_fires_for_a_genuinely_stranded_slot() {
        // The other half of the guard: broadening `recent_dispatch_active` to
        // `message-channel` must NOT suppress a real strand. A `quit`+reopen leaves
        // an in-progress task assigned to a dead dev slot with NO recent dispatch
        // line at all (the last launch predates the reopen and has scrolled past /
        // aged out). The pass must still reach `decide_dead` → Resume and attempt
        // exactly one resume. Here the issue body doesn't exist on the fabricated
        // board, so the attempt surfaces as a single `dev-resume-failed` — the
        // point is that the pass ACTS rather than standing down, proving the
        // in-flight guard is scoped to a fresh launch, not a blanket mute.
        //
        // The resume now takes TWO consecutive confirmed-dead ticks (the
        // hysteresis that stops a one-tick wedge from relaunching a live slot —
        // `rt-review-slot-relaunch-loop`): the first tick stands down recording
        // no restart, the second fires the resume.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("dev-strand-resumes");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-dev-strand-resumes";
        let project = gh_dev_project(&work_dir, name);

        seed_warm_index(name, vec![idx_issue("t-dev", "in-progress", Some("alpha"))]);
        shelbi_state::set_task_assignment(name, "t-dev", Some("alpha")).unwrap();
        // No dispatch event: the launch that first brought this slot up is long
        // gone, so the slot is genuinely stranded.

        let mut state: HashMap<String, DevResumeState> = HashMap::new();
        // First tick: the hysteresis gate stands the pass down (no resume yet).
        maybe_resume_stranded_dev_slots(&project, &mut state);
        let after_first =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(
            !after_first.contains("status=dev-resume"),
            "one confirmed-dead tick must not resume yet; log:\n{after_first}"
        );
        assert_eq!(
            state.get("alpha").map(|s| s.dead_streak).unwrap_or(0),
            1,
            "the first dead tick arms the hysteresis streak",
        );

        // Second consecutive dead tick: now the resume fires exactly once.
        maybe_resume_stranded_dev_slots(&project, &mut state);
        let log =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(
            log.contains("status=dev-resume"),
            "a genuinely stranded slot must be resumed on the second confirming tick; log:\n{log}"
        );
        assert_eq!(
            state.get("alpha").map(|s| s.restarts.len()).unwrap_or(0),
            1,
            "a genuine strand resumes exactly once",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An agent's `.shelbi/review-path` marker lands on the task as its
    /// `review_path:` and is removed: a developer's fills an empty path only,
    /// the review agent's replaces it, and another origin is refused.
    #[test]
    fn review_path_marker_is_recorded_on_the_task_and_removed() {
        use crate::review_path_marker::{
            apply_review_path_marker, workspace_review_path_marker, MarkerDecision, MarkerSource,
        };
        let _g = crate::test_lock::acquire();
        let home = review_serving_home();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        let ws = project.workspaces[0].clone();
        let machine = project.machine(&ws.machine).unwrap().clone();
        let host = machine.host();
        shelbi_state::save_task("demo", &in_progress_task("about-page", "alpha"), "body").unwrap();
        let marker = workspace_review_path_marker(&machine, &ws);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        let apply = |source| apply_review_path_marker(&project, &machine, &ws, &host, "about-page", source);
        let stored = || {
            shelbi_state::issue_store_for_project(&project)
                .unwrap()
                .get("about-page")
                .unwrap()
                .unwrap()
                .task
                .review_path()
        };

        assert_eq!(apply(MarkerSource::Reviewer), None, "no marker, nothing to do");

        std::fs::write(&marker, "about\n").unwrap();
        assert_eq!(apply(MarkerSource::Developer), Some(MarkerDecision::Set("/about".into())));
        assert!(!marker.exists(), "the marker is consumed");
        assert_eq!(stored().as_deref(), Some("/about"));

        std::fs::write(&marker, "/pricing\n").unwrap();
        assert_eq!(apply(MarkerSource::Developer), Some(MarkerDecision::Keep));
        assert!(!marker.exists());
        assert_eq!(stored().as_deref(), Some("/about"), "a developer never replaces a path");

        std::fs::write(&marker, "/pricing\n").unwrap();
        assert_eq!(apply(MarkerSource::Reviewer), Some(MarkerDecision::Set("/pricing".into())));
        assert_eq!(stored().as_deref(), Some("/pricing"), "the review agent's wins");

        std::fs::write(&marker, "https://evil.example/\n").unwrap();
        assert!(matches!(apply(MarkerSource::Reviewer), Some(MarkerDecision::Refuse(_))));
        assert!(!marker.exists(), "a refused marker is dropped, not retried");
        assert_eq!(stored().as_deref(), Some("/pricing"));

        // Not a file of a line or two: refused, dropped, and its agent told.
        std::fs::write(&marker, format!("/about\n{}", "x".repeat(5_000))).unwrap();
        assert!(matches!(apply(MarkerSource::Reviewer), Some(MarkerDecision::Refuse(_))));
        assert!(!marker.exists());
        // A folder can't be dropped; its agent is told once.
        std::fs::create_dir(&marker).unwrap();
        for _ in 0..2 {
            assert!(matches!(apply(MarkerSource::Reviewer), Some(MarkerDecision::Refuse(_))));
        }
        assert_eq!(stored().as_deref(), Some("/pricing"));
        let told = std::fs::read_to_string(marker.with_file_name("messages").join("about-page.log")).unwrap();
        assert_eq!(told.matches("`.shelbi/review-path` is over 4 KiB").count(), 1, "{told}");
        assert_eq!(told.matches("`.shelbi/review-path` is a folder").count(), 1, "{told}");

        match prior_home {
            Some(h) => std::env::set_var("SHELBI_HOME", h),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    fn in_progress_task(id: &str, workspace: &str) -> Issue {
        let now = Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::in_progress(),
            priority: 0,
            assigned_to: Some(workspace.into()),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }














    /// RAII guard that restores `SHELBI_HOME` / `SHELBI_HUB_SOCK` and removes
    /// the temp home on drop, so an env-mutating test cleans up even on panic.
    struct LimitResumeCleanup {
        home: std::path::PathBuf,
        prior_home: Option<std::ffi::OsString>,
        prior_hub_sock: Option<std::ffi::OsString>,
    }

    impl Drop for LimitResumeCleanup {
        fn drop(&mut self) {
            match &self.prior_home {
                Some(home) => std::env::set_var("SHELBI_HOME", home),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            match &self.prior_hub_sock {
                Some(sock) => std::env::set_var("SHELBI_HUB_SOCK", sock),
                None => std::env::remove_var("SHELBI_HUB_SOCK"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn limit_resume_eligibility_is_task_runner_and_workflow_bound() {
        let _env = crate::test_lock::acquire();
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let project_name = format!("limit-resume-gates-{nonce}");
        let home = std::env::temp_dir().join(&project_name);
        std::fs::create_dir_all(&home).unwrap();
        let prior_home = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let _cleanup = LimitResumeCleanup {
            home: home.clone(),
            prior_home,
            prior_hub_sock: std::env::var_os("SHELBI_HUB_SOCK"),
        };

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name.clone_from(&project_name);
        project.default_workflow = Some("custom".into());
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::save_project_statuses(
            &project.name,
            &shelbi_core::ProjectStatuses {
                managed_by: None,
                statuses: vec![
                    shelbi_core::ProjectStatus {
                        id: "backlog".into(),
                        name: "Backlog".into(),
                        category: StatusCategory::Backlog,
                        external_id: None,
                    },
                    shelbi_core::ProjectStatus {
                        id: "coding".into(),
                        name: "Coding".into(),
                        category: StatusCategory::Active,
                        external_id: None,
                    },
                    shelbi_core::ProjectStatus {
                        id: "done".into(),
                        name: "Done".into(),
                        category: StatusCategory::Done,
                        external_id: None,
                    },
                ],
            },
        )
        .unwrap();
        let workflow_path = shelbi_state::workflow_path(&project.name, "custom").unwrap();
        std::fs::write(
            workflow_path,
            "name: custom\nstatuses:\n  - { id: backlog, owner: user }\n  - { id: coding, owner: user }\n  - { id: done, owner: user }\n",
        )
        .unwrap();

        let task_id = "custom-active-task";
        let mut task = in_progress_task(task_id, "alpha");
        task.column = Column::from_status_id("coding");
        task.workflow = Some("custom".into());
        shelbi_state::save_task(&project.name, &task, "work").unwrap();

        assert_eq!(
            current_task_for(&project, "alpha").as_deref(),
            Some(task_id)
        );
        assert!(limit_resume_eligible_now(&project.name, "alpha", task_id));
        assert!(!limit_resume_eligible_now(
            &project.name,
            "alpha",
            "different-task"
        ));

        task.assigned_to = Some("beta".into());
        shelbi_state::save_task(&project.name, &task, "work").unwrap();
        assert!(!limit_resume_eligible_now(&project.name, "alpha", task_id));

        task.assigned_to = Some("alpha".into());
        task.column = Column::from_status_id("done");
        shelbi_state::save_task(&project.name, &task, "work").unwrap();
        assert!(!limit_resume_eligible_now(&project.name, "alpha", task_id));

        task.column = Column::from_status_id("coding");
        shelbi_state::save_task(&project.name, &task, "work").unwrap();
        project.agent_runners.get_mut("claude").unwrap().command = "codex".into();
        shelbi_state::save_project(&project).unwrap();
        assert!(!limit_resume_eligible_now(&project.name, "alpha", task_id));
    }



    /// Leave a dead session behind on `project`'s `alpha` slot, the way a real
    /// one is left: its directory with the exit record and any kill reason.
    fn seed_dead_alpha_session(project: &Project, exit: &str, kill_reason: Option<&str>) {
        let addr = crate::workspace::workspace_target(project, &project.workspaces[0]).unwrap();
        let name = crate::session_process_backend::session_name(&addr);
        let id = format!(
            "dead-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = shelbi_state::sessions_dir().unwrap().join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let meta = shelbi_session::Meta {
            pane: None,
            id,
            name,
            argv: vec!["claude".into()],
            cwd: dir.clone(),
            task: None,
            launched_at: Utc::now().to_rfc3339(),
            protocol_version: shelbi_proto::PROTOCOL_VERSION,
            pid: 0,
        };
        std::fs::write(dir.join("meta.json"), meta.to_json().unwrap()).unwrap();
        std::fs::write(dir.join("lock"), b"").unwrap();
        let record = format!(r#"{{{exit},"exited_at":"2026-11-05T10:00:00Z"}}"#);
        std::fs::write(dir.join("exit.json"), record).unwrap();
        if let Some(reason) = kill_reason {
            std::fs::write(dir.join("kill-reason"), reason).unwrap();
        }
    }

    /// Run the per-workspace supervisor for `alpha`: one tick that sees the pane
    /// up, then `dead_ticks` that see it down.
    fn supervise_alpha_after_it_dies(project: &Project, state: &mut SupervisionState, dead_ticks: u32) {
        let ws = &project.workspaces[0];
        let addr = crate::workspace::workspace_target(project, ws).unwrap();
        let host = shelbi_core::Host::Local;
        maybe_supervise_workspace(project, ws, &host, &addr, true, state);
        for _ in 0..dead_ticks {
            maybe_supervise_workspace(project, ws, &host, &addr, false, state);
        }
    }

    fn events_log() -> String {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
    }

    /// A `github`-backed project whose board index (warm) shows `t-dev` active on
    /// `alpha`. The issue itself isn't readable from the fabricated tracker, so a
    /// supervisor that decided to restart surfaces as a `task-gone` stand-down or
    /// a `restart-failed`, never as a launched agent.
    fn gh_project_with_active_task(home: &std::path::Path, name: &str) -> Project {
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = gh_dev_project(&work_dir, name);
        seed_warm_index(name, vec![idx_issue("t-dev", "in-progress", Some("alpha"))]);
        project
    }

    #[test]
    fn a_user_exit_stands_down_visibly_and_does_not_relaunch() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-exit");
        std::env::set_var("SHELBI_HOME", &home);
        let project = gh_project_with_active_task(&home, "ghguard-sup-exit");
        seed_dead_alpha_session(&project, r#""code":0"#, None);

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 3);

        let log = events_log();
        assert_eq!(
            log.matches("workspace=alpha supervision=stand-down reason=clean-exit").count(),
            1,
            "the stand-down is surfaced once, not every tick; log:\n{log}"
        );
        assert!(!log.contains("supervision=restart"), "no relaunch; log:\n{log}");
        assert_eq!(state.restart_count(), 0);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn workspace_stop_stays_down_even_while_the_index_still_shows_the_task() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-stop");
        std::env::set_var("SHELBI_HOME", &home);
        // The stop released the card, but the published index hasn't caught up.
        let project = gh_project_with_active_task(&home, "ghguard-sup-stop");
        seed_dead_alpha_session(&project, r#""code":143"#, Some("stop"));

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 2);

        let log = events_log();
        assert!(log.contains("supervision=stand-down reason=stop"), "log:\n{log}");
        assert!(!log.contains("supervision=restart"), "no relaunch; log:\n{log}");

        // Nor does the first-sight resume pass bring it back.
        let mut resume: HashMap<String, DevResumeState> = HashMap::new();
        maybe_resume_stranded_dev_slots(&project, &mut resume);
        maybe_resume_stranded_dev_slots(&project, &mut resume);
        let log = events_log();
        assert!(!log.contains("status=dev-resume"), "log:\n{log}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_handoff_into_an_active_gate_does_not_redispatch_the_dev_slot() {
        // The gate card stays active and assigned to the dev slot, so without the
        // recorded reason this reads as a crash with work. Covers an agent that
        // died on its own just before the handoff's kill (the kill then has
        // nothing to do, but the handoff still has to stick).
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-gate");
        std::env::set_var("SHELBI_HOME", &home);
        let project = gh_project_with_active_task(&home, "ghguard-sup-gate");
        seed_dead_alpha_session(&project, r#""code":1"#, None);

        let ws = &project.workspaces[0];
        let addr = crate::workspace::workspace_target(&project, ws).unwrap();
        crate::workspace::kill_workspace_pane(
            &project.name,
            &shelbi_core::Host::Local,
            &addr,
            &ws.name,
            KillReason::Handoff,
        )
        .unwrap();

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 2);

        let log = events_log();
        assert!(log.contains("supervision=stand-down reason=handoff"), "log:\n{log}");
        assert!(!log.contains("supervision=restart"), "no redispatch; log:\n{log}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_redispatch_kill_stands_down_without_a_line() {
        // A tick landing between a dispatch's kill and its spawn must neither
        // restart the slot on top of it nor report it as left down.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-redispatch");
        std::env::set_var("SHELBI_HOME", &home);
        let project = gh_project_with_active_task(&home, "ghguard-sup-redispatch");
        seed_dead_alpha_session(&project, r#""code":143"#, Some("redispatch"));

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 1);

        let log = events_log();
        assert!(!log.contains("supervision="), "log:\n{log}");
        assert_eq!(state.restart_count(), 0);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_real_crash_still_restarts_within_its_budget() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shb-sup-crash-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // The work dir is no git repo, so the attempt fails at the worktree step
        // long before an agent would launch; `restart-failed` proves it was made.
        let work_dir = home.join("not-a-repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_project(&project).unwrap();
        let now = Utc::now();
        let mut task = idx_issue("t-crash", "in-progress", Some("alpha")).task;
        task.created_at = now;
        shelbi_state::save_task(&project.name, &task, "work").unwrap();
        shelbi_state::set_task_assignment(&project.name, "t-crash", Some("alpha")).unwrap();
        seed_dead_alpha_session(&project, r#""code":1"#, None);

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 1);

        let log = events_log();
        assert!(log.contains("workspace=alpha supervision=restart"), "log:\n{log}");
        assert!(!log.contains("supervision=stand-down"), "log:\n{log}");
        assert_eq!(state.restart_count(), 1, "the attempt counts against the budget");

        // Backed off: the very next tick doesn't try again.
        supervise_alpha_after_it_dies(&project, &mut state, 1);
        assert_eq!(state.restart_count(), 1);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_resume_says_what_ended_the_session_and_ignores_launches_from_before_it() {
        let at = |minute: i64| Utc.timestamp_opt(1_790_000_000 + minute * 60, 0).unwrap();
        let run = |ended: Option<i64>| Some(SlotRun { launched: at(10), ended: ended.map(at) });
        let quit = SlotDeath::Killed(KillReason::Quit);
        let secs = Duration::from_secs;
        for (death, run, booted, why, grace) in [
            // Reopened 30 s after the quit, then long after it.
            (quit, run(Some(11)), Some(at(0)), ResumeReason::Quit, secs(30)),
            (quit, run(Some(-60)), None, ResumeReason::Quit, secs(60)),
            // No time to write a record, or one written on the way down.
            (SlotDeath::Crash, run(None), Some(at(11)), ResumeReason::Reboot, secs(30)),
            (SlotDeath::Crash, run(Some(10)), Some(at(11)), ResumeReason::Reboot, secs(30)),
            (SlotDeath::Crash, run(None), Some(at(9)), ResumeReason::Crash, secs(60)),
            (SlotDeath::Crash, run(None), None, ResumeReason::Crash, secs(60)),
            // Nothing on record at all.
            (SlotDeath::Crash, None, Some(at(11)), ResumeReason::Reopen, secs(60)),
            (SlotDeath::Killed(KillReason::Bounce), run(Some(11)), None, ResumeReason::Reopen, secs(60)),
            (SlotDeath::CleanExit, run(Some(11)), None, ResumeReason::Reopen, secs(60)),
        ] {
            assert_eq!(resume_reason(death, run, booted), why, "{death:?} {run:?} {booted:?}");
            let now = at(11) + chrono::Duration::seconds(30);
            assert_eq!(launch_grace(death, run, booted, now), grace, "{death:?} {run:?} {booted:?}");
        }
    }

    #[test]
    fn redispatch_rechecks_the_task_itself_before_relaunching() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shb-sup-recheck-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let project = local_project(&home);
        shelbi_state::save_project(&project).unwrap();

        let active = idx_issue("t", "in-progress", Some("alpha")).task;
        assert_eq!(redispatch_superseded(&project, "alpha", &active), None);

        let elsewhere = idx_issue("t", "in-progress", Some("beta")).task;
        assert_eq!(redispatch_superseded(&project, "alpha", &elsewhere), Some("task-reassigned"));
        let released = idx_issue("t", "todo", None).task;
        assert_eq!(redispatch_superseded(&project, "alpha", &released), Some("task-reassigned"));
        let moved_on = idx_issue("t", "review", Some("alpha")).task;
        assert_eq!(redispatch_superseded(&project, "alpha", &moved_on), Some("task-not-active"));

        shelbi_state::set_task_parked(&project.name, "t").unwrap();
        assert_eq!(redispatch_superseded(&project, "alpha", &active), Some("task-parked"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_stale_index_cannot_relaunch_a_crashed_slot_whose_task_has_left() {
        // The session crashed, so nothing says deliberate, and the warm index
        // still pins the task here. Reading the task itself is what stops it.
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-stale");
        std::env::set_var("SHELBI_HOME", &home);
        let project = gh_project_with_active_task(&home, "ghguard-sup-stale");
        seed_dead_alpha_session(&project, r#""code":1"#, None);

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 1);

        let log = events_log();
        assert!(
            log.contains("workspace=alpha supervision=stand-down reason=task-gone"),
            "log:\n{log}"
        );
        assert!(!log.contains("supervision=restart"), "nothing relaunched; log:\n{log}");
        assert_eq!(state.restart_count(), 0, "not a crash, so no budget spent");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_relaunch_on_an_offline_machine_never_counts_toward_giving_up() {
        let _g = crate::test_lock::isolated_home();
        let home = std::path::PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.machines[0].kind = shelbi_core::MachineKind::Ssh;
        project.machines[0].host = Some("devbox".into());
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::scaffold_project_statuses(&project.name).unwrap();
        shelbi_state::scaffold_project_workflow(&project.name).unwrap();
        shelbi_state::save_task(&project.name, &in_progress_task("t-dev", "alpha"), "work").unwrap();
        let offline = shelbi_state::test_support::tailscale_offline(120);
        shelbi_state::test_support::write_tailnet_file(&home, 1, "devbox", offline);

        // More refusals than the cap allows crashes, all inside its window.
        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 20);
        assert_eq!(state.restart_count(), 0, "log:\n{}", events_log());
        assert!(state.ever_alive(), "still watched, so it's relaunched once the machine is back");
        let log = events_log();
        assert!(!log.contains("supervision="), "log:\n{log}");
    }

    #[test]
    fn the_first_sight_resume_honors_a_clean_exit_but_still_resumes_a_quit() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("resume-why");
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-resume-why";
        let project = gh_project_with_active_task(&home, name);
        shelbi_state::set_task_assignment(name, "t-dev", Some("alpha")).unwrap();
        seed_dead_alpha_session(&project, r#""code":0"#, None);

        let mut state: HashMap<String, DevResumeState> = HashMap::new();
        for _ in 0..3 {
            maybe_resume_stranded_dev_slots(&project, &mut state);
        }
        let log = events_log();
        assert!(!log.contains("status=dev-resume"), "a clean exit stays down; log:\n{log}");
        assert_eq!(
            log.matches("supervision=stand-down reason=clean-exit").count(),
            1,
            "log:\n{log}"
        );

        // The next session on the slot went down with the project instead.
        std::thread::sleep(std::time::Duration::from_millis(5));
        seed_dead_alpha_session(&project, r#""code":143"#, Some("quit"));
        let mut state: HashMap<String, DevResumeState> = HashMap::new();
        maybe_resume_stranded_dev_slots(&project, &mut state);
        maybe_resume_stranded_dev_slots(&project, &mut state);
        let log = events_log();
        assert!(log.contains("status=dev-resume"), "a quit is resumed on reopen; log:\n{log}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn reopening_a_stood_down_pane_brings_it_back() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-reopen");
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-sup-reopen";
        let project = gh_project_with_active_task(&home, name);
        seed_dead_alpha_session(&project, r#""code":0"#, None);

        let mut state = SupervisionState::default();
        supervise_alpha_after_it_dies(&project, &mut state, 1);
        assert!(!events_log().contains("supervision=restart"));

        shelbi_state::supervision_relaunch::request_supervision_relaunch(
            name,
            &shelbi_state::supervision_relaunch::workspace_supervise_relaunch_key("alpha"),
        )
        .unwrap();
        let ws = &project.workspaces[0];
        let addr = crate::workspace::workspace_target(&project, ws).unwrap();
        maybe_supervise_workspace(&project, ws, &shelbi_core::Host::Local, &addr, false, &mut state);

        // The fabricated issue can't actually launch; the attempt is the point.
        let log = events_log();
        assert!(log.contains("workspace=alpha supervision=restart"), "log:\n{log}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_reopen_marker_left_on_a_live_pane_cannot_override_a_later_stop() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("sup-reopen-stale");
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-sup-reopen-stale";
        let project = gh_project_with_active_task(&home, name);
        shelbi_state::supervision_relaunch::request_supervision_relaunch(
            name,
            &shelbi_state::supervision_relaunch::workspace_supervise_relaunch_key("alpha"),
        )
        .unwrap();
        seed_dead_alpha_session(&project, r#""code":143"#, Some("stop"));

        let mut state = SupervisionState::default();
        // The live tick spends the marker before the pane dies.
        supervise_alpha_after_it_dies(&project, &mut state, 1);

        let log = events_log();
        assert!(log.contains("supervision=stand-down reason=stop"), "log:\n{log}");
        assert!(!log.contains("supervision=restart"), "log:\n{log}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_review_agent_the_user_exited_stays_down_until_reopened() {
        let _g = crate::test_lock::acquire();
        let home = gh_guard_home("review-exit");
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let name = "ghguard-review-exit";
        let project = gh_review_project(&work_dir, name);
        seed_warm_index(name, vec![idx_issue("t-rev", "review", Some("alpha"))]);
        shelbi_state::set_task_assignment(name, "t-rev", Some("alpha")).unwrap();
        seed_dead_alpha_session(&project, r#""code":0"#, None);

        let mut state: HashMap<String, ReviewResumeState> = HashMap::new();
        for _ in 0..3 {
            maybe_resume_stranded_review_slots(&project, &mut state);
        }
        let log = events_log();
        assert!(!log.contains("status=review-"), "log:\n{log}");
        assert_eq!(
            log.matches("supervision=stand-down reason=clean-exit").count(),
            1,
            "log:\n{log}"
        );

        shelbi_state::supervision_relaunch::request_supervision_relaunch(
            name,
            &shelbi_state::supervision_relaunch::review_resume_relaunch_key("alpha"),
        )
        .unwrap();
        maybe_resume_stranded_review_slots(&project, &mut state);
        let log = events_log();
        assert!(
            log.contains("status=review-resume") || log.contains("status=review-load-failed"),
            "a reopen attempts the resume at once; log:\n{log}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn write_marker(project: &Project, body: &str) -> std::path::PathBuf {
        let marker = crate::workspace::workspace_ready_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, body).unwrap();
        marker
    }

    #[test]
    fn poll_tick_preserves_markers_and_task_on_daemon_version_mismatch() {
        use shelbi_core::platform::ipc::UnixListener;

        let _g = crate::test_lock::acquire();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-version-mismatch-{}-{nonce}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        let ready_marker = write_marker(&project, "fix-login\n");
        let transition_marker = crate::workspace::workspace_transition_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::write(&transition_marker, "fix-login\nreview\n").unwrap();
        let task_path = shelbi_state::task_path("demo", "fix-login").unwrap();
        let task_before = std::fs::read(&task_path).unwrap();

        // The probe protocol is an empty half-closed connection. Advertise a
        // different workspace version so poll_one must return before reading
        // either marker or reaching any tmux operation.
        let sock =
            std::env::temp_dir().join(format!("shb-pm-{}-{nonce}.sock", std::process::id(),));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        std::env::set_var("SHELBI_HUB_SOCK", &sock);
        let daemon_version = if env!("CARGO_PKG_VERSION") == "0.0.0" { "0.0.1" } else { "0.0.0" };
        let hello = shelbi_state::DaemonHello::new(daemon_version);
        let daemon = shelbi_state::test_support::ProbeDaemon::serve(listener, vec![Some(hello)]);

        let mut last_known = None;
        let mut last_dialog = None;
        let mut supervision = SupervisionState::default();
        let mut limit_resume = LimitResumeState::default();
        let mut orphan_reap = OrphanReap::default();
        poll_one(
            &project,
            &project.workspaces[0],
            &mut last_known,
            &mut last_dialog,
            &mut 0,
            &mut 0,
            &mut false,
            &mut supervision,
            &mut limit_resume,
            &mut orphan_reap,
            &mut HashMap::new(),
        );
        daemon.finish();

        assert_eq!(
            std::fs::read(&ready_marker).unwrap(),
            b"fix-login\n",
            "ready marker must survive the mismatched tick",
        );
        assert_eq!(
            std::fs::read(&transition_marker).unwrap(),
            b"fix-login\nreview\n",
            "transition marker must survive the mismatched tick",
        );
        assert_eq!(
            std::fs::read(&task_path).unwrap(),
            task_before,
            "task frontmatter and body must remain byte-for-byte unchanged",
        );
        assert!(last_known.is_none(), "workspace state must not be sampled");

        std::env::remove_var("SHELBI_HUB_SOCK");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An SSH relay blip used to read as a dead pane and wipe every latch, so a
    /// worker waiting out a usage limit lost its scheduled resume and sat paused
    /// until a human noticed. Only a real death may do that.
    #[test]
    fn a_relay_blip_keeps_the_scheduled_limit_resume_and_a_death_drops_it() {
        use crate::session_backend::Liveness;

        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-blip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_project(&project).unwrap();

        let scheduled = LimitResumeState::Scheduled {
            incident: LimitResumeIncident {
                task_id: "fix-login".into(),
                banner: "session-limit-11:20".into(),
                reset_hint: Some("11:20am (America/New_York)".into()),
            },
            due: Utc::now() + chrono::Duration::hours(1),
            attempts: 0,
        };
        let mut limit_resume = scheduled.clone();
        let mut last_dialog = Some("trust".to_string());
        let mut dialog_streak = 2;
        let mut idle_streak = 1;
        let mut agent_exited = true;
        let tick = |limit_resume: &mut LimitResumeState,
                        last_dialog: &mut Option<String>,
                        dialog_streak: &mut u32,
                        idle_streak: &mut u32,
                        agent_exited: &mut bool| {
            poll_one(
                &project,
                &project.workspaces[0],
                &mut None,
                last_dialog,
                dialog_streak,
                idle_streak,
                agent_exited,
                &mut SupervisionState::default(),
                limit_resume,
                &mut OrphanReap::default(),
                &mut HashMap::new(),
            );
        };

        crate::workspace::set_test_pane_liveness(Some(Liveness::Unreachable {
            reason: "relay down".into(),
        }));
        tick(
            &mut limit_resume,
            &mut last_dialog,
            &mut dialog_streak,
            &mut idle_streak,
            &mut agent_exited,
        );
        assert_eq!(limit_resume, scheduled, "a blip must keep the schedule");
        assert_eq!(last_dialog.as_deref(), Some("trust"));
        assert_eq!((dialog_streak, idle_streak, agent_exited), (2, 1, true));

        crate::workspace::set_test_pane_liveness(Some(Liveness::Dead));
        tick(
            &mut limit_resume,
            &mut last_dialog,
            &mut dialog_streak,
            &mut idle_streak,
            &mut agent_exited,
        );
        crate::workspace::set_test_pane_liveness(None);
        assert_eq!(limit_resume, LimitResumeState::Idle, "no pane left to nudge");
        assert_eq!(last_dialog, None);
        assert_eq!((dialog_streak, idle_streak, agent_exited), (0, 0, false));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_marker_promotes_in_progress_task_then_clears_itself() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-promote-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        // Workspace signals review by writing its task id into the marker.
        let marker = write_marker(&project, "fix-login\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "task should be promoted to review"
        );
        assert!(!marker.exists(), "marker should be consumed (cleared)");

        // The promotion must also append a `task=...` line to events.log
        // tagged with the marker-driven reason, so `shelbi events tail`
        // surfaces the handoff as part of the canonical event stream.
        // Shape from `Plans/workflows.md` §10. We match on the canonical
        // `<ts> task=<id> <from> -> <to>` shape so other event kinds that
        // happen to mention the same task id don't get counted as task
        // transitions.
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let task_lines: Vec<&str> = log
            .lines()
            .filter(|l| l.contains(" project=demo task=fix-login "))
            .collect();
        assert_eq!(task_lines.len(), 1, "log: {log:?}");
        assert!(
            task_lines[0].contains(" workflow=default "),
            "line: {}",
            task_lines[0]
        );
        assert!(
            task_lines[0].contains(" in_progress -> review "),
            "line: {}",
            task_lines[0]
        );
        assert!(
            task_lines[0].contains(" reason=workspace:ready-marker "),
            "line: {}",
            task_lines[0]
        );
        assert!(
            task_lines[0].ends_with(" to_category=handoff"),
            "line: {}",
            task_lines[0]
        );

        // A leftover/stale marker naming a task that's no longer in-progress
        // for this workspace is cleared without moving anything back out.
        let marker = write_marker(&project, "fix-login\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "task already in review must not be pulled back out"
        );
        assert!(!marker.exists(), "stale marker should be cleared");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn legacy_claude_ready_marker_still_promotes_and_clears() {
        // Transition fallback: a worker dispatched before the markers moved from
        // `.claude/` to `.shelbi/` wrote the legacy path. With no new marker
        // present, the poller must still read the legacy one, promote the task,
        // and clear the legacy file (so it can't re-fire every tick).
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-legacy-ready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        // Plant ONLY the legacy `.claude/shelbi-ready` marker; the new
        // `.shelbi/` marker is absent.
        let legacy = crate::workspace::legacy_workspace_ready_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "fix-login\n").unwrap();
        let new_marker = crate::workspace::workspace_ready_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        assert!(!new_marker.exists(), "no new-path marker in this scenario");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "task should be promoted via the legacy marker fallback"
        );
        assert!(
            !legacy.exists(),
            "the legacy marker must be cleared so it can't re-fire"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The documented [add-to-workflow] gated topology, end to end: a ready
    /// marker must route the finished work through the agent-owned active
    /// `adversarial-review` gate (running the declared edge's side-effects and
    /// releasing the developer) *before* the human `review` handoff — not
    /// straight to `review`, which silently skips the gate (the #1308 bug).
    /// Then the gate's agent completing (via its transition marker) advances
    /// the card the rest of the way to `review`.
    #[test]
    fn ready_marker_routes_through_an_agent_owned_active_gate_then_to_review() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-gate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // The identity catalog (`statuses.yaml`) + the workflow file that
        // references it, declaring the `in-progress -> adversarial-review`
        // gate edge. The gate edge's side-effect is expressed as a `run:`
        // sentinel rather than `push_branch`/`open_pr` so the test asserts
        // "actions on that transition execute" deterministically, without a
        // git remote or `gh`.
        let wf_dir = shelbi_state::workflows_dir("demo").unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(
            wf_dir.join("statuses.yaml"),
            r#"
statuses:
  - { id: backlog,            name: Backlog,           category: backlog }
  - { id: todo,               name: Todo,              category: ready }
  - { id: in-progress,        name: InProgress,        category: active }
  - { id: adversarial-review, name: AdversarialReview, category: active }
  - { id: review,             name: Review,            category: handoff }
  - { id: done,               name: Done,              category: done }
"#,
        )
        .unwrap();
        // The gate edge writes its sentinel into the worktree (the `run:`
        // command `cd`s there first), so create the worktree dir. It is not a
        // git repo, so the pre-handoff push resolves to `NoRemote` (local-only,
        // nothing to hand off) and does not block the move.
        let worktree = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(&worktree).unwrap();
        let sentinel = worktree.join("gate-actions-ran");
        std::fs::write(
            wf_dir.join("default.yaml"),
            format!(
                r#"
name: default
statuses:
  - {{ id: backlog,            owner: user }}
  - {{ id: todo,               owner: agent, agent: orchestrator }}
  - {{ id: in-progress,        owner: agent, agent: developer }}
  - {{ id: adversarial-review, owner: agent, agent: adversarial-review }}
  - {{ id: review,             owner: user }}
  - {{ id: done,               owner: user }}
transitions:
  - {{ from: in-progress,        to: adversarial-review, run: ["touch {sentinel}"] }}
  - {{ from: adversarial-review, to: review }}
  - {{ from: adversarial-review, to: in-progress }}
  - {{ from: review,             to: done, actions: [merge, delete_branch] }}
"#,
                sentinel = crate::test_lock::sh_path(&sentinel),
            ),
        )
        .unwrap();

        shelbi_state::save_task("demo", &in_progress_task("t-gate", "alpha"), "body").unwrap();
        let marker = write_marker(&project, "t-gate\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        // The card lands in the gate, NOT the handoff status.
        assert_eq!(
            shelbi_state::load_task("demo", "t-gate")
                .unwrap()
                .task
                .column,
            Column::from_status_id("adversarial-review"),
            "ready marker must route through the agent-owned active gate, not skip to review",
        );
        assert!(!marker.exists(), "ready marker should be consumed");
        assert!(
            sentinel.exists(),
            "the gate edge's declared `run:` action must have executed",
        );

        // The move event is stamped `to_category=active` and carries no
        // `agent=` token — exactly the shape the orchestrator's wake path
        // (`WakePriority::Active`) keys off to auto-dispatch the gate's agent.
        let log =
            std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let gate_line = log
            .lines()
            .find(|l| l.contains(" project=demo task=t-gate ") && l.contains(" in_progress -> adversarial-review "))
            .unwrap_or_else(|| panic!("no gate move line in log: {log:?}"));
        assert!(
            gate_line.contains(" reason=workspace:ready-marker "),
            "line: {gate_line}",
        );
        assert!(
            gate_line.ends_with(" to_category=active"),
            "line: {gate_line}",
        );
        assert!(
            !gate_line.contains(" agent="),
            "a ready-marker gate move must not carry an agent= token (would suppress the dispatch wake): {gate_line}",
        );

        // The gate's agent completing writes a transition marker requesting the
        // human `review` handoff. `move_status` above left the card assigned to
        // `alpha` (it does not unassign), so the transition applies in place.
        let transition_marker = crate::workspace::workspace_transition_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::write(&transition_marker, "t-gate\nreview\n").unwrap();
        maybe_apply_transition(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "t-gate")
                .unwrap()
                .task
                .column,
            Column::review(),
            "the gate's declared `adversarial-review -> review` edge must advance the card to human review",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ready_marker_survives_a_transient_load_error_and_promotes_on_recovery() {
        // The regression under test: when the task load fails with a *transient*
        // backend error (network / GitHub 403 / timeout / malformed), the ready
        // marker must NOT be cleared. Clearing it strands a finished task
        // in-progress forever, because the worker wrote the marker exactly once.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-defer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // Establish the task file + tasks dir, then corrupt the frontmatter so
        // the store's `get` returns `Err` (a stand-in for any backend read
        // failure) rather than `Ok(None)`.
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        let task_path = shelbi_state::task_path("demo", "fix-login").unwrap();
        std::fs::write(&task_path, "---\ncolumn: [in_progress\n---\nbody\n").unwrap();

        let marker = write_marker(&project, "fix-login\n");
        let tick = || {
            maybe_apply_ready_handoff(
                &project,
                &project.workspaces[0],
                &project.machines[0],
                &Host::Local,
                &SessionTarget::slot("s", "w"),
            );
        };

        tick();
        assert!(
            marker.exists(),
            "marker must survive a transient load error (not be cleared)"
        );

        // events.log records the deferral once, tagged with the class.
        let log_path = shelbi_state::events_log_path().unwrap();
        let deferred_lines = || -> Vec<String> {
            std::fs::read_to_string(&log_path)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains(" marker-deferred ") && l.contains(" task=fix-login "))
                .map(str::to_string)
                .collect()
        };
        let after_first = deferred_lines();
        assert_eq!(after_first.len(), 1, "one deferral line expected: {after_first:?}");
        assert!(
            after_first[0].contains(" workspace=alpha ")
                && after_first[0].contains(" reason=marker-deferred:"),
            "line: {}",
            after_first[0]
        );

        // A second tick during the same outage must not clear the marker and
        // must not re-log the deferral (once per outage).
        tick();
        assert!(marker.exists(), "marker must still survive a repeat outage tick");
        assert_eq!(
            deferred_lines().len(),
            1,
            "the deferral must be logged once per outage, not every tick"
        );

        // Backend recovers: a valid read now promotes the task and consumes the
        // marker on the first successful tick.
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        tick();
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "task should be promoted once the read succeeds"
        );
        assert!(!marker.exists(), "marker should be consumed after promotion");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A throwaway `SHELBI_HOME` with the local fixture project, for the
    /// transition-marker outcome tests. Returns the home and the project.
    fn transition_outcome_fixture(tag: &str) -> (std::path::PathBuf, Project) {
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-transition-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // The move's daemon-version guard probes this socket. Inside a worker
        // pane it names the live hub, whose version may not match this build.
        std::env::remove_var("SHELBI_HUB_SOCK");
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        (home, project)
    }

    fn write_transition_marker(project: &Project, body: &str) -> std::path::PathBuf {
        let marker = crate::workspace::workspace_transition_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, body).unwrap();
        marker
    }

    fn transition_tick(project: &Project) {
        maybe_apply_transition(
            project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
    }

    fn transition_marker_lines() -> Vec<String> {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(" transition-marker "))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn transition_marker_survives_a_store_read_error_and_applies_on_recovery() {
        // The regression under test: a gate writes its verdict exactly once, so
        // a failed read of the task (403, rate limit, network) must not delete
        // it. The card would stay in the gate with nothing left to retry.
        let _g = crate::test_lock::acquire();
        let (home, project) = transition_outcome_fixture("defer");

        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        // Corrupt the frontmatter so the store's `get` returns `Err` (a stand-in
        // for any backend read failure) rather than `Ok(None)`.
        let task_path = shelbi_state::task_path("demo", "fix-login").unwrap();
        std::fs::write(&task_path, "---\ncolumn: [in_progress\n---\nbody\n").unwrap();

        let marker = write_transition_marker(&project, "fix-login\nreview\n");
        let sidecar = crate::workspace::workspace_transition_deferred_marker(
            &project.machines[0],
            &project.workspaces[0],
        );

        transition_tick(&project);
        assert!(marker.exists(), "a failed read must not clear the verdict");
        let lines = transition_marker_lines();
        assert_eq!(lines.len(), 1, "one deferral line expected: {lines:?}");
        assert!(
            lines[0].contains(
                " transition-marker project=demo task=fix-login workspace=alpha target=review status=deferred reason=load-failed:"
            ),
            "line: {}",
            lines[0]
        );

        // A repeat of the same failure neither clears nor re-logs.
        transition_tick(&project);
        assert!(marker.exists(), "the verdict must outlast a repeat failure");
        assert_eq!(
            transition_marker_lines().len(),
            1,
            "the deferral must be logged once, not every tick"
        );

        // The store recovers: the very next tick applies the verdict.
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        transition_tick(&project);
        let task = shelbi_state::load_task("demo", "fix-login").unwrap().task;
        assert_eq!(task.column, Column::review(), "the verdict must still apply");
        assert_eq!(task.assigned_to, None, "an applied verdict releases the card");
        assert!(!marker.exists(), "an applied verdict consumes the marker");
        assert!(!sidecar.exists(), "consuming the marker re-arms the next deferral");
        assert_eq!(
            transition_marker_lines().len(),
            1,
            "an applied verdict is not a non-applied outcome"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // Makes the write fail with Unix directory modes.
    #[cfg(unix)]
    #[test]
    fn transition_marker_defers_a_failed_move_and_logs_it_once() {
        // The read succeeds but the write doesn't. The marker has always been
        // kept here; the outcome used to reach tracing only. A task in a
        // directory the poller can read but not write fails the move for real.
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::test_lock::acquire();
        let (home, project) = transition_outcome_fixture("move-fail");

        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        let marker = write_transition_marker(&project, "fix-login\nreview\n");
        let task_path = shelbi_state::task_path("demo", "fix-login").unwrap();
        std::fs::set_permissions(&task_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let task_dir = task_path.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&task_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        transition_tick(&project);
        transition_tick(&project);

        std::fs::set_permissions(&task_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&task_path, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert!(marker.exists(), "a failed move must keep the verdict");
        let lines = transition_marker_lines();
        assert_eq!(lines.len(), 1, "one deferral line expected: {lines:?}");
        assert!(
            lines[0].contains(" task=fix-login ")
                && lines[0].contains(" status=deferred reason=move-failed:"),
            "line: {}",
            lines[0]
        );

        // Writes work again, so the retried verdict lands.
        transition_tick(&project);
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::review(),
        );
        assert!(!marker.exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn refused_transition_marker_is_cleared_and_logged_with_its_reason() {
        let _g = crate::test_lock::acquire();
        let (home, project) = transition_outcome_fixture("refused");

        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        let marker = write_transition_marker(&project, "fix-login\nno-such-status\n");

        transition_tick(&project);

        assert!(!marker.exists(), "a refused request is consumed");
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::in_progress(),
            "a refused request moves nothing"
        );
        let lines = transition_marker_lines();
        assert_eq!(lines.len(), 1, "lines: {lines:?}");
        assert!(
            lines[0].ends_with(
                " transition-marker project=demo task=fix-login workspace=alpha target=no-such-status status=refused reason=unknown-target-status"
            ),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn dropped_transition_marker_is_cleared_and_logged_with_its_reason() {
        let _g = crate::test_lock::acquire();
        let (home, project) = transition_outcome_fixture("dropped");

        // A task another workspace owns: cleared, not moved.
        shelbi_state::save_task("demo", &in_progress_task("theirs", "bravo"), "body").unwrap();
        let marker = write_transition_marker(&project, "theirs\nreview\n");
        transition_tick(&project);
        assert!(!marker.exists(), "a foreign marker is consumed");
        assert_eq!(
            shelbi_state::load_task("demo", "theirs").unwrap().task.column,
            Column::in_progress(),
            "a foreign marker moves nothing"
        );

        // A successful read that finds no such task: the only other clear.
        let marker = write_transition_marker(&project, "ghost\nreview\n");
        transition_tick(&project);
        assert!(!marker.exists(), "a marker naming a gone task is consumed");

        let lines = transition_marker_lines();
        assert_eq!(lines.len(), 2, "lines: {lines:?}");
        assert!(
            lines[0].ends_with(
                " transition-marker project=demo task=theirs workspace=alpha target=review status=dropped reason=not-owned"
            ),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(
                " transition-marker project=demo task=ghost workspace=alpha target=review status=dropped reason=task-gone"
            ),
            "line: {}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ready_marker_naming_a_genuinely_gone_task_is_cleared() {
        // The complement to the transient-error case: a *successful* read that
        // shows no such task (Ok(None)) is real proof the task is gone, so the
        // marker is still cleared (with the existing warning) — a stale marker
        // must not linger forever.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-gone-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // No task file at all → the filesystem store reads `Ok(None)`.
        let marker = write_marker(&project, "ghost-task\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
        assert!(
            !marker.exists(),
            "a marker a successful read shows is gone must be cleared"
        );

        // The clear is explained on the event stream (never silently dropped).
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" marker-skipped ")
                && l.contains(" task=ghost-task ")
                && l.contains("reason=marker-skipped:task-gone")),
            "a cleared gone-task marker must emit marker-skipped:task-gone; log: {log:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ready_marker_for_a_no_longer_in_progress_task_is_skipped_with_an_event() {
        // The missed-handoff blind spot's clear-not-defer case: a task that loaded
        // fine (`Ok(Some)`) but is no longer `in_progress`-and-assigned to this
        // workspace — an out-of-band board move raced the worker's marker write.
        // Clearing is correct (the marker is stale), but it must be EXPLAINED on
        // the event stream so a written handoff marker is never silently dropped.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-skip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // Task exists and is assigned to alpha, but was hand-moved to `review`
        // before the scan read the marker (a manual board move doesn't unassign).
        let mut task = in_progress_task("moved-out", "alpha");
        task.column = Column::review();
        shelbi_state::save_task("demo", &task, "body").unwrap();

        let marker = write_marker(&project, "moved-out\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert!(!marker.exists(), "a stale (moved-out) marker must be cleared");
        // The task must NOT be pulled back to in_progress; it stays where the
        // out-of-band move left it.
        assert_eq!(
            shelbi_state::load_task("demo", "moved-out").unwrap().task.column,
            Column::review(),
        );
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" marker-skipped ")
                && l.contains(" task=moved-out ")
                && l.contains("reason=marker-skipped:not-in-progress")),
            "a stale marker must emit marker-skipped:not-in-progress; log: {log:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ready_marker_promotes_even_with_an_issue_reconcile_in_flight_for_the_task() {
        // Additional acceptance: a `.shelbi/shelbi-ready` marker must move its
        // task to the handoff category even when a `poller:issue-reconcile` pass
        // for that same task has just run. The marker scan (`maybe_apply_ready_handoff`,
        // a per-workspace thread) and the reconcile passes (the supervisor thread)
        // share NO in-memory state, and the scan is stateless — it re-reads the
        // marker from disk every tick and only clears it on a resolved outcome —
        // so a reconcile in flight can neither skip nor steal the marker. This
        // pins that independence: with a reconcile event already on the stream for
        // the task, the very next handoff tick still promotes and consumes the
        // marker.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-reconcile-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("race-task", "alpha"), "body").unwrap();

        // Simulate a `poller:issue-reconcile` pass having run for this same task
        // "in flight" — the reconcile pass only ever APPENDS events (it never
        // moves an in_progress task or touches the marker), so this is exactly
        // what a concurrent reconcile would leave on the stream.
        emit_issue_reconcile_event(
            &project.name,
            IssueReconcileEvent::Transition {
                id: "race-task".into(),
                workflow: "default".into(),
                from: Column::todo(),
                to: Column::in_progress(),
            },
        );

        // The worker writes its ready marker while that reconcile activity is on
        // the stream.
        let marker = write_marker(&project, "race-task\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "race-task").unwrap().task.column,
            Column::review(),
            "the marker must still promote the task despite a reconcile in flight",
        );
        assert!(!marker.exists(), "the marker must be consumed on promotion");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(dir);
        for a in args {
            cmd.arg(a);
        }
        cmd.env("GIT_AUTHOR_NAME", "Shelbi Test")
            .env("GIT_AUTHOR_EMAIL", "test@shelbi.local")
            .env("GIT_COMMITTER_NAME", "Shelbi Test")
            .env("GIT_COMMITTER_EMAIL", "test@shelbi.local");
        cmd.output().expect("git failed to spawn")
    }

    #[test]
    fn review_marker_detaches_worker_worktree_and_frees_branch() {
        // End-to-end: a normal ready-marker handoff must, after the rebase +
        // column move, detach the worker's worktree from its task branch so the
        // branch is no longer held — free for the review checkout / merge /
        // delete — while the branch ref and its commits survive.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-detach-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // A real repo at work_dir doubles as the main clone; the workspace's
        // worktree is checked out on the task branch, cut from main.
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"])
            .status
            .success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"])
            .status
            .success());

        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "shelbi/fix-login",
                wt.to_str().unwrap(),
                "main"
            ],
        )
        .status
        .success());
        assert_eq!(
            String::from_utf8_lossy(&git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]).stdout)
                .trim(),
            "shelbi/fix-login",
        );

        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        let marker = write_marker(&project, "fix-login\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        // Handoff landed.
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "task should be promoted to review"
        );
        assert!(!marker.exists(), "marker should be consumed");

        // Worktree HEAD is detached; the branch is no longer held.
        assert_eq!(
            String::from_utf8_lossy(&git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]).stdout)
                .trim(),
            "HEAD",
            "worker worktree must be detached from the task branch"
        );
        // Branch ref + commits survive the detach.
        assert!(
            git_in(&work_dir, &["rev-parse", "--verify", "shelbi/fix-login"])
                .status
                .success(),
            "task branch ref must be preserved"
        );
        // Branch is free: it deletes without an `already checked out` error.
        assert!(
            git_in(&work_dir, &["branch", "-D", "shelbi/fix-login"])
                .status
                .success(),
            "freed branch must be deletable"
        );

        // The detach is recorded as a traceable ok event.
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let detach_lines: Vec<&str> = log
            .lines()
            .filter(|l| l.contains(" worktree-detach ") && l.contains(" task=fix-login "))
            .collect();
        assert_eq!(detach_lines.len(), 1, "log: {log:?}");
        assert!(
            detach_lines[0].contains(" detached-from=shelbi/fix-login ")
                && detach_lines[0].contains(" status=ok"),
            "line: {}",
            detach_lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_marker_blocks_handoff_when_push_to_origin_fails() {
        // Origin was advanced by a concurrent clone with a commit our branch
        // does not contain. The handoff push must refuse to force over it
        // (clobbering foreign work) and NOT hand the task off: the task stays
        // in-progress, the ready marker is left in place, origin keeps the
        // concurrent commit, and a terminal `push ... status=blocked` line is
        // emitted (surfaced for a human) rather than looping on a failed force.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-pushfail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Main clone + a bare origin it pushes `main` to.
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"])
            .status
            .success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"])
            .status
            .success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str])
            .status
            .success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"])
            .status
            .success());

        // Workspace worktree checked out on the task branch, then pushed so
        // origin has the branch and the worktree has a remote-tracking ref.
        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &[
                "worktree", "add", "-q", "-b", "shelbi/fix-login",
                wt.to_str().unwrap(), "main"
            ],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "v0\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"])
            .status
            .success());
        assert!(git_in(&wt, &["push", "-q", "-u", "origin", "shelbi/fix-login"])
            .status
            .success());

        // A concurrent clone advances origin/shelbi/fix-login out from under us.
        let other = home.join("other");
        assert!(std::process::Command::new("git")
            .args(["clone", "-q", &bare_str])
            .arg(&other)
            .output()
            .unwrap()
            .status
            .success());
        assert!(git_in(&other, &["checkout", "-q", "shelbi/fix-login"])
            .status
            .success());
        std::fs::write(other.join("concurrent.txt"), "other\n").unwrap();
        assert!(git_in(&other, &["add", "concurrent.txt"]).status.success());
        assert!(git_in(&other, &["commit", "-q", "-m", "concurrent"])
            .status
            .success());
        assert!(git_in(&other, &["push", "-q", "origin", "shelbi/fix-login"])
            .status
            .success());
        let concurrent_tip =
            String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "shelbi/fix-login"]).stdout)
                .trim()
                .to_string();

        // Rewrite our worktree branch (amend) so the push must force — and the
        // stale lease (our tracking ref, pre-concurrent) will reject it.
        std::fs::write(wt.join("work.txt"), "v1\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "--amend", "-m", "task work v1"])
            .status
            .success());

        // Pin the task branch so it matches the worktree's branch (the default
        // template would render `<gh-login>/fix-login`, which no local ref
        // holds).
        let mut task = in_progress_task("fix-login", "alpha");
        task.branch = Some("shelbi/fix-login".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let marker = write_marker(&project, "fix-login\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        // The task must NOT have advanced, and the marker must be retained.
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::in_progress(),
            "a failed push must leave the task in-progress, not hand it off",
        );
        assert!(
            marker.exists(),
            "the ready marker must be left in place (a new commit retries)",
        );
        // Origin still carries the concurrent commit — nothing was clobbered.
        assert_eq!(
            String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "shelbi/fix-login"]).stdout)
                .trim(),
            concurrent_tip,
            "the concurrent push must survive; we must have refused to force",
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" push ")
                && l.contains(" task=fix-login ")
                && l.contains(" status=blocked ")
                && l.contains("unrebased")),
            "a terminal blocked push event naming the divergence must be emitted; log: {log:?}",
        );
        assert!(
            !log.lines().any(|l| l.contains(" task=fix-login ")
                && l.contains(" in_progress -> review ")),
            "no review transition must be logged; log: {log:?}",
        );

        // The block is terminal: the push-blocked sidecar records it so the next
        // tick skips the push entirely rather than re-attempting (no tight loop).
        let sidecar = crate::workspace::workspace_push_blocked_marker(
            &project.machines[0],
            &project.workspaces[0],
        );
        let recorded = crate::workspace::read_deferred_marker(&Host::Local, &sidecar)
            .unwrap()
            .expect("push-blocked sidecar must be written");
        assert!(
            recorded.ends_with(" blocked"),
            "sidecar must mark the current tip terminally blocked; got {recorded:?}",
        );

        // The block is put to the orchestrator as a question it can act on.
        let question = shelbi_state::questions::read_question(
            &shelbi_state::questions::question_path(Some("demo"), "fix-login", "push-blocked")
                .unwrap(),
        )
        .unwrap()
        .expect("a push-blocked question must be stored for the orchestrator");
        assert!(question.text.contains("shelbi/fix-login"), "{}", question.text);
        assert!(
            log.lines().any(|l| l.contains(" question=push-blocked task=fix-login project=demo ")),
            "the question must ride the events stream; log: {log:?}",
        );

        // Later ticks on the unchanged tip stay quiet: no second blocked event,
        // no second question, and no per-tick `rebase` line either.
        let before = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        for _ in 0..2 {
            maybe_apply_ready_handoff(
                &project,
                &project.workspaces[0],
                &project.machines[0],
                &Host::Local,
                &SessionTarget::slot("s", "w"),
            );
        }
        let after = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert_eq!(
            after.lines().count(),
            before.lines().count(),
            "a surfaced block must not keep logging; new lines: {:?}",
            &after[before.len()..],
        );
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::in_progress(),
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A hub-like fixture for the handoff-push tests: a main clone at
    /// `<home>/repo` whose `main` is on a bare `<home>/origin.git`, and the
    /// project's one workspace worktree checked out on `branch` (cut from main)
    /// with one task commit.
    fn push_fixture(
        home: &std::path::Path,
        branch: &str,
    ) -> (Project, std::path::PathBuf, std::path::PathBuf) {
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"]).status.success());

        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(&project.machines[0], &project.workspaces[0]);
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap(), "main"],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "v0\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"]).status.success());
        (project, wt, bare)
    }

    /// Mark `task_id` in-progress on the workspace (pinned to `branch`), drop
    /// its ready marker, and run one handoff tick.
    fn ready_handoff_tick(project: &Project, task_id: &str, branch: &str) {
        let mut task = in_progress_task(task_id, "alpha");
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        write_marker(project, &format!("{task_id}\n"));
        maybe_apply_ready_handoff(
            project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
    }

    /// An issue assigned to the fixture's workspace, on `branch`, ready to be
    /// moved by hand.
    fn assigned_on(branch: &str) -> shelbi_core::Issue {
        let mut task = in_progress_task("fix-login", "alpha");
        task.branch = Some(branch.into());
        task
    }

    #[test]
    fn a_move_to_review_by_hand_pushes_what_was_not_pushed() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("hand-move");
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/fix-login";
        let (project, wt, bare) = push_fixture(&home, branch);
        let task = assigned_on(branch);
        let publish = || publish_branch_for_hand_move(&project, &default_workflow(), &task);

        publish().unwrap();
        assert_eq!(rev(&bare, branch), rev(&wt, branch));

        // Reworked since: the tip origin has is Shelbi's own push.
        assert!(git_in(&wt, &["commit", "-q", "--amend", "-m", "again"]).status.success());
        publish().unwrap();
        assert_eq!(rev(&bare, branch), rev(&wt, branch));

        // The whole move, from the live runner: the worktree is let go of.
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::save_task("demo", &task, "body").unwrap();
        std::fs::write(wt.join("more.txt"), "more\n").unwrap();
        assert!(git_in(&wt, &["add", "more.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "more"]).status.success());
        let request = crate::transition::MoveRequest {
            project: "demo",
            id: "fix-login",
            to: "review",
            reason: "user:cli",
            workspace_fallback: "cli",
            skip_transition_actions: false,
        };
        crate::transition::move_issue(&request, &mut |_| {}).unwrap();
        let events = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let column = shelbi_state::load_task("demo", "fix-login").unwrap().task.column;
        let (origin, local) = (rev(&bare, branch), rev(&wt, branch));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(column, Column::review());
        assert_eq!(origin, local);
        assert!(!events.contains("status=skipped"), "{events}");
        assert!(events.contains("worktree-detach"), "{events}");
    }

    #[test]
    fn a_move_to_review_by_hand_says_why_it_cannot_push() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("hand-move-refused");
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/fix-login";
        let (project, wt, bare) = push_fixture(&home, branch);
        let task = assigned_on(branch);
        let publish = |task: &shelbi_core::Issue| publish_branch_for_hand_move(&project, &default_workflow(), task);

        // Somebody else's commit is on origin.
        let other = home.join("other");
        let (from, to) = (bare.to_str().unwrap(), other.to_str().unwrap());
        assert!(git_in(&home, &["clone", "-q", from, to]).status.success());
        assert!(git_in(&other, &["checkout", "-q", "-b", branch]).status.success());
        std::fs::write(other.join("theirs.txt"), "theirs\n").unwrap();
        assert!(git_in(&other, &["add", "theirs.txt"]).status.success());
        assert!(git_in(&other, &["commit", "-q", "-m", "theirs"]).status.success());
        assert!(git_in(&other, &["push", "-q", "origin", branch]).status.success());
        let blocked = publish(&task);
        let kept = rev(&bare, branch) == rev(&other, branch);

        // Origin is gone.
        std::fs::remove_dir_all(&bare).unwrap();
        let failed = publish(&task);

        // Nothing of the issue's is in the worktree.
        let on_another = assigned_on("shelbi/other");
        let elsewhere = publish(&on_another);
        std::fs::remove_dir_all(&wt).unwrap();
        let no_worktree = publish(&task);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(
            blocked.unwrap_err(),
            "couldn't push `shelbi/fix-login` from alpha on hub: origin has commits on that branch that \
             Shelbi didn't push, and pushing would replace them"
        );
        assert!(kept, "their commit is still there");
        assert!(failed.unwrap_err().contains("ls_remote_failed"), "says what git said");
        assert_eq!((elsewhere, no_worktree), (Ok(()), Ok(())));
    }

    /// [`push_fixture`] with the workspace's machine reached over `ssh`, which
    /// is a stand-in that runs what it's given here. While `<home>/down` exists
    /// it doesn't answer: it is what an `ssh` riding a shared connection to a
    /// machine that dropped off is like, down to something else holding on to
    /// its output after it is killed. While `<home>/refused` exists it fails.
    #[cfg(unix)]
    fn over_ssh(home: &std::path::Path, branch: &str) -> (Project, std::path::PathBuf, std::path::PathBuf) {
        let (mut project, wt, bare) = push_fixture(home, branch);
        project.machines[0].name = "mac2".into();
        project.machines[0].kind = shelbi_core::MachineKind::Ssh;
        project.machines[0].host = Some("mac2".into());
        project.workspaces[0].machine = "mac2".into();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let stub = format!(
            "#!/bin/sh\nif [ -e {home}/down ]; then\n  \
             perl -MPOSIX -e 'POSIX::setsid(); sleep 30' &\n  exec sleep 30\nfi\n\
             if [ -e {home}/refused ]; then echo 'ssh: connect to host mac2 port 22: No route to host' >&2; exit 255; fi\n\
             while [ \"$1\" != mac2 ]; do shift; done\nshift\n[ \"$1\" = -- ] && shift\nexec sh -c \"$*\"\n",
            home = home.display(),
        );
        shelbi_state::test_support::write_executable(bin.join("ssh"), stub);
        (project, wt, bare)
    }

    /// `f` with `<home>/bin` first on `PATH`.
    #[cfg(unix)]
    fn with_bin_on_path<T>(home: &std::path::Path, f: impl FnOnce() -> T) -> T {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(home.join("bin")).chain(std::env::split_paths(&path));
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        let result = f();
        std::env::set_var("PATH", path);
        result
    }

    /// A worker finishes while the shared connection to its machine is being
    /// reopened. The poll that looks then gets nothing, within its limit, and
    /// leaves everything as it was; a later one picks the marker up.
    #[cfg(unix)]
    #[test]
    fn a_marker_written_while_the_connection_reopens_is_picked_up_later() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("marker-reopen");
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/fix-login";
        let (project, wt, bare) = over_ssh(&home, branch);
        shelbi_state::save_task("demo", &assigned_on(branch), "body").unwrap();
        let machine = &project.machines[0];
        let tick = |limit: Duration| {
            let _scope = crate::cancel::enter_scope(limit, Arc::new(AtomicBool::new(false)));
            let started = Instant::now();
            let addr = SessionTarget::slot("s", "w");
            let asked = maybe_apply_ready_handoff(&project, &project.workspaces[0], machine, &machine.host(), &addr);
            (started.elapsed(), asked)
        };
        let column = || shelbi_state::load_task("demo", "fix-login").unwrap().task.column;

        let ((took, asked), during, marker_kept) = with_bin_on_path(&home, || {
            std::fs::write(home.join("down"), "").unwrap();
            write_marker(&project, "fix-login\n");
            let took = tick(Duration::from_secs(1));
            let kept = crate::workspace::workspace_ready_marker(machine, &project.workspaces[0]).exists();
            let during = column();
            std::fs::remove_file(home.join("down")).unwrap();
            assert!(tick(Duration::from_secs(60)).1);
            (took, during, kept)
        });
        let (after, origin, local) = (column(), rev(&bare, branch), rev(&wt, branch));
        let events = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
        assert!(took < Duration::from_secs(15), "the poll that got nothing took {took:?}");
        assert!(!asked, "a poll that saw nothing doesn't count as one that found no marker");
        assert!(marker_kept);
        assert_eq!((during, after), (Column::in_progress(), Column::review()), "{events}");
        assert_eq!(origin, local, "with its work on origin");
    }

    /// The same for a move by hand of an issue on another machine: refused with
    /// the reason while the machine can't be reached, and pushed once it can.
    #[cfg(unix)]
    #[test]
    fn a_move_to_review_by_hand_pushes_from_another_machine_or_says_why_not() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("hand-move-remote");
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/fix-login";
        let (project, wt, bare) = over_ssh(&home, branch);
        let task = assigned_on(branch);
        let publish = || publish_branch_for_hand_move(&project, &default_workflow(), &task);
        let (refused, pushed) = with_bin_on_path(&home, || {
            std::fs::write(home.join("refused"), "").unwrap();
            let refused = publish();
            std::fs::remove_file(home.join("refused")).unwrap();
            (refused, publish())
        });
        let (origin, local) = (rev(&bare, branch), rev(&wt, branch));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(
            refused.unwrap_err(),
            "couldn't check alpha on mac2 for commits that aren't pushed \
             (No route to host)"
        );
        assert_eq!(pushed, Ok(()));
        assert_eq!(origin, local);
    }

    fn rev(dir: &std::path::Path, rev: &str) -> String {
        String::from_utf8_lossy(&git_in(dir, &["rev-parse", rev]).stdout).trim().to_string()
    }

    /// The `dt-figma-qa-activity` incident: a task is handed off (Shelbi pushes
    /// its branch), its workspace then runs a *different* task (whose push
    /// overwrote the old single-slot provenance), and the first task is bounced
    /// back to the same workspace, where the worker rebases onto a moved base.
    /// The rebased branch is a rework of Shelbi's own earlier push, so the
    /// handoff must force-push it (with lease) and reach review, not block on
    /// `not_pushed_by_shelbi`. With `forget_sidecar` the workspace's provenance
    /// sidecar is gone entirely (a bounce to a different workspace, or a sidecar
    /// written by an older build), and `events.log` alone must vouch for the tip.
    fn redispatched_rebased_push_force_pushes(forget_sidecar: bool) {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-bounce-push-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let (project, wt, bare) = push_fixture(&home, "shelbi/fix-login");

        // 1. First handoff: Shelbi pushes the branch and the task reaches review.
        ready_handoff_tick(&project, "fix-login", "shelbi/fix-login");
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::review()
        );
        let first_push = rev(&bare, "shelbi/fix-login");
        assert_eq!(first_push, rev(&wt, "shelbi/fix-login"));

        // 2. The same workspace runs another task and hands it off too.
        assert!(git_in(&wt, &["checkout", "-q", "-b", "shelbi/other", "main"]).status.success());
        std::fs::write(wt.join("other.txt"), "other\n").unwrap();
        assert!(git_in(&wt, &["add", "other.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "other work"]).status.success());
        ready_handoff_tick(&project, "other", "shelbi/other");
        assert_eq!(
            shelbi_state::load_task("demo", "other").unwrap().task.column,
            Column::review()
        );
        if forget_sidecar {
            let sidecar = crate::workspace::workspace_pushed_tip_marker(
                &project.machines[0],
                &project.workspaces[0],
            );
            std::fs::remove_file(&sidecar).unwrap();
        }

        // 3. A sibling merge moves main on origin.
        let main_clone = home.join("repo");
        std::fs::write(main_clone.join("sibling.txt"), "sibling\n").unwrap();
        assert!(git_in(&main_clone, &["add", "sibling.txt"]).status.success());
        assert!(git_in(&main_clone, &["commit", "-q", "-m", "sibling merge"]).status.success());
        assert!(git_in(&main_clone, &["push", "-q", "origin", "main"]).status.success());

        // 4. The task bounces back to the workspace; the worker rebases its
        //    branch onto the new base (rewriting Shelbi's pushed commit) and
        //    writes the ready marker again.
        assert!(git_in(&wt, &["checkout", "-q", "shelbi/fix-login"]).status.success());
        assert!(git_in(&wt, &["fetch", "-q", "origin"]).status.success());
        assert!(git_in(&wt, &["rebase", "-q", "origin/main"]).status.success());
        let rebased = rev(&wt, "shelbi/fix-login");
        assert_ne!(rebased, first_push);
        ready_handoff_tick(&project, "fix-login", "shelbi/fix-login");

        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::review(),
            "the rebased rework of Shelbi's own push must hand off",
        );
        assert_eq!(
            rev(&bare, "shelbi/fix-login"),
            rebased,
            "origin must carry the rebased tip",
        );
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" push task=fix-login ")
                && l.contains(" status=force-pushed ")),
            "the rebased push must be a force-push; log: {log:?}",
        );
        assert!(
            !log.lines().any(|l| l.contains(" status=blocked ")),
            "nothing may block; log: {log:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn redispatch_after_handoff_then_rebased_push_force_pushes() {
        redispatched_rebased_push_force_pushes(false);
    }

    #[test]
    fn redispatch_rebased_push_trusts_events_log_without_a_sidecar() {
        redispatched_rebased_push_force_pushes(true);
    }

    #[test]
    fn ready_marker_refused_when_worktree_has_uncommitted_changes() {
        // A worker that writes the ready marker with uncommitted work must NOT
        // be handed off: the card stays in-progress, the marker is retained (so
        // the handoff auto-proceeds once it commits), a `status=refused
        // reason=uncommitted-changes files=N` event is logged, and the worker is
        // nudged in its pane. Shelbi's own `.claude/`/`.shelbi/` footprint must
        // NOT count toward the dirty tally. The refusal is deduped — a second
        // tick on the unchanged worktree neither re-logs nor re-nudges (no
        // open_pr / refusal loop).
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-dirty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());

        // Worktree on the task branch with one real commit ahead of main (so the
        // only possible refusal is the dirty tree, not no-commits-ahead).
        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "shelbi/fix-login", wt.to_str().unwrap(), "main"],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "v0\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"]).status.success());

        // One uncommitted USER change, plus shelbi's own footprint that must be
        // ignored: the ready marker (written below) under `.claude/`, and a
        // `.shelbi/` scratch file.
        std::fs::write(wt.join("work.txt"), "v1 dirty\n").unwrap();
        std::fs::create_dir_all(wt.join(".shelbi")).unwrap();
        std::fs::write(wt.join(".shelbi").join("pr-body.md"), "pr\n").unwrap();

        let mut task = in_progress_task("fix-login", "alpha");
        task.branch = Some("shelbi/fix-login".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let marker = write_marker(&project, "fix-login\n");

        let run = || {
            maybe_apply_ready_handoff(
                &project,
                &project.workspaces[0],
                &project.machines[0],
                &Host::Local,
                &SessionTarget::slot("s", "w"),
            );
        };
        run();

        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::in_progress(),
            "a dirty worktree must leave the task in-progress, not hand it off",
        );
        assert!(marker.exists(), "the ready marker must be retained so the handoff auto-retries");

        let refused: Vec<String> = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap()
            .lines()
            .filter(|l| l.contains(" task=fix-login ") && l.contains(" status=refused "))
            .map(str::to_string)
            .collect();
        assert_eq!(refused.len(), 1, "exactly one refusal line expected; got: {refused:?}");
        assert!(
            refused[0].contains(" reason=uncommitted-changes ") && refused[0].contains(" files=1"),
            "refusal must name the reason and count only the one USER file (shelbi's own \
             `.claude/`/`.shelbi/` files excluded); line: {}",
            refused[0],
        );

        // The worker was nudged in its pane via the durable message log.
        let msg_log = wt.join(".shelbi").join("messages").join("fix-login.log");
        let msg_body = std::fs::read_to_string(&msg_log).unwrap_or_default();
        assert!(
            msg_body.contains("\"kind\":\"directive\"") && msg_body.contains("Handoff refused"),
            "worker must get a directive message explaining the refusal; log: {msg_body:?}",
        );

        // Dedupe: a second unchanged tick neither re-logs nor re-nudges.
        run();
        let refused_after: usize = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap()
            .lines()
            .filter(|l| l.contains(" task=fix-login ") && l.contains(" status=refused "))
            .count();
        assert_eq!(refused_after, 1, "a repeat refusal on the unchanged worktree must be deduped");
        assert_eq!(
            std::fs::read_to_string(&msg_log).unwrap_or_default().matches("Handoff refused").count(),
            1,
            "the worker must not be re-nudged every tick",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A plan-shaped workflow: no edge pushes, opens a PR, or merges.
    const NO_BRANCH_WORKFLOW: &str = r#"
name: plan
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review,      owner: user }
  - { id: done,        owner: user }
  - { id: canceled,    owner: user }
transitions:
  - { from: in-progress, to: canceled, actions: [delete_branch] }
"#;

    /// The same, said outright: `produces: result` and no `transitions:`.
    const RESULT_WORKFLOW: &str = r#"
name: plan
produces: result
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review,      owner: user }
  - { id: done,        owner: user }
  - { id: canceled,    owner: user }
"#;

    /// The events logged for `task`.
    fn task_events(task: &str) -> Vec<String> {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(&format!(" task={task} ")))
            .map(str::to_string)
            .collect()
    }

    /// Write `text` as the worktree's result for `task`, stamped for it as
    /// dispatch would.
    fn write_worktree_result(wt: &std::path::Path, task: &str, text: &str) {
        std::fs::create_dir_all(wt.join(".shelbi")).unwrap();
        std::fs::write(wt.join(".shelbi/pr-body-task"), format!("{task}\n")).unwrap();
        std::fs::write(wt.join(".shelbi/result.md"), text).unwrap();
    }

    /// A fresh home with the push fixture, its worktree reset to `main` (no
    /// commits ahead), `workflow` saved as `plan` and `deploy` in progress on
    /// it. Returns the project, the worktree and the home to remove.
    fn result_fixture(tag: &str, workflow: &str) -> (Project, std::path::PathBuf, std::path::PathBuf) {
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-result-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/deploy";
        let (project, wt, _bare) = push_fixture(&home, branch);
        assert!(git_in(&wt, &["reset", "-q", "--hard", "main"]).status.success());
        shelbi_state::save_project(&project).unwrap();
        write_project_workflow("plan", workflow);
        let mut task = in_progress_task("deploy", "alpha");
        task.workflow = Some("plan".into());
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        (project, wt, home)
    }

    fn handoff_tick(project: &Project) {
        maybe_apply_ready_handoff(
            project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
    }

    fn column_of(id: &str) -> Column {
        shelbi_state::load_task("demo", id).unwrap().task.column
    }

    fn result_lines(task: &str, needle: &str) -> usize {
        task_events(task).iter().filter(|l| l.contains(" result project=demo ") && l.contains(needle)).count()
    }

    #[test]
    fn a_declared_result_handoff_is_refused_once_per_reason_and_deletes_nothing() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (project, wt, home) = result_fixture("refuse", RESULT_WORKFLOW);
        let marker = write_marker(&project, "deploy\n");

        // No result: refused, once, however many ticks it waits.
        handoff_tick(&project);
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress());
        assert!(marker.exists(), "the marker waits for the result");
        assert_eq!(result_lines("deploy", "status=refused reason=no-result"), 1, "{:?}", task_events("deploy"));
        let messages = std::fs::read_to_string(wt.join(".shelbi/messages/deploy.log")).unwrap();
        assert_eq!(messages.matches("has no `.shelbi/result.md`").count(), 1, "{messages}");

        // A result, but a changed file too: refused for that, and the file stays.
        write_worktree_result(&wt, "deploy", "---\noutcome: succeeded\n---\nDeployed v1.8.2.\n");
        std::fs::write(wt.join("notes.txt"), "scratch\n").unwrap();
        handoff_tick(&project);
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress());
        assert_eq!(result_lines("deploy", "status=refused reason=unexpected-changes"), 1);
        assert!(wt.join("notes.txt").exists(), "nothing is deleted");
        assert!(wt.join(".shelbi/result.md").exists());
        assert!(shelbi_state::latest_result("demo", "deploy").unwrap().is_none(), "nothing saved yet");

        // Cleaned up: it hands off, saved as round 1, and the worktree copy goes.
        std::fs::remove_file(wt.join("notes.txt")).unwrap();
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::review(), "{:?}", task_events("deploy"));
        assert!(!marker.exists());
        assert!(!wt.join(".shelbi/result.md").exists());
        let saved = shelbi_state::latest_result("demo", "deploy").unwrap().unwrap();
        assert_eq!(saved.round, 1);
        assert_eq!(saved.workspace.as_deref(), Some("alpha"));
        assert_eq!(saved.result.summary(), "Deployed v1.8.2.");
        assert_eq!(result_lines("deploy", "status=saved round=1 outcome=succeeded"), 1);
        // A local issue keeps its result on the hub: no comment to post.
        assert!(shelbi_state::results::pending_comments("demo").is_empty());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The hub takes a result only from an ordinary file in the worktree.
    #[cfg(unix)]
    #[test]
    fn a_result_that_is_not_an_ordinary_file_is_refused_until_it_is_one() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (project, wt, home) = result_fixture("not-ordinary", RESULT_WORKFLOW);
        let marker = write_marker(&project, "deploy\n");
        let elsewhere = home.join("elsewhere.md");
        std::fs::write(&elsewhere, "Not the worker's result.\n").unwrap();
        write_worktree_result(&wt, "deploy", "");
        let file = wt.join(".shelbi/result.md");
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        let messages = || std::fs::read_to_string(wt.join(".shelbi/messages/deploy.log")).unwrap_or_default();

        handoff_tick(&project);
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress());
        assert!(shelbi_state::latest_result("demo", "deploy").unwrap().is_none(), "nothing is saved");
        assert!(marker.exists(), "the marker waits for the result");
        assert_eq!(result_lines("deploy", "status=refused reason=invalid-result"), 1, "{:?}", task_events("deploy"));
        assert_eq!(messages().matches("`.shelbi/result.md` is a link").count(), 1, "{}", messages());

        // Another problem with the same file is news to the worker.
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, vec![b'a'; 300 * 1024]).unwrap();
        handoff_tick(&project);
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress());
        assert_eq!(messages().matches("`.shelbi/result.md` is over 256 KiB").count(), 1, "{}", messages());

        // An ordinary file goes through.
        std::fs::write(&file, "Deployed v1.8.2.\n").unwrap();
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::review(), "{:?}", task_events("deploy"));
        assert_eq!(shelbi_state::latest_result("demo", "deploy").unwrap().unwrap().result.body, "Deployed v1.8.2.");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The same over SSH: an ordinary result and PR description are taken, a
    /// link isn't, and a machine that doesn't answer is no reason to refuse.
    #[cfg(unix)]
    #[test]
    fn a_result_on_another_machine_is_taken_only_from_an_ordinary_file() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("result-over-ssh");
        std::env::set_var("SHELBI_HOME", &home);
        let branch = "shelbi/deploy";
        let (project, wt, _bare) = over_ssh(&home, branch);
        assert!(git_in(&wt, &["reset", "-q", "--hard", "main"]).status.success());
        shelbi_state::save_project(&project).unwrap();
        write_project_workflow("plan", RESULT_WORKFLOW);
        let mut task = in_progress_task("deploy", "alpha");
        task.workflow = Some("plan".into());
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let machine = &project.machines[0];
        let host = machine.host();
        assert!(!host.is_local());
        let tick = || {
            let addr = SessionTarget::slot("s", "w");
            maybe_apply_ready_handoff(&project, &project.workspaces[0], machine, &host, &addr);
        };
        let read = || crate::result_handoff::read_worktree_result(&host, &wt, "deploy");
        let describe = || crate::git::compose_pr_body(&host, &wt.to_string_lossy(), "deploy", "The issue.", "/t.md");

        write_worktree_result(&wt, "deploy", "Deployed v1.8.2.\n");
        std::fs::write(wt.join(".shelbi/pr-body.md"), "My \"own\" words, $HOME and all.\n").unwrap();
        let elsewhere = home.join("elsewhere.md");
        std::fs::write(&elsewhere, "Not the worker's.\n").unwrap();
        write_marker(&project, "deploy\n");
        with_bin_on_path(&home, || {
            assert!(describe().starts_with("My \"own\" words, $HOME and all.\n\n---\n"));
            std::fs::write(home.join("refused"), "").unwrap();
            assert_eq!(read(), crate::result_handoff::WorktreeResult::Unreadable);
            std::fs::remove_file(home.join("refused")).unwrap();

            for file in ["result.md", "pr-body.md"] {
                let file = wt.join(".shelbi").join(file);
                std::fs::remove_file(&file).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
            }
            assert!(describe().starts_with("The issue.\n\n---\n"));
            tick();
            assert_eq!(column_of("deploy"), Column::in_progress());
            assert!(shelbi_state::latest_result("demo", "deploy").unwrap().is_none());

            std::fs::remove_file(wt.join(".shelbi/result.md")).unwrap();
            std::fs::write(wt.join(".shelbi/result.md"), "Deployed v1.8.2.\n").unwrap();
            tick();
        });
        assert_eq!(column_of("deploy"), Column::review(), "{:?}", task_events("deploy"));
        assert_eq!(shelbi_state::latest_result("demo", "deploy").unwrap().unwrap().result.body, "Deployed v1.8.2.");
        let messages = std::fs::read_to_string(wt.join(".shelbi/messages/deploy.log")).unwrap();
        for file in ["result.md", "pr-body.md"] {
            assert_eq!(messages.matches(&format!("`.shelbi/{file}` is a link")).count(), 1, "{messages}");
        }

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_branchless_issues_result_is_handed_off_with_no_rebase_or_push() {
        // What dispatch leaves for a `produces: result` issue: the base checked
        // out detached, and no branch by the name the issue would have had.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (project, wt, home) = result_fixture("detached", RESULT_WORKFLOW);
        assert!(git_in(&wt, &["checkout", "-q", "--detach", "main"]).status.success());
        assert!(git_in(&wt, &["branch", "-q", "-D", "shelbi/deploy"]).status.success());
        write_worktree_result(&wt, "deploy", "Deployed v1.8.2.\n");
        write_marker(&project, "deploy\n");

        handoff_tick(&project);
        let events = task_events("deploy");
        assert_eq!(column_of("deploy"), Column::review(), "{events:?}");
        assert!(!events.iter().any(|l| l.contains(" push ") || l.contains(" rebase ")), "{events:?}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_commit_on_a_branchless_issues_detached_checkout_is_refused() {
        // A `produces: result` issue's worktree is detached at the base, so a
        // commit the worker makes anyway is on `HEAD`, not on any branch.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (project, wt, home) = result_fixture("detached-commit", RESULT_WORKFLOW);
        assert!(git_in(&wt, &["checkout", "-q", "--detach", "main"]).status.success());
        std::fs::write(wt.join("plan.md"), "a plan\n").unwrap();
        assert!(git_in(&wt, &["add", "plan.md"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "a plan"]).status.success());
        write_worktree_result(&wt, "deploy", "Planned it.\n");
        write_marker(&project, "deploy\n");

        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress());
        assert_eq!(result_lines("deploy", "status=refused reason=unexpected-changes"), 1, "{:?}", task_events("deploy"));
        let messages = std::fs::read_to_string(wt.join(".shelbi/messages/deploy.log")).unwrap();
        assert!(messages.contains("1 commit(s)"), "{messages}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A result workflow with no review status: done is the next stop.
    const RESULT_NO_REVIEW_WORKFLOW: &str = r#"
name: plan
produces: result
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: done,        owner: user }
  - { id: canceled,    owner: user }
"#;

    #[test]
    fn with_no_review_status_a_failed_result_stays_and_a_succeeded_one_is_done() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let (project, wt, home) = result_fixture("no-review", RESULT_NO_REVIEW_WORKFLOW);

        write_worktree_result(&wt, "deploy", "---\noutcome: failed\n---\nHealth checks failed.\n");
        let marker = write_marker(&project, "deploy\n");
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::in_progress(), "a failure isn't done");
        assert!(!marker.exists(), "the marker is consumed, so it doesn't loop");
        assert!(!wt.join(".shelbi/result.md").exists());
        assert_eq!(
            result_lines("deploy", "status=needs-attention round=1 outcome=failed reason=not-succeeded"),
            1,
            "the orchestrator is told: {:?}",
            task_events("deploy"),
        );

        write_worktree_result(&wt, "deploy", "Deployed on the second try.\n");
        write_marker(&project, "deploy\n");
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::done(), "{:?}", task_events("deploy"));
        let rounds = shelbi_state::list_results("demo", "deploy").unwrap();
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[1].result.outcome, shelbi_core::ResultOutcome::Succeeded);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_result_workflows_run_command_runs_in_the_project_folder_with_the_result() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        // The command writes to a relative path, so the file landing in the
        // project folder is what proves the working directory. Comparing
        // `$PWD` instead would need a path translation on Windows (Git Bash
        // prints `/c/Users/...`), and a host path in the YAML would need its
        // backslashes escaped.
        let workflow = format!(
            "{RESULT_WORKFLOW}transitions:\n  - from: in-progress\n    to: review\n    run:\n      \
             - \"printf '%s\\\\n' \\\"$SHELBI_RESULT\\\" > run.out\"\n"
        );
        let (project, wt, home) = result_fixture("run", &workflow);
        write_worktree_result(&wt, "deploy", "Ready to ship v1.8.2.\n");
        write_marker(&project, "deploy\n");
        handoff_tick(&project);
        assert_eq!(column_of("deploy"), Column::review(), "{:?}", task_events("deploy"));

        let out = project.machines[0].work_dir.join("run.out");
        let ran = std::fs::read_to_string(&out).expect("the run: command ran in the project folder");
        let saved = shelbi_state::latest_result("demo", "deploy").unwrap().unwrap();
        assert_eq!(ran.lines().next(), Some(saved.path.to_str().unwrap()), "{ran}");
        assert!(!wt.join("run.out").exists(), "it didn't run in the workspace");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_no_branch_issue_reaches_review_with_zero_commits_and_done_without_a_merge() {
        zero_commits_reach_review_then_done(NO_BRANCH_WORKFLOW);
    }

    #[test]
    fn a_result_workflow_needs_no_transitions_to_hand_off_with_zero_commits() {
        zero_commits_reach_review_then_done(RESULT_WORKFLOW);
    }

    fn zero_commits_reach_review_then_done(workflow: &str) {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-nobranch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let branch = "shelbi/write-plan";
        let (project, wt, bare) = push_fixture(&home, branch);
        assert!(git_in(&wt, &["reset", "-q", "--hard", "main"]).status.success());
        shelbi_state::save_project(&project).unwrap();
        write_project_workflow("plan", workflow);

        let mut task = in_progress_task("write-plan", "alpha");
        task.workflow = Some("plan".into());
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        write_worktree_result(&wt, "write-plan", "Plan written: docs:Plans/x.md\n");
        let marker = write_marker(&project, "write-plan\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "write-plan").unwrap().task.column,
            Column::review(),
            "events: {:?}",
            task_events("write-plan"),
        );
        assert!(!marker.exists(), "the handoff consumes the marker");
        let saved = shelbi_state::latest_result("demo", "write-plan").unwrap().expect("the result is saved");
        assert_eq!((saved.round, saved.result.summary()), (1, "Plan written: docs:Plans/x.md"));
        assert!(!wt.join(".shelbi/result.md").exists(), "the hub took the worktree's copy");
        let on_origin = std::process::Command::new("git")
            .arg("-C")
            .arg(&bare)
            .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
            .output()
            .unwrap();
        assert!(!on_origin.status.success(), "no empty branch may reach origin");
        let handoff = task_events("write-plan");
        assert!(
            !handoff.iter().any(|l| l.contains(" status=refused ") || l.contains(" push task=")),
            "{handoff:?}",
        );

        // Accepting it crosses an edge with no merge, so nothing tries to merge.
        let outcome = crate::transition::move_issue(
            &crate::transition::MoveRequest {
                project: "demo",
                id: "write-plan",
                to: "done",
                reason: "user:cli",
                workspace_fallback: "cli",
                skip_transition_actions: false,
            },
            &mut |warning| panic!("unexpected warning: {warning:?}"),
        )
        .unwrap();
        assert_eq!(outcome.column, Column::done());
        assert_eq!(outcome.merge, None);
        assert_eq!(
            shelbi_state::load_task("demo", "write-plan").unwrap().task.column,
            Column::done(),
        );
        let events = task_events("write-plan");
        assert!(!events.iter().any(|l| l.contains(" merge ")), "{events:?}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_commit_on_a_no_branch_workflow_is_still_pushed_at_handoff() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-nobranch-commit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let branch = "shelbi/write-plan";
        let (project, wt, bare) = push_fixture(&home, branch);
        write_project_workflow("plan", NO_BRANCH_WORKFLOW);
        let mut task = in_progress_task("write-plan", "alpha");
        task.workflow = Some("plan".into());
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        write_marker(&project, "write-plan\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "write-plan").unwrap().task.column,
            Column::review(),
        );
        assert_eq!(
            rev(&bare, &format!("refs/heads/{branch}")),
            rev(&wt, "HEAD"),
            "the worker's commit must reach origin",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_workflow_that_pushes_at_handoff_still_refuses_a_no_commit_handoff() {
        // The `app` shape: `in-progress -> review` pushes and opens a PR, so the
        // no-branch carve-out must not reach it.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-app-refuses-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let branch = "shelbi/write-plan";
        let (project, wt, _bare) = push_fixture(&home, branch);
        assert!(git_in(&wt, &["reset", "-q", "--hard", "main"]).status.success());
        write_project_workflow(
            "app",
            r#"
name: app
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review,      owner: user }
  - { id: done,        owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [push_branch, merge] }
"#,
        );
        let mut task = in_progress_task("write-plan", "alpha");
        task.workflow = Some("app".into());
        task.branch = Some(branch.into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let marker = write_marker(&project, "write-plan\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "write-plan").unwrap().task.column,
            Column::in_progress(),
        );
        assert!(marker.exists(), "the refusal keeps the marker");
        let events = task_events("write-plan");
        assert!(
            events.iter().any(|l| l.contains(" status=refused ")
                && l.contains(" reason=no-commits-ahead")),
            "{events:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ready_marker_refused_when_branch_has_no_commits_ahead() {
        // A ready marker on a branch with zero commits ahead of its base (an
        // empty branch whose tip equals base) must be refused before the push /
        // open_pr — not turned into a no-op PR. Task stays in-progress, marker
        // retained, `reason=no-commits-ahead` logged.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-noahead-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());

        // Worktree on a branch cut from main with NO new commits: tip == main.
        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "shelbi/fix-login", wt.to_str().unwrap(), "main"],
        )
        .status
        .success());

        let mut task = in_progress_task("fix-login", "alpha");
        task.branch = Some("shelbi/fix-login".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        let marker = write_marker(&project, "fix-login\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::in_progress(),
            "an empty branch must leave the task in-progress, not open a no-op PR",
        );
        assert!(marker.exists(), "the ready marker must be retained");
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" task=fix-login ")
                && l.contains(" status=refused ")
                && l.contains(" reason=no-commits-ahead")),
            "a no-commits-ahead refusal must be logged; log: {log:?}",
        );
        assert!(
            !log.lines().any(|l| l.contains(" task=fix-login ") && l.contains(" in_progress -> review ")),
            "no review transition must be logged; log: {log:?}",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_marker_detach_failure_still_leaves_task_in_handoff() {
        // A detach failure must not roll back or block the handoff: the task
        // stays promoted and the failure is emitted as a traceable
        // `reason=worktree-detach-failed` event.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-detachfail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // A worktree dir whose `.git` is present-but-invalid: the existence
        // probe passes, but `git checkout --detach` fails — simulating a broken
        // worktree the handoff must survive.
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /nonexistent\n").unwrap();

        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        let marker = write_marker(&project, "fix-login\n");

        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        // Handoff still stands despite the detach failure.
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::review(),
            "handoff must not roll back on a detach failure"
        );
        assert!(!marker.exists(), "marker should still be consumed");

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" worktree-detach ")
                && l.contains(" task=fix-login ")
                && l.contains("reason=worktree-detach-failed")),
            "a detach failure must be traceably logged; log: {log:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_handoff_leaves_task_in_progress_when_open_pr_action_fails() {
        // The incident: the pre-handoff push lands and the card advances to
        // review, but the transition's `open_pr` fails on a flaky path — leaving
        // a review card with no PR and no signal. The fix gates the advance on
        // the edge's actions, so a failing `open_pr` keeps the card in-progress
        // with the marker in place to retry, and records a
        // `handoff-action-failed action=open_pr` line so the deferral is visible.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-openprfail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Main clone + a bare origin it pushes `main` to, so the pre-handoff
        // push succeeds and only `open_pr` is left to fail.
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.email", "test@shelbi.local"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.name", "Shelbi Test"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"]).status.success());

        // Workspace worktree on the task branch with a commit of its own; NOT
        // pushed here — the handoff push publishes it, after which the
        // transition's `push_branch` no-ops and only `open_pr` runs.
        let mut project = local_project(&work_dir);
        // On GitHub by setting: the origin is a path, and `gh` is the one that fails.
        project.git.host = Some(shelbi_core::GitHost::Github);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "shelbi/fix-login", wt.to_str().unwrap(), "main"],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "v0\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"]).status.success());

        write_project_workflow(
            "task",
            r#"
name: task
git:
  base_branch: main
  merge_strategy: squash
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer    }
  - { id: review,      owner: user,  agent: orchestrator }
  - { id: done,        owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [merge] }
"#,
        );
        let mut task = in_progress_task("fix-login", "alpha");
        task.workflow = Some("task".into());
        task.branch = Some("shelbi/fix-login".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();

        // A `gh` stub that FAILS `pr list`, so `open_pr`'s idempotency lookup
        // errors and the action fails deterministically regardless of whether a
        // real `gh` is on the machine. `run_in_dir` sources `~/.profile`, so
        // prepending the stub dir there (with HOME pinned) shadows `gh` while
        // real `git` still resolves from the system PATH.
        let bin = home.join("stub-bin");
        std::fs::create_dir_all(&bin).unwrap();
        shelbi_state::test_support::write_executable(
            bin.join("gh"),
            "#!/bin/sh\ncase \"$*\" in\n  *\"pr list\"*) echo 'no GitHub remote' >&2; exit 1 ;;\n  *) exit 1 ;;\nesac\n",
        );
        std::fs::write(
            home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_shell = std::env::var_os("SHELL");
        std::env::set_var("HOME", &home);
        std::env::set_var("SHELL", "/bin/sh");

        let marker = write_marker(&project, "fix-login\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }

        // The card stays in-progress and the marker is retained for a retry.
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::in_progress(),
            "a failed open_pr action must leave the card in-progress, not advance to review with no PR",
        );
        assert!(
            marker.exists(),
            "the ready marker must be retained so the edge retries next tick",
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" handoff-action-failed ")
                && l.contains(" task=fix-login ")
                && l.contains(" action=open_pr ")),
            "a handoff-action-failed action=open_pr line must be emitted; log: {log:?}",
        );
        assert!(
            !log.lines().any(|l| l.contains(" task=fix-login ")
                && l.contains(" in_progress -> review ")),
            "no review transition must be logged; log: {log:?}",
        );

        // The branch WAS published by the pre-handoff push (so the retry's
        // push_branch will no-op and only open_pr re-runs).
        assert!(
            git_in(&bare, &["rev-parse", "shelbi/fix-login"]).status.success(),
            "the pre-handoff push should have published the branch to origin",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Materialize a named workflow (reference form) plus the default
    /// `statuses.yaml` and bundled agents, so `load_task_workflow` resolves
    /// it through the real on-disk loader.
    fn write_project_workflow(name: &str, yaml: &str) {
        shelbi_state::materialize_default_agents("demo").unwrap();
        shelbi_state::save_project_statuses("demo", &shelbi_core::default_project_statuses())
            .unwrap();
        let path = shelbi_state::workflow_path("demo", name).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, yaml).unwrap();
    }

    /// Install a stub `gh` on the login-shell PATH that reports "no open PR"
    /// for `pr list` (so `merge` takes the hub-side fetch+merge path) and
    /// succeeds for anything else. Returns the previous `HOME`/`SHELL` so the
    /// caller can restore them. `run_in_dir` runs git/gh through a login shell
    /// that sources `~/.profile`, so pointing `HOME` at a tempdir whose
    /// `.profile` prepends the stub dir makes `gh` resolve to the stub while
    /// real `git` still resolves from the system PATH.
    fn install_gh_stub_no_pr(home: &std::path::Path) -> (Option<std::ffi::OsString>, Option<std::ffi::OsString>) {
        let bin = home.join("stub-bin");
        std::fs::create_dir_all(&bin).unwrap();
        shelbi_state::test_support::write_executable(
            bin.join("gh"),
            "#!/bin/sh\ncase \"$*\" in\n  *\"pr list\"*) : ;;\n  *) : ;;\nesac\nexit 0\n",
        );
        std::fs::write(
            home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_shell = std::env::var_os("SHELL");
        std::env::set_var("HOME", home);
        std::env::set_var("SHELL", "/bin/sh");
        (prev_home, prev_shell)
    }

    fn restore_home_shell(prev: (Option<std::ffi::OsString>, Option<std::ffi::OsString>)) {
        match prev.0 {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev.1 {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
    }

    #[test]
    fn handoffless_workflow_merges_into_workflow_base_branch_not_default() {
        // Regression for the merge-base-resolution incident: a handoff-less
        // subtask workflow whose `git.base_branch` is NOT the repo default
        // (`feature/x`, not `main`) must auto-advance to done by merging into
        // `feature/x` — advancing `origin/feature/x`, never `origin/main`.
        // Exercises the merge-transition path end-to-end (rebase names the
        // base, push, hub-side merge onto the workflow base, delete_branch).
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-automerge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Main clone + bare origin. Set a repo-local identity so the hub-side
        // merge's throwaway worktree (which shares this repo's config) can
        // commit the squash.
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.email", "test@shelbi.local"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.name", "Shelbi Test"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"]).status.success());

        // The workflow base branch `feature/x`, distinct from main, pushed to
        // origin. A commit of its own so main and feature/x truly diverge.
        assert!(git_in(&work_dir, &["checkout", "-q", "-b", "feature/x", "main"]).status.success());
        std::fs::write(work_dir.join("feature.txt"), "base\n").unwrap();
        assert!(git_in(&work_dir, &["add", "feature.txt"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "feature base"]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "feature/x"]).status.success());
        let main_tip_before =
            String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "main"]).stdout).trim().to_string();
        assert!(git_in(&work_dir, &["checkout", "-q", "main"]).status.success());

        // Workspace worktree cut from feature/x, on the task branch, with a
        // commit of its own. push_branch (in the handoff) puts it on origin.
        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "subtask/subtask-a", wt.to_str().unwrap(), "feature/x"],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"]).status.success());

        write_project_workflow(
            "subtask",
            r#"
name: subtask
git:
  base_branch: feature/x
  merge_strategy: squash
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer    }
  - { id: done,        owner: user }
transitions:
  - { from: todo, to: in-progress }
  - { from: in-progress, to: done, actions: [merge, delete_branch] }
"#,
        );
        let mut task = in_progress_task("subtask-a", "alpha");
        task.workflow = Some("subtask".into());
        task.branch = Some("subtask/subtask-a".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();

        let prev = install_gh_stub_no_pr(&home);
        let marker = write_marker(&project, "subtask-a\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
        restore_home_shell(prev);

        assert_eq!(
            shelbi_state::load_task("demo", "subtask-a")
                .unwrap()
                .task
                .column,
            Column::done(),
            "task should auto-advance along the merge edge once the merge lands"
        );
        assert!(!marker.exists(), "marker should be consumed (cleared)");

        // origin/feature/x advanced (carries the squash), origin/main did not.
        let feature_log =
            String::from_utf8_lossy(&git_in(&bare, &["log", "feature/x", "--format=%s"]).stdout)
                .to_string();
        // The squash is now titled after the branch's first commit (the
        // feature it introduces: `task work`), not the generic
        // `shelbi: merge <task> from <branch>` shape.
        assert!(
            feature_log.contains("task work"),
            "origin/feature/x must carry the squash merge; log: {feature_log:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "main"]).stdout).trim(),
            main_tip_before,
            "origin/main must NOT have advanced — the merge belongs on feature/x",
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        // The rebase event names the actual base branch it compared against.
        assert!(
            log.lines().any(|l| l.contains(" rebase ")
                && l.contains(" task=subtask-a ")
                && l.contains(" base=feature/x ")),
            "rebase event must name base=feature/x; log: {log:?}"
        );
        // A merge event records the landed integration (no silent no-op).
        assert!(
            log.lines().any(|l| l.contains(" merge ")
                && l.contains(" task=subtask-a ")
                && l.contains(" base=feature/x ")
                && l.contains(" status=ok ")),
            "a merge=ok event naming base=feature/x must be emitted; log: {log:?}"
        );
        // And the canonical column transition still lands.
        assert!(
            log.lines().any(|l| l.contains(" project=demo task=subtask-a ")
                && l.contains(" in_progress -> done ")
                && l.contains(" reason=workspace:ready-marker ")),
            "log: {log:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn handoffless_merge_failure_leaves_task_in_progress_and_emits_failed_event() {
        // Criterion: a merge that cannot run must fail the auto-advance
        // visibly — the task stays in-progress (NOT done) and a
        // `merge ... status=failed` event is emitted — rather than silently
        // marking the task done with nothing merged. Here the task branch is
        // never pushed to origin, so the hub-side merge refuses ("not on
        // origin"); with no origin at all it fails just as loudly.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-mergefail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.email", "test@shelbi.local"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.name", "Shelbi Test"]).status.success());
        std::fs::write(work_dir.join("README.md"), "# repo\n").unwrap();
        assert!(git_in(&work_dir, &["add", "README.md"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"]).status.success());
        assert!(git_in(&work_dir, &["checkout", "-q", "-b", "feature/x", "main"]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "feature/x"]).status.success());
        assert!(git_in(&work_dir, &["checkout", "-q", "main"]).status.success());

        let mut project = local_project(&work_dir);
        // On GitHub by setting: the origin is a path, and `gh` is the one that fails.
        project.git.host = Some(shelbi_core::GitHost::Github);
        let wt = crate::workspace::workspace_worktree(
            &project.machines[0],
            &project.workspaces[0],
        );
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "subtask/subtask-a", wt.to_str().unwrap(), "feature/x"],
        )
        .status
        .success());
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        assert!(git_in(&wt, &["add", "work.txt"]).status.success());
        assert!(git_in(&wt, &["commit", "-q", "-m", "task work"]).status.success());
        // Remove origin so BOTH the push gate and the merge fail: with no
        // remote to strand it on, the push is a clean `no-remote` (handoff
        // proceeds) and the merge then refuses because the branch is not on
        // origin — isolating the merge gate as the thing that blocks done.
        assert!(git_in(&work_dir, &["remote", "remove", "origin"]).status.success());

        write_project_workflow(
            "subtask",
            r#"
name: subtask
git:
  base_branch: feature/x
  merge_strategy: squash
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer    }
  - { id: done,        owner: user }
transitions:
  - { from: todo, to: in-progress }
  - { from: in-progress, to: done, actions: [merge, delete_branch] }
"#,
        );
        let mut task = in_progress_task("subtask-a", "alpha");
        task.workflow = Some("subtask".into());
        task.branch = Some("subtask/subtask-a".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();

        let prev = install_gh_stub_no_pr(&home);
        let marker = write_marker(&project, "subtask-a\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
        restore_home_shell(prev);

        assert_eq!(
            shelbi_state::load_task("demo", "subtask-a")
                .unwrap()
                .task
                .column,
            Column::in_progress(),
            "a failed merge must leave the task in-progress, not silently mark it done",
        );
        assert!(
            marker.exists(),
            "the ready marker must be retained so the merge retries next tick",
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" merge ")
                && l.contains(" task=subtask-a ")
                && l.contains(" status=failed ")),
            "a merge=failed event must be emitted; log: {log:?}"
        );
        assert!(
            !log.lines().any(|l| l.contains(" project=demo task=subtask-a ")
                && l.contains(" in_progress -> done ")),
            "no done transition must be logged when the merge failed; log: {log:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A subtask whose parent moved under it: `feature/x` is on origin, the
    /// worker's `subtask/subtask-a` was cut from it and edits `shared.txt`,
    /// then a sibling's change to the same line lands on `origin/feature/x`.
    /// Rebasing the subtask onto its parent now conflicts. Returns the
    /// project, the bare origin, the worker's worktree and the sibling tip.
    fn conflicting_subtask_fixture(
        home: &std::path::Path,
    ) -> (Project, std::path::PathBuf, std::path::PathBuf, String) {
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(git_in(&work_dir, &["init", "-q", "-b", "main"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.email", "test@shelbi.local"]).status.success());
        assert!(git_in(&work_dir, &["config", "user.name", "Shelbi Test"]).status.success());
        std::fs::write(work_dir.join("shared.txt"), "base\n").unwrap();
        assert!(git_in(&work_dir, &["add", "shared.txt"]).status.success());
        assert!(git_in(&work_dir, &["commit", "-q", "-m", "init"]).status.success());
        let bare = home.join("origin.git");
        assert!(std::process::Command::new("git")
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&bare)
            .output()
            .unwrap()
            .status
            .success());
        let bare_str = bare.to_string_lossy().into_owned();
        assert!(git_in(&work_dir, &["remote", "add", "origin", &bare_str]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "main"]).status.success());
        assert!(git_in(&work_dir, &["checkout", "-q", "-b", "feature/x", "main"]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "-u", "origin", "feature/x"]).status.success());

        let project = local_project(&work_dir);
        let wt = crate::workspace::workspace_worktree(&project.machines[0], &project.workspaces[0]);
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        assert!(git_in(
            &work_dir,
            &["worktree", "add", "-q", "-b", "subtask/subtask-a", wt.to_str().unwrap(), "feature/x"],
        )
        .status
        .success());
        std::fs::write(wt.join("shared.txt"), "subtask a\n").unwrap();
        assert!(git_in(&wt, &["commit", "-q", "-am", "task work"]).status.success());

        // A sibling merges into the parent after the subtask last rebased.
        std::fs::write(work_dir.join("shared.txt"), "sibling\n").unwrap();
        assert!(git_in(&work_dir, &["commit", "-q", "-am", "sibling work"]).status.success());
        assert!(git_in(&work_dir, &["push", "-q", "origin", "feature/x"]).status.success());
        assert!(git_in(&work_dir, &["checkout", "-q", "main"]).status.success());
        let sibling_tip = String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "feature/x"]).stdout)
            .trim()
            .to_string();

        write_project_workflow(
            "subtask",
            r#"
name: subtask
git:
  base_branch: feature/x
  merge_strategy: squash
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer    }
  - { id: done,        owner: user }
transitions:
  - { from: todo, to: in-progress }
  - { from: in-progress, to: done, actions: [merge, delete_branch] }
"#,
        );
        let mut task = in_progress_task("subtask-a", "alpha");
        task.workflow = Some("subtask".into());
        task.branch = Some("subtask/subtask-a".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();
        (project, bare, wt, sibling_tip)
    }

    fn fresh_test_home(tag: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    fn run_ready_handoff(project: &Project) {
        maybe_apply_ready_handoff(
            project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
    }

    #[test]
    fn subtask_rebase_conflict_prompts_the_worker_and_merges_once_it_hands_off_again() {
        // Criterion: a subtask merge that fails on `rebase_conflict` sends the
        // worker a directive naming the parent and its new tip, the
        // orchestrator gets a matchable event, and writing the ready marker
        // again after a manual rebase merges normally.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("rebase-conflict");
        std::env::set_var("SHELBI_HOME", &home);
        let (project, bare, wt, sibling_tip) = conflicting_subtask_fixture(&home);

        let prev = install_gh_stub_no_pr(&home);
        // The worker's session is up (idle at its prompt): it gets a prompt.
        crate::workspace::set_test_pane_liveness(Some(Liveness::Alive));
        crate::merge_conflict::test_prompts::capture();
        let marker = write_marker(&project, "subtask-a\n");
        run_ready_handoff(&project);
        let prompts = crate::merge_conflict::test_prompts::take();
        crate::workspace::set_test_pane_liveness(None);

        assert_eq!(
            shelbi_state::load_task("demo", "subtask-a").unwrap().task.column,
            Column::in_progress(),
            "a conflicted merge must leave the task in progress",
        );
        assert!(
            !marker.exists(),
            "the marker is cleared so the hub stops retrying while the worker rebases",
        );
        assert_eq!(
            String::from_utf8_lossy(&git_in(&bare, &["rev-parse", "feature/x"]).stdout).trim(),
            sibling_tip,
            "the parent must not move on a refused merge",
        );
        assert_eq!(
            String::from_utf8_lossy(&git_in(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]).stdout)
                .trim(),
            "subtask/subtask-a",
            "the worktree is back on the task branch for the worker",
        );

        assert_eq!(prompts.len(), 1, "exactly one directive: {prompts:?}");
        let (ws, body) = &prompts[0];
        assert_eq!(ws, "alpha");
        for needle in [
            "`feature/x` moved to",
            &sibling_tip[..12],
            "git rebase origin/feature/x",
            "resolve the conflicts",
            "git push --force-with-lease origin subtask/subtask-a",
            &marker.to_string_lossy(),
        ] {
            assert!(body.contains(needle), "directive missing {needle:?}: {body}");
        }
        // A live worker is prompted, not also queued on the message log.
        assert!(!wt.join(".shelbi/messages/subtask-a.log").exists());

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().any(|l| l.contains(" merge task=subtask-a ")
                && l.contains(" base=feature/x ")
                && l.contains(" status=failed reason=rebase_conflict ")
                && l.contains(&format!(" tip={sibling_tip} "))),
            "a matchable rebase_conflict merge event must be emitted; log: {log:?}"
        );

        // The worker does what it was told: rebase, resolve, push, hand off.
        assert!(git_in(&wt, &["fetch", "-q", "origin"]).status.success());
        assert!(!git_in(&wt, &["rebase", "origin/feature/x"]).status.success());
        std::fs::write(wt.join("shared.txt"), "sibling\nsubtask a\n").unwrap();
        assert!(git_in(&wt, &["add", "shared.txt"]).status.success());
        assert!(git_in(&wt, &["-c", "core.editor=true", "rebase", "--continue"]).status.success());
        assert!(git_in(
            &wt,
            &["push", "-q", "--force-with-lease", "origin", "subtask/subtask-a"],
        )
        .status
        .success());
        let marker = write_marker(&project, "subtask-a\n");
        run_ready_handoff(&project);
        restore_home_shell(prev);

        assert_eq!(
            shelbi_state::load_task("demo", "subtask-a").unwrap().task.column,
            Column::done(),
            "the second handoff merges normally",
        );
        assert!(!marker.exists());
        let merged = String::from_utf8_lossy(&git_in(&bare, &["show", "feature/x:shared.txt"]).stdout)
            .to_string();
        assert_eq!(merged, "sibling\nsubtask a\n", "the resolution lands on the parent");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn subtask_rebase_conflict_without_a_live_session_queues_the_directive() {
        // No session to type into: the directive goes on the worker's durable
        // message log, which it reads when it resumes.
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let _g = crate::test_lock::acquire();
        let home = fresh_test_home("rebase-conflict-queued");
        std::env::set_var("SHELBI_HOME", &home);
        let (project, _bare, wt, _sibling_tip) = conflicting_subtask_fixture(&home);

        let prev = install_gh_stub_no_pr(&home);
        crate::workspace::set_test_pane_liveness(Some(Liveness::Dead));
        crate::merge_conflict::test_prompts::capture();
        let marker = write_marker(&project, "subtask-a\n");
        run_ready_handoff(&project);
        let prompts = crate::merge_conflict::test_prompts::take();
        crate::workspace::set_test_pane_liveness(None);
        restore_home_shell(prev);

        assert!(prompts.is_empty(), "no session to prompt: {prompts:?}");
        assert!(!marker.exists());
        let messages =
            std::fs::read_to_string(wt.join(".shelbi/messages/subtask-a.log")).unwrap();
        let line: serde_json::Value =
            serde_json::from_str(messages.lines().next().unwrap()).unwrap();
        assert_eq!(line["kind"], "directive");
        let body = line["body"].as_str().unwrap();
        assert!(body.contains("git rebase origin/feature/x"), "{body}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn workflow_without_handoff_or_merge_edge_warns_and_clears_marker() {
        // Neither a handoff status nor a merge-firing edge out of the
        // active status — still a misconfiguration: the task stays put and
        // the marker is consumed so it doesn't re-log every tick.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-deadend-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        write_project_workflow(
            "deadend",
            r#"
name: deadend
statuses:
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer    }
  - { id: done,        owner: user }
transitions:
  - { from: todo, to: in-progress }
  - { from: in-progress, to: done }
"#,
        );
        let mut task = in_progress_task("stuck-a", "alpha");
        task.workflow = Some("deadend".into());
        shelbi_state::save_task("demo", &task, "body").unwrap();

        let marker = write_marker(&project, "stuck-a\n");
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );

        assert_eq!(
            shelbi_state::load_task("demo", "stuck-a")
                .unwrap()
                .task
                .column,
            Column::in_progress(),
            "task must stay in-progress when no advance target exists"
        );
        assert!(!marker.exists(), "misconfigured marker should be cleared");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn absent_review_marker_is_a_noop() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-noop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        // No marker on disk → task stays in progress.
        maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &SessionTarget::slot("s", "w"),
        );
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login")
                .unwrap()
                .task
                .column,
            Column::in_progress()
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_skips_first_tick_then_emits_when_quiet() {
        // The poller seeds `next_attempt` from "now" so the first tick
        // after start never fires (one full interval must pass first).
        // The second consideration, well past the interval and with no
        // recent events.log activity, emits exactly one heartbeat line.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-emit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        // Tight 1ms interval so the test doesn't have to sleep for the
        // real 3-minute default.
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));

        let mut hb = HeartbeatSchedule::default();
        // First call seeds the schedule and returns without writing.
        maybe_emit_heartbeat(&project, &mut hb, || true);
        assert!(
            hb.next_attempt.is_some(),
            "first tick must seed the schedule"
        );
        let log = shelbi_state::events_log_path().unwrap();
        assert!(
            !log.exists() || std::fs::read_to_string(&log).unwrap().is_empty(),
            "first tick must not emit a heartbeat"
        );

        // Wait past the interval, with no other writer touching the
        // log, and the next attempt emits one line.
        std::thread::sleep(Duration::from_millis(20));
        maybe_emit_heartbeat(&project, &mut hb, || true);
        let body = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = body.lines().filter(|l| l.contains("heartbeat")).collect();
        assert_eq!(lines.len(), 1, "expected one heartbeat line, got: {body:?}");
        // Empty backlog → zen_eligible=0; the one declared workspace ("alpha")
        // holds no active-category task → idle_workspaces=1. Both counts are
        // always present so the orchestrator's react-to-heartbeat rule can
        // parse them every tick.
        assert!(
            lines[0].contains(" project=demo heartbeat zen_eligible=0 idle_workspaces=1"),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zen_heartbeat_cue_only_fires_when_zen_is_on() {
        // Zen off (no state.json) → no cue at all, and any stale Zen cadence
        // counters are cleared so a later off→on re-enable starts fresh.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-zencue-off-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        let mut hb = HeartbeatSchedule {
            zen_heartbeats: 5,
            zen_last_reread: Some(Instant::now()),
            ..HeartbeatSchedule::default()
        };
        assert_eq!(zen_heartbeat_cue(&project, &mut hb, Instant::now()), None);
        assert_eq!(hb.zen_heartbeats, 0, "off must reset the summary counter");
        assert_eq!(hb.zen_last_reread, None, "off must reset the reread timer");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zen_heartbeat_cue_summary_and_reread_cadences() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-zencue-on-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        shelbi_state::set_zen_mode("demo", ZenModeState::On, "test").unwrap();
        shelbi_state::scaffold_zenmode("demo").unwrap();
        let summary = shelbi_state::read_zenmode_summary("demo").unwrap().unwrap();

        let mut hb = HeartbeatSchedule::default();
        let t0 = Instant::now();

        // Summary cadence: bare `zen=on` on the ticks in between, the one-line
        // summary on every ZEN_SUMMARY_EVERY_N_HEARTBEATS-th Zen heartbeat.
        // The first tick also seeds the reread timer.
        for i in 1..ZEN_SUMMARY_EVERY_N_HEARTBEATS {
            assert_eq!(
                zen_heartbeat_cue(&project, &mut hb, t0),
                Some(ZenHeartbeatCue::Plain),
                "heartbeat {i} should be plain"
            );
        }
        assert!(hb.zen_last_reread.is_some(), "first Zen tick seeds reread");
        assert_eq!(
            zen_heartbeat_cue(&project, &mut hb, t0),
            Some(ZenHeartbeatCue::Summary(summary.clone())),
            "Nth heartbeat carries the fresh summary"
        );

        // Reread cadence: once the interval elapses the next tick injects the
        // full re-read cue (subsuming the summary), then the timer resets so
        // the following tick is not another reread.
        let later = t0 + ZEN_REREAD_INTERVAL;
        assert_eq!(
            zen_heartbeat_cue(&project, &mut hb, later),
            Some(ZenHeartbeatCue::Reread),
        );
        assert!(
            !matches!(
                zen_heartbeat_cue(&project, &mut hb, later),
                Some(ZenHeartbeatCue::Reread)
            ),
            "reread must not fire twice back-to-back"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zen_heartbeat_cue_degrades_to_plain_when_zenmode_missing() {
        // Zen on but no zenmode.md on disk (e.g. before the next reload
        // materializes it): the summary tick degrades to a bare `zen=on`
        // rather than dropping the heartbeat.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-zencue-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        shelbi_state::set_zen_mode("demo", ZenModeState::On, "test").unwrap();
        // Deliberately do NOT scaffold zenmode.md.
        assert_eq!(shelbi_state::read_zenmode_summary("demo").unwrap(), None);

        let mut hb = HeartbeatSchedule::default();
        let t0 = Instant::now();
        for _ in 1..ZEN_SUMMARY_EVERY_N_HEARTBEATS {
            zen_heartbeat_cue(&project, &mut hb, t0);
        }
        // The summary tick lands on Plain because the file can't be read.
        assert_eq!(
            zen_heartbeat_cue(&project, &mut hb, t0),
            Some(ZenHeartbeatCue::Plain),
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_debounces_against_recent_activity() {
        // A workspace transition lands in events.log moments before the
        // heartbeat attempt — the heartbeat must skip this consideration
        // so active boards don't get padded with no-op lines.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-debounce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_secs(1));

        let mut hb = HeartbeatSchedule::default();
        // Seed.
        maybe_emit_heartbeat(&project, &mut hb, || true);
        // Force the next attempt to be due immediately, but write a real
        // event first so the reset-on-event debounce trips (events.log
        // advanced past our last — here, never-emitted — heartbeat).
        shelbi_state::append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
            .unwrap();
        hb.next_attempt = Some(Instant::now());

        maybe_emit_heartbeat(&project, &mut hb, || true);

        let log = shelbi_state::events_log_path().unwrap();
        let body = std::fs::read_to_string(&log).unwrap();
        let hb_lines: Vec<&str> = body.lines().filter(|l| l.contains("heartbeat")).collect();
        assert!(
            hb_lines.is_empty(),
            "debounce must skip emission when events.log was just written; log: {body:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_continues_across_a_zen_mode_toggle() {
        // Regression (durable-follower-silently-stalls): a `mode=zen` toggle
        // lands in events.log, which trips the reset-on-event debounce. That
        // debounce is bounded — a toggle may defer one emission by at most a
        // standard interval, but it must never silence the emitter. Live, the
        // heartbeat was observed to go quiet right after a zen toggle; this
        // pins the bound so a regression can't reintroduce a permanent stall.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-zen-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_secs(1));

        let mut hb = HeartbeatSchedule::default();
        // Seed the schedule.
        maybe_emit_heartbeat(&project, &mut hb, || true);

        // A zen-mode toggle lands on the stream — the exact event that was
        // observed to precede the heartbeat going silent.
        shelbi_state::append_zen_mode_event("demo", "off", "on", "user:palette").unwrap();

        // Advance past the bounded debounce window: the attempt is due and the
        // reset-on-event deadline (window_start + standard) has already passed,
        // so the safety net must win over the zen-toggle activity and emit.
        hb.window_start = Some(Instant::now() - Duration::from_secs(10));
        hb.next_attempt = Some(Instant::now() - Duration::from_secs(1));

        maybe_emit_heartbeat(&project, &mut hb, || true);

        let log = shelbi_state::events_log_path().unwrap();
        let body = std::fs::read_to_string(&log).unwrap();
        assert!(
            body.lines().any(|l| l.contains("heartbeat")),
            "a zen toggle must not silence the heartbeat emitter; log: {body:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A temp `SHELBI_HOME` with project `demo` on the awareness system (v2)
    /// and a 1ms heartbeat, so a v1 timer would fire on every tick.
    fn awareness_home(tag: &str) -> (std::path::PathBuf, Project) {
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-aw-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));
        project.orchestrator.awareness = AwarenessMode::Awareness;
        (home, project)
    }

    /// One supervisor tick's event-delivery passes, in production order.
    fn delivery_tick(project: &Project, hb: &mut HeartbeatSchedule, digest: &mut AwarenessDigest) {
        heartbeat_timer_tick(project, hb, digest, || true);
        if project.orchestrator_awareness() == AwarenessMode::Awareness {
            maybe_emit_awareness_digest(project, hb, digest);
        }
    }

    fn heartbeat_lines() -> Vec<String> {
        let log = shelbi_state::events_log_path().unwrap();
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| shelbi_state::EventEnvelope::from_log_line(l).kind == shelbi_state::EventKind::Heartbeat)
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn awareness_writes_no_heartbeat_on_a_quiet_board() {
        let _g = crate::test_lock::acquire();
        let (home, project) = awareness_home("quiet");
        // History from before the switch is never answered.
        shelbi_state::append_task_event(&project.name, "old", "task", Column::todo(), Column::in_progress(), "test")
            .unwrap();
        let mut hb = HeartbeatSchedule::default();
        let mut digest = AwarenessDigest::default();
        // Every tick is long past a 1ms heartbeat interval: v1 would emit.
        for _ in 0..10 {
            delivery_tick(&project, &mut hb, &mut digest);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Other lines that aren't board transitions don't call for a digest.
        shelbi_state::append_workspace_event(&project.name, "alpha", None, shelbi_state::WorkspaceState::Working)
            .ok();
        shelbi_state::append_task_event("other", "x", "task", Column::todo(), Column::in_progress(), "test").unwrap();
        for _ in 0..3 {
            delivery_tick(&project, &mut hb, &mut digest);
        }
        assert_eq!(heartbeat_lines(), Vec::<String>::new());
        assert!(hb.next_attempt.is_none(), "the v1 timer stands down");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn awareness_follows_a_transition_or_a_reminder_with_one_digest() {
        let _g = crate::test_lock::acquire();
        let (home, project) = awareness_home("digest");
        let mut hb = HeartbeatSchedule::default();
        let mut digest = AwarenessDigest::default();
        delivery_tick(&project, &mut hb, &mut digest); // seeds the cursor

        // A burst of two transitions within one tick: one digest.
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();
        shelbi_state::append_task_event(&project.name, "fix-login", "task", Column::todo(), Column::in_progress(), "test")
            .unwrap();
        shelbi_state::append_task_event(&project.name, "other", "task", Column::backlog(), Column::todo(), "test")
            .unwrap();
        delivery_tick(&project, &mut hb, &mut digest);
        let lines = heartbeat_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        // `alpha` holds the in-progress task: no idle workspace.
        assert!(
            lines[0].contains(" project=demo heartbeat zen_eligible=0 idle_workspaces=0"),
            "line: {}",
            lines[0]
        );
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(log.trim_end().ends_with(lines[0].as_str()), "the digest follows the transitions");

        // Quiet ticks after it: nothing more, the digest doesn't trigger itself.
        for _ in 0..3 {
            delivery_tick(&project, &mut hb, &mut digest);
        }
        assert_eq!(heartbeat_lines().len(), 1);

        // A reminder, a finished job, an overdue task: one digest each tick.
        shelbi_state::append_reminder_event(&project.name, "r-1", "check the heartbeat").unwrap();
        delivery_tick(&project, &mut hb, &mut digest);
        assert_eq!(heartbeat_lines().len(), 2);
        shelbi_state::append_task_overdue_event(
            &project.name,
            "fix-login",
            Duration::from_secs(600),
            Duration::from_secs(900),
            Some("alpha"),
        )
        .unwrap();
        delivery_tick(&project, &mut hb, &mut digest);
        assert_eq!(heartbeat_lines().len(), 3);

        // Back on the heartbeat (v1), the timer re-seeds: first tick quiet.
        let mut v1 = project.clone();
        v1.orchestrator.awareness = AwarenessMode::Heartbeat;
        delivery_tick(&v1, &mut hb, &mut digest);
        assert!(digest.cursor.is_none(), "v1 forgets the digest cursor");
        assert_eq!(heartbeat_lines().len(), 3);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_issue_reconcile_cadence_survives_the_awareness_system() {
        let work_dir = std::env::temp_dir();
        let mut project = local_project(&work_dir);
        project.orchestrator.awareness = AwarenessMode::Heartbeat;
        let defaults = (shelbi_core::HEARTBEAT_DEFAULT, Duration::from_secs(300));
        assert_eq!(issue_reconcile_bounds(&project), Some(defaults));
        project.heartbeat = shelbi_core::HeartbeatConfig::Off;
        assert_eq!(issue_reconcile_bounds(&project), None, "v1: heartbeat off disables the pass");
        project.orchestrator.awareness = AwarenessMode::Awareness;
        assert_eq!(issue_reconcile_bounds(&project), Some(defaults), "v2 keeps its own timer");
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_secs(90));
        assert_eq!(issue_reconcile_bounds(&project), Some((Duration::from_secs(90), Duration::from_secs(300))));
    }

    #[test]
    fn a_runner_with_no_awareness_delivery_keeps_the_periodic_heartbeat() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!("shelbi-poller-pi-hb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));
        // The default (awareness), on a runner it can't reach. Pi (like
        // Antigravity) has no delivery path; Grok does, and is covered below.
        project.orchestrator.awareness = AwarenessMode::Awareness;
        project.orchestrator.runner = "pi".into();
        project.agent_runners.remove("pi");
        assert_eq!(project.orchestrator_awareness(), AwarenessMode::Heartbeat);

        let mut hb = HeartbeatSchedule::default();
        let mut digest = AwarenessDigest::default();
        // The first tick seeds the timer, the next one past it writes a line.
        heartbeat_timer_tick(&project, &mut hb, &mut digest, || true);
        std::thread::sleep(Duration::from_millis(5));
        heartbeat_timer_tick(&project, &mut hb, &mut digest, || true);
        assert!(!heartbeat_lines().is_empty(), "the heartbeat keeps running");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_grok_orchestrator_on_awareness_stands_the_heartbeat_down() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!("shelbi-poller-grok-aw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));
        project.orchestrator.awareness = AwarenessMode::Awareness;
        project.orchestrator.runner = "grok".into();
        project.agent_runners.remove("grok");
        assert_eq!(project.orchestrator_awareness(), AwarenessMode::Awareness);

        let mut hb = HeartbeatSchedule::default();
        let mut digest = AwarenessDigest::default();
        for _ in 0..5 {
            heartbeat_timer_tick(&project, &mut hb, &mut digest, || true);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(heartbeat_lines().is_empty(), "no periodic heartbeat on Grok awareness");
        assert!(hb.next_attempt.is_none(), "the timer stands down");

        // Configured heartbeat still polls, on the same runner.
        project.orchestrator.awareness = AwarenessMode::Heartbeat;
        assert_eq!(project.orchestrator_awareness(), AwarenessMode::Heartbeat);
        heartbeat_timer_tick(&project, &mut hb, &mut digest, || true);
        std::thread::sleep(Duration::from_millis(5));
        heartbeat_timer_tick(&project, &mut hb, &mut digest, || true);
        assert!(!heartbeat_lines().is_empty(), "heartbeat mode keeps the periodic line");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_off_never_emits_and_clears_schedule() {
        // Project sets `heartbeat: off`: the function must clear any
        // outstanding schedule (so flipping it back on later starts a
        // fresh interval) and never append to events.log.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-off-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::Off;

        let mut hb = HeartbeatSchedule {
            next_attempt: Some(Instant::now() - Duration::from_secs(60)),
            interval: Some(Duration::from_secs(180)),
            last_log_mtime: None,
            ..HeartbeatSchedule::default()
        };
        maybe_emit_heartbeat(&project, &mut hb, || true);
        assert!(
            hb.next_attempt.is_none(),
            "off must clear the pending schedule"
        );
        assert!(hb.interval.is_none(), "off must clear the back-off level");

        let log = shelbi_state::events_log_path().unwrap();
        assert!(!log.exists() || std::fs::read_to_string(&log).unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_pauses_while_offline_then_resumes_when_back_online() {
        // Disconnected box: probe returns false on every due tick, so
        // the feed must stay silent — no padding lines during the
        // offline window. The schedule still advances each attempt, and
        // once the probe flips back to true the next due tick emits.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-offline-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));

        let mut hb = HeartbeatSchedule::default();
        // Seed, then drive several "due" attempts while offline.
        maybe_emit_heartbeat(&project, &mut hb, || false);
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(5));
            maybe_emit_heartbeat(&project, &mut hb, || false);
        }
        let log = shelbi_state::events_log_path().unwrap();
        let body = if log.exists() {
            std::fs::read_to_string(&log).unwrap()
        } else {
            String::new()
        };
        let offline_hb_lines: Vec<&str> =
            body.lines().filter(|l| l.contains("heartbeat")).collect();
        assert!(
            offline_hb_lines.is_empty(),
            "offline windows must not emit heartbeats; log: {body:?}"
        );

        // Internet returns. The next due tick (past the interval and
        // with no recent activity) emits one heartbeat line.
        std::thread::sleep(Duration::from_millis(5));
        maybe_emit_heartbeat(&project, &mut hb, || true);
        let body = std::fs::read_to_string(&log).unwrap();
        let online_hb_lines: Vec<&str> = body.lines().filter(|l| l.contains("heartbeat")).collect();
        assert_eq!(
            online_hb_lines.len(),
            1,
            "exactly one heartbeat after reconnect, got: {body:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn offline_blip_on_a_backed_off_board_does_not_starve_for_a_full_max() {
        // Regression: a quiescent board backs off toward `max`, then a single
        // supervisor tick sees the box briefly offline (e.g. an unreachable
        // declared machine's health check just wedged the link). The offline
        // defer must be bounded by `standard`, not the current (max) interval —
        // otherwise one blip suppresses the heartbeat for a whole `max`.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-blip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        let standard = Duration::from_secs(1);
        let max = Duration::from_secs(64);
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: standard,
            max,
        };

        // Drive the quiescent (empty board) back-off up to the cap.
        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed
        for _ in 0..8 {
            force_tick(&project, &mut hb);
        }
        assert_eq!(hb.interval, Some(max), "backed off to the cap");
        let lines_before = hb_line_count();

        // One due tick, but the box is offline: the defer must be bounded to a
        // *standard* interval out (not `max`), and the cadence must snap back to
        // standard so recovery is prompt.
        let before = Instant::now();
        hb.next_attempt = Some(before);
        maybe_emit_heartbeat(&project, &mut hb, || false);
        assert_eq!(
            hb.interval,
            Some(standard),
            "an offline blip must snap the cadence back to standard, not hold at max"
        );
        let next = hb.next_attempt.expect("schedule keeps advancing while offline");
        assert!(
            next <= before + standard + Duration::from_millis(50),
            "offline defer must be bounded by ~standard, not a full max"
        );
        // Nothing new was emitted while offline.
        assert_eq!(
            hb_line_count(),
            lines_before,
            "offline windows never emit a heartbeat"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn todo_task(id: &str) -> Issue {
        let mut t = in_progress_task(id, "alpha");
        t.column = Column::todo();
        t.assigned_to = None;
        t
    }

    fn review_task(id: &str) -> Issue {
        let mut t = in_progress_task(id, "alpha");
        t.column = Column::review();
        t.assigned_to = None;
        t
    }

    fn tf(task: Issue) -> shelbi_state::IssueFile {
        shelbi_state::IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn tasks_are_quiescent_only_when_no_active_ready_or_review_work() {
        // Empty board → quiescent.
        assert!(tasks_are_quiescent(&[]));
        // Backlog-only and done-only boards are quiescent: neither is
        // supervisable work in flight.
        assert!(tasks_are_quiescent(&[
            tf({
                let mut t = todo_task("b");
                t.column = Column::backlog();
                t
            }),
            tf({
                let mut t = todo_task("d");
                t.column = Column::done();
                t
            }),
        ]));
        // Any active / ready / review task breaks quiescence.
        assert!(!tasks_are_quiescent(&[tf(in_progress_task("a", "alpha"))]));
        assert!(!tasks_are_quiescent(&[tf(todo_task("r"))]));
        assert!(!tasks_are_quiescent(&[tf(review_task("v"))]));
        // Mixed backlog + one review task → still not quiescent.
        assert!(!tasks_are_quiescent(&[
            tf({
                let mut t = todo_task("b");
                t.column = Column::backlog();
                t
            }),
            tf(review_task("v")),
        ]));
    }

    fn done_task(id: &str) -> Issue {
        let mut t = todo_task(id);
        t.column = Column::done();
        t
    }

    fn upsert(task: Issue) -> IssueChange {
        IssueChange::Upserted(Box::new(tf(task)))
    }

    /// A `recorded_target` closure for the genuinely-external case: the event
    /// log records no hub transition for any issue, so every board move is
    /// reconciled. Used by the tests that model human moves on the tracker.
    fn no_hub_moves(_id: &str) -> Option<Column> {
        None
    }

    #[test]
    fn a_state_change_made_in_linear_reconciles_into_a_transition_with_owner() {
        use shelbi_state::linear_client::{fixture, FakeLinear};
        let _home = crate::test_lock::isolated_home();
        shelbi_state::linear_store::clear_linear_caches_for_test();
        let home = shelbi_state::shelbi_home().unwrap();
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name = "lin".into();
        let conn = shelbi_core::LinearConnection::for_team("ENG");
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(conn.clone()),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();
        std::fs::create_dir_all(shelbi_state::project_dir("lin").unwrap()).unwrap();

        // The board as the daemon last published it: ENG-1 (ada's, Todo) with
        // the key owner's login, which is where `owner=` comes from.
        let fake = FakeLinear::new();
        let _guard = fake.install();
        // The daemon's read: the raw (uncached) store.
        let store = shelbi_state::raw_issue_store_for("lin").unwrap();
        let read = store.refresh_board(None, &[]).unwrap();
        let mut idx = shelbi_state::BoardIndex::fresh(read.board);
        idx.repo = Some(shelbi_state::board_index::linear_board_repo(&conn));
        idx.viewer_login = read.viewer_login;
        shelbi_state::write_board_index("lin", &idx).unwrap();

        // An issue kept local beside it (plan `Plans/tracker-per-workflow.md`):
        // its moves are Shelbi's own, so this pass never reports them.
        shelbi_state::save_task("lin", &todo_task("scratch"), "").unwrap();

        // First sweep: the baseline (ENG-1 in todo), nothing emitted.
        let mut schedule = IssueReconcileSchedule::default();
        maybe_reconcile_issues(&project, &mut schedule, || true);
        assert!(schedule.seeded);
        let mut scratch = todo_task("scratch");
        scratch.column = Column::in_progress();
        shelbi_state::save_task("lin", &scratch, "").unwrap();

        // Someone moves ENG-1 to In Progress in Linear.
        let mut moved: serde_json::Value = serde_json::from_str(fixture("Issues").unwrap()).unwrap();
        let eng1 = &mut moved["data"]["issues"]["nodes"][0];
        eng1["state"] = serde_json::json!({ "id": "state-progress", "name": "In Progress", "type": "started" });
        eng1["updatedAt"] = serde_json::json!("2026-11-05T10:00:00.000Z");
        fake.on("Issues", moved.to_string());
        fake.on("IssueComments", r#"{"data":{"issue":{"comments":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}}"#);
        schedule.next_attempt = None;
        maybe_reconcile_issues(&project, &mut schedule, || true);

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let line = log
            .lines()
            .find(|l| l.contains("task=eng-1"))
            .unwrap_or_else(|| panic!("no transition for eng-1 in:\n{log}"));
        assert!(line.contains("todo -> in_progress"), "{line}");
        assert!(line.contains("project=lin"), "{line}");
        assert!(line.ends_with(" owner=me"), "ada's own issue: {line}");
        assert!(!log.contains("task=scratch"), "the local issue is not reconciled:\n{log}");
        // The poll asked Linear only for issues updated past the watermark.
        let poll = fake.calls_for("Issues").pop().unwrap();
        assert_eq!(poll.var("filter")["updatedAt"]["gt"], "2026-11-04T10:00:00+00:00");
    }

    #[test]
    fn a_backlog_issue_filed_in_linear_reaches_the_orchestrator_and_its_digest() {
        // The SpriteMachine report: another agent filed issues on the tracker
        // straight into backlog, and the orchestrator never heard of them. A
        // reconcile sweep that first sees such a card writes an adoption line,
        // the awareness delivery answers it with a digest, and that digest
        // counts the card in `zen_eligible` so a Zen orchestrator scans it.
        use shelbi_state::linear_client::{fixture, FakeLinear};
        let _home = crate::test_lock::isolated_home();
        shelbi_state::linear_store::clear_linear_caches_for_test();
        let home = shelbi_state::shelbi_home().unwrap();
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name = "lin".into();
        project.orchestrator.awareness = AwarenessMode::Awareness;
        let conn = shelbi_core::LinearConnection::for_team("ENG");
        project.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(conn.clone()),
            ..Default::default()
        };
        shelbi_state::save_project(&project).unwrap();
        std::fs::create_dir_all(shelbi_state::project_dir("lin").unwrap()).unwrap();

        // The board the daemon last published: ENG-1 (todo) and ENG-2.
        let fake = FakeLinear::new();
        let _guard = fake.install();
        let store = shelbi_state::raw_issue_store_for("lin").unwrap();
        let read = store.refresh_board(None, &[]).unwrap();
        let mut idx = shelbi_state::BoardIndex::fresh(read.board);
        idx.repo = Some(shelbi_state::board_index::linear_board_repo(&conn));
        idx.viewer_login = read.viewer_login;
        shelbi_state::write_board_index("lin", &idx).unwrap();

        // First sweep seeds the baseline; the first delivery tick seeds its cursor.
        let mut schedule = IssueReconcileSchedule::default();
        maybe_reconcile_issues(&project, &mut schedule, || true);
        assert!(schedule.seeded);
        let mut hb = HeartbeatSchedule::default();
        let mut digest = AwarenessDigest::default();
        delivery_tick(&project, &mut hb, &mut digest);
        assert_eq!(crate::zen::mechanically_eligible(&project).unwrap().len(), 0);

        // Someone files ENG-3 straight into Backlog, assigned to the key's owner.
        // The board index hasn't been refreshed since.
        let mut filed: serde_json::Value = serde_json::from_str(fixture("Issues").unwrap()).unwrap();
        let mut eng3 = filed["data"]["issues"]["nodes"][0].clone();
        eng3["id"] = serde_json::json!("issue-3");
        eng3["identifier"] = serde_json::json!("ENG-3");
        eng3["number"] = serde_json::json!(3);
        eng3["title"] = serde_json::json!("Fix the hero image");
        eng3["url"] = serde_json::json!("https://linear.app/acme/issue/ENG-3");
        eng3["createdAt"] = serde_json::json!("2026-11-05T10:00:00.000Z");
        eng3["updatedAt"] = serde_json::json!("2026-11-05T10:00:00.000Z");
        eng3["state"] = serde_json::json!({ "id": "state-backlog", "name": "Backlog", "type": "backlog" });
        filed["data"]["issues"]["nodes"].as_array_mut().unwrap().push(eng3);
        fake.on("Issues", filed.to_string());
        fake.on("IssueComments", r#"{"data":{"issue":{"comments":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}}"#);
        schedule.next_attempt = None;
        maybe_reconcile_issues(&project, &mut schedule, || true);

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let task_lines: Vec<&str> = log.lines().filter(|l| l.contains(" task=")).collect();
        assert_eq!(task_lines.len(), 1, "only the new card is reported:\n{log}");
        let line = task_lines[0];
        assert!(line.contains(" project=lin task=eng-3 "), "{line}");
        assert!(line.contains(" backlog -> backlog reason=poller:issue-adopt "), "{line}");
        assert!(line.contains(" from_category=backlog to_category=backlog"), "{line}");
        assert!(line.ends_with(" owner=me"), "the key owner's issue: {line}");
        assert!(shelbi_state::is_awareness_digest_trigger(line, "lin"), "{line}");

        // The delivery answers with one digest that already counts the card.
        delivery_tick(&project, &mut hb, &mut digest);
        let lines = heartbeat_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(" project=lin heartbeat zen_eligible=1 "), "{}", lines[0]);

        // A later sweep that sees the same card again reports nothing more.
        schedule.next_attempt = None;
        maybe_reconcile_issues(&project, &mut schedule, || true);
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert_eq!(log.lines().filter(|l| l.contains(" task=")).count(), 1, "{log}");
    }

    #[test]
    fn plan_issue_reconcile_maps_external_moves_reopens_and_relabels() {
        // Baseline: `a` in-progress, `b` in todo. Both then move on the tracker
        // itself — `a` is closed (→ done), `b` is relabeled to review.
        let mut seen = HashMap::from([
            ("a".to_string(), Column::in_progress()),
            ("b".to_string(), Column::todo()),
        ]);
        let events = plan_issue_reconcile(
            vec![upsert(done_task("a")), upsert(review_task("b"))],
            &mut seen,
            no_hub_moves,
        );
        assert_eq!(
            events,
            vec![
                IssueReconcileEvent::Transition {
                    id: "a".into(),
                    workflow: DEFAULT_WORKFLOW_NAME.into(),
                    from: Column::in_progress(),
                    to: Column::done(),
                },
                IssueReconcileEvent::Transition {
                    id: "b".into(),
                    workflow: DEFAULT_WORKFLOW_NAME.into(),
                    from: Column::todo(),
                    to: Column::review(),
                },
            ]
        );
        // The baseline advanced to the new columns, so a repeat poll of the same
        // state emits nothing (no duplicate transition).
        assert_eq!(seen.get("a"), Some(&Column::done()));
        let repeat = plan_issue_reconcile(vec![upsert(done_task("a"))], &mut seen, no_hub_moves);
        assert!(repeat.is_empty());

        // A reopen (done → in-progress) reconciles as the reverse transition.
        let reopened = plan_issue_reconcile(
            vec![upsert(in_progress_task("a", "alpha"))],
            &mut seen,
            no_hub_moves,
        );
        assert_eq!(
            reopened,
            vec![IssueReconcileEvent::Transition {
                id: "a".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                from: Column::done(),
                to: Column::in_progress(),
            }]
        );
    }

    fn backlog_task(id: &str) -> Issue {
        let mut t = todo_task(id);
        t.column = Column::backlog();
        t
    }

    #[test]
    fn plan_issue_reconcile_emits_an_adoption_for_a_new_card_in_backlog() {
        // The bug: an issue filed on the tracker by someone else (another agent
        // on GitHub, a teammate in Linear) straight into backlog was recorded as
        // a baseline and emitted nothing, so the orchestrator never heard of it
        // and a Zen orchestrator never scanned it. A first sighting past the
        // baseline is genuinely new, so it surfaces as an `Adopted` creation
        // event (`backlog -> backlog`), the same as an adoption into any lane.
        let mut seen = HashMap::from([("seeded".to_string(), Column::backlog())]);
        let first = plan_issue_reconcile(vec![upsert(backlog_task("c"))], &mut seen, no_hub_moves);
        assert_eq!(
            first,
            vec![IssueReconcileEvent::Adopted {
                id: "c".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                column: Column::backlog(),
            }]
        );
        assert_eq!(seen.get("c"), Some(&Column::backlog()));

        // Once only: re-seeing it unchanged (a body / priority edit, or a poll
        // that returns the whole quiescent board) emits nothing.
        let noop = plan_issue_reconcile(vec![upsert(backlog_task("c"))], &mut seen, no_hub_moves);
        assert!(noop.is_empty());

        // A card already on the board when the baseline was seeded is not new.
        let seeded = plan_issue_reconcile(vec![upsert(backlog_task("seeded"))], &mut seen, no_hub_moves);
        assert!(seeded.is_empty());

        // The hub's own `issue add` into backlog wrote its creation line, so the
        // event log records the card at backlog: not an adoption.
        let recorded = HashMap::from([("mine".to_string(), Column::backlog())]);
        let hub_added = plan_issue_reconcile(vec![upsert(backlog_task("mine"))], &mut seen, |id| {
            recorded.get(id).cloned()
        });
        assert!(hub_added.is_empty(), "the hub's own backlog add must not double-emit");
        assert_eq!(seen.get("mine"), Some(&Column::backlog()));

        // The adopted card's next genuine move reconciles normally.
        let moved = plan_issue_reconcile(vec![upsert(done_task("c"))], &mut seen, no_hub_moves);
        assert_eq!(
            moved,
            vec![IssueReconcileEvent::Transition {
                id: "c".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                from: Column::backlog(),
                to: Column::done(),
            }]
        );
    }

    #[test]
    fn plan_issue_reconcile_emits_an_adoption_for_a_new_card_in_a_ready_status() {
        // The bug: a github-authored issue adopted onto the board directly into a
        // `ready`-category status (`todo`) is a first sighting with no prior
        // column, so the old code recorded the baseline and emitted nothing — and
        // auto-dispatch, keyed on `to_category=ready`, never fired. It must now
        // surface as an `Adopted` creation event (`column -> column`).
        let mut seen = HashMap::new();
        let events = plan_issue_reconcile(vec![upsert(todo_task("t"))], &mut seen, no_hub_moves);
        assert_eq!(
            events,
            vec![IssueReconcileEvent::Adopted {
                id: "t".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                column: Column::todo(),
            }]
        );
        assert_eq!(seen.get("t"), Some(&Column::todo()));

        // Emitted exactly once: a later poll that re-sees the same card in the
        // same status records nothing.
        let repeat = plan_issue_reconcile(vec![upsert(todo_task("t"))], &mut seen, no_hub_moves);
        assert!(repeat.is_empty());
    }

    #[test]
    fn plan_issue_reconcile_emits_an_adoption_for_in_progress_review_and_terminal() {
        // Adoption into any other lane emits one correctly-shaped event.
        for task in [
            in_progress_task("p", "alpha"),
            review_task("v"),
            done_task("z"),
        ] {
            let id = task.id.clone();
            let column = task.column.clone();
            let mut seen = HashMap::new();
            let events = plan_issue_reconcile(vec![upsert(task)], &mut seen, no_hub_moves);
            assert_eq!(
                events,
                vec![IssueReconcileEvent::Adopted {
                    id: id.clone(),
                    workflow: DEFAULT_WORKFLOW_NAME.into(),
                    column: column.clone(),
                }],
                "adoption into {} should emit one creation event",
                column.as_str()
            );
        }
    }

    #[test]
    fn plan_issue_reconcile_suppresses_an_adoption_the_hub_itself_created() {
        // `issue add --status todo` on the github backend creates the card AND
        // appends its own `user:cli:add` creation event. The reconcile sweep then
        // sees the new card as a first sighting; because the event log already
        // records it at `todo`, the adoption is hub-originated and must NOT be
        // re-emitted.
        let mut seen = HashMap::new();
        let recorded = HashMap::from([("t".to_string(), Column::todo())]);
        let events = plan_issue_reconcile(vec![upsert(todo_task("t"))], &mut seen, |id| {
            recorded.get(id).cloned()
        });
        assert!(
            events.is_empty(),
            "an adoption the hub's own `issue add` already recorded must not double-emit"
        );
        // The baseline still advances so a later genuine external move reconciles.
        assert_eq!(seen.get("t"), Some(&Column::todo()));
    }

    #[test]
    fn plan_issue_reconcile_suppresses_a_hub_originated_move() {
        // The regression: a ready-marker handoff (or an orchestrator
        // `shelbi issue move`) flips the github card in_progress -> review AND
        // appends its own transition to the event log. The reconcile sweep then
        // sees the board move via `poll_changes` with `seen` still at
        // in_progress. Because the event log's latest transition for the card
        // already lands it at review, the move is hub-originated and must NOT be
        // re-emitted.
        let mut seen = HashMap::from([("d".to_string(), Column::in_progress())]);
        let recorded = HashMap::from([("d".to_string(), Column::review())]);
        let events = plan_issue_reconcile(vec![upsert(review_task("d"))], &mut seen, |id| {
            recorded.get(id).cloned()
        });
        assert!(
            events.is_empty(),
            "a move the hub already recorded must not reconcile a second time"
        );
        // The baseline still advances, so a later genuine external move off
        // review reconciles normally.
        assert_eq!(seen.get("d"), Some(&Column::review()));

        // Same board move, but the event log has NO matching hub transition (its
        // latest record for the card is the earlier in_progress, or nothing) —
        // this is a human moving the status on github.com, so it reconciles.
        let mut seen = HashMap::from([("e".to_string(), Column::in_progress())]);
        let recorded = HashMap::from([("e".to_string(), Column::in_progress())]);
        let external = plan_issue_reconcile(vec![upsert(review_task("e"))], &mut seen, |id| {
            recorded.get(id).cloned()
        });
        assert_eq!(
            external,
            vec![IssueReconcileEvent::Transition {
                id: "e".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                from: Column::in_progress(),
                to: Column::review(),
            }],
            "a github move with no matching hub transition is external and reconciles"
        );

        // And a card the event log has never recorded a transition for (target
        // `None`) is still reconciled — the discriminator only suppresses a move
        // the hub demonstrably made.
        let mut seen = HashMap::from([("f".to_string(), Column::in_progress())]);
        let untracked = plan_issue_reconcile(vec![upsert(review_task("f"))], &mut seen, no_hub_moves);
        assert_eq!(
            untracked,
            vec![IssueReconcileEvent::Transition {
                id: "f".into(),
                workflow: DEFAULT_WORKFLOW_NAME.into(),
                from: Column::in_progress(),
                to: Column::review(),
            }]
        );
    }

    #[test]
    fn plan_issue_reconcile_surfaces_new_comments() {
        let mut seen = HashMap::new();
        let comment = shelbi_state::IssueComment {
            id: "555".into(),
            author: Some("alice".into()),
            created_at: Utc::now(),
            body: "please rebase".into(),
        };
        let events = plan_issue_reconcile(
            vec![IssueChange::CommentAdded {
                issue_id: "a".into(),
                comment,
            }],
            &mut seen,
            no_hub_moves,
        );
        assert_eq!(
            events,
            vec![IssueReconcileEvent::Comment {
                id: "a".into(),
                comment_id: "555".into(),
                author: Some("alice".into()),
            }]
        );
    }

    #[test]
    fn backoff_interval_doubles_when_quiescent_holds_at_standard_when_busy() {
        let standard = Duration::from_secs(60);
        let max = Duration::from_secs(300);

        // Busy board: pinned at standard regardless of the current interval.
        assert_eq!(backoff_interval(false, max, standard, max), standard);
        assert_eq!(backoff_interval(false, standard, standard, max), standard);

        // Quiescent board: double the current interval, floored at standard...
        assert_eq!(
            backoff_interval(true, standard, standard, max),
            Duration::from_secs(120)
        );
        assert_eq!(
            backoff_interval(true, Duration::from_secs(120), standard, max),
            Duration::from_secs(240)
        );
        // ...and capped at max (240 doubled would be 480 > 300).
        assert_eq!(backoff_interval(true, Duration::from_secs(240), standard, max), max);
        assert_eq!(backoff_interval(true, max, standard, max), max);
    }

    /// A `local_project` variant whose sole workspace carries `tags`, so a
    /// `review`-tagged slot can be exercised against the orphan rule.
    fn tagged_project(work_dir: &std::path::Path, tags: &[&str]) -> Project {
        let mut project = local_project(work_dir);
        project.workspaces[0].tags = tags.iter().map(|t| t.to_string()).collect();
        project
    }

    fn assigned(mut task: Issue, workspace: &str) -> Issue {
        task.assigned_to = Some(workspace.into());
        task
    }

    #[test]
    fn workspace_orphaned_when_no_active_task_points_at_a_dev_slot() {
        // `task_is_active` resolves through the (default) workflow, which for a
        // `workflow: None` task falls back to the built-in default even without
        // a project on disk — but pin SHELBI_HOME so the resolution is
        // deterministic regardless of the ambient environment.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-orphan-board-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let dev = local_project(&work_dir);
        let dev_ws = &dev.workspaces[0]; // "alpha", no tags

        // A live pane whose task is still `in_progress` + assigned is a normal
        // worker — NOT orphaned.
        assert!(!workspace_orphaned_by_board(
            &dev,
            dev_ws,
            &[tf(in_progress_task("a", "alpha"))],
        ));

        // Manual move out of the active category (review / todo / done) leaves
        // the task assigned to the dev slot but no longer active → orphaned. The
        // move needn't have produced any commits; that never enters into it.
        for column in [Column::review(), Column::todo(), Column::done()] {
            let mut task = in_progress_task("a", "alpha");
            task.column = column.clone();
            assert!(
                workspace_orphaned_by_board(&dev, dev_ws, &[tf(task)]),
                "a task manually moved to {column:?} must orphan the dev slot",
            );
        }

        // A workspace no task points at all (task reassigned elsewhere, or
        // deleted) is orphaned too — the pre-existing `orphaned session` case.
        assert!(workspace_orphaned_by_board(
            &dev,
            dev_ws,
            &[tf(assigned(in_progress_task("a", "beta"), "beta"))],
        ));
        assert!(workspace_orphaned_by_board(&dev, dev_ws, &[]));

        // A `review`-tagged workspace holding a loaded review task is NEVER
        // reaped by this rule — its own serving lifecycle (`handle_review_slot`)
        // owns teardown.
        let review = tagged_project(&work_dir, &["review"]);
        let review_ws = &review.workspaces[0];
        assert!(!workspace_orphaned_by_board(
            &review,
            review_ws,
            &[tf(assigned(review_task("v"), "alpha"))],
        ));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The orphan reaper debounces off a persistence grace window so a dispatch
    /// racing a stale remote-board snapshot is never reaped mid-flight. No tmux:
    /// both cases return at the board/grace gate, before the liveness probe.
    ///
    /// This is the regression guard for the dev-dispatch reap bug: a
    /// just-dispatched slot reads as orphaned only because this poller's cached
    /// board hasn't caught up to the cross-process `in_progress` move yet.
    #[test]
    fn orphan_reaper_debounces_before_reaping() {
        let _g = crate::test_lock::acquire();
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let project_name = format!("orphan-debounce-{nonce}");
        let home = std::env::temp_dir().join(&project_name);
        std::fs::create_dir_all(&home).unwrap();
        let _cleanup = LimitResumeCleanup {
            home: home.clone(),
            prior_home: std::env::var_os("SHELBI_HOME"),
            prior_hub_sock: std::env::var_os("SHELBI_HUB_SOCK"),
        };
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.name.clone_from(&project_name);
        shelbi_state::save_project(&project).unwrap();

        // Assigned to alpha but parked in `review` (non-active) — the board
        // half reads this slot as orphaned, the same shape a stale snapshot
        // gives a slot whose in-flight `in_progress` move it hasn't seen yet.
        let mut task = in_progress_task("t-debounce", "alpha");
        task.column = Column::review();
        shelbi_state::save_task(&project.name, &task, "no commits").unwrap();

        let host = Host::Local;
        let addr = SessionTarget::slot(format!("shelbi-{project_name}"), "alpha");

        // First observation: orphaned-by-board, but the grace clock was unset,
        // so the reaper arms it and declines to act — the pane (a live,
        // just-dispatched slot in the real bug) is left alone.
        let mut orphan = OrphanReap::default();
        assert!(
            !maybe_reconcile_orphaned_pane(&project, &project.workspaces[0], &host, &addr, &mut orphan),
            "a freshly-observed orphan must not be reaped inside the grace window",
        );
        let armed = orphan.since.expect("the grace clock must be armed on first observation");

        // Still inside the grace window on the next tick: no reap, and the
        // clock keeps its original start (not reset forward), so the window
        // actually elapses instead of restarting every tick.
        assert!(
            !maybe_reconcile_orphaned_pane(&project, &project.workspaces[0], &host, &addr, &mut orphan),
            "an orphan still inside the grace window must not be reaped",
        );
        assert_eq!(
            orphan.since,
            Some(armed),
            "the grace clock must not be pushed forward while the condition holds",
        );

        // The snapshot catches up to the dispatch: the card is now active and
        // assigned to this slot, so the slot is no longer orphaned and the
        // grace clock clears — no reap ever fires.
        task.column = Column::in_progress();
        shelbi_state::save_task(&project.name, &task, "no commits").unwrap();
        assert!(
            !maybe_reconcile_orphaned_pane(&project, &project.workspaces[0], &host, &addr, &mut orphan),
            "a slot with an active assigned task must never be reaped",
        );
        assert!(
            orphan.since.is_none(),
            "the grace clock must clear once the orphaned condition lifts",
        );
    }

    /// Stub SSH seam for the remote orphan-reap tests: `launch` runs the session
    /// in-process ([`shelbi_session::run`] on a thread, under the test's
    /// `SHELBI_HOME`) and `open_relay` bridges an in-process
    /// [`shelbi_client::serve_relay`] over a socket pair, standing in for
    /// `ssh <host> shelbi relay`. Only SSH is faked: probe / kill ride the real
    /// `SessionProcessBackend` remote branch and relay stack.
    struct InProcessRemoteSeam;

    impl crate::remote_session::RemoteSsh for InProcessRemoteSeam {
        fn launch(&self, _host: &Host, _bin: &str, spec: &shelbi_session::SpawnSpec) -> shelbi_core::Result<()> {
            let root = shelbi_state::sessions_dir()?;
            std::fs::create_dir_all(&root)?;
            let id = shelbi_session::layout::derive_id_now(&spec.name);
            let sock = shelbi_session::layout::SessionPaths::new(&root, &id).sock();
            // Run the launch line under a plain `sh -c` rather than the
            // production `$SHELL -lc`, so no login profile runs in a test.
            let line = spec.child_argv.last().cloned().unwrap_or_default();
            let args = shelbi_session::RunArgs {
                colors: None,
                env: Vec::new(),
                pane: None,
                id,
                name: spec.name.clone(),
                cwd: std::env::temp_dir(),
                cols: spec.cols,
                rows: spec.rows,
                task: spec.task.clone(),
                raw_output_log: false,
                child_argv: vec![crate::local_posix_sh().into(), "-c".into(), line],
                manage_daemon: false,
            };
            std::thread::spawn(move || shelbi_session::run(args));
            let deadline = Instant::now() + Duration::from_secs(10);
            while shelbi_core::platform::ipc::UnixStream::connect(&sock).is_err() {
                if Instant::now() >= deadline {
                    return Err(shelbi_core::Error::Other("stub session never accepted".into()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        }

        fn open_relay(
            &self,
            _host: &Host,
            _bin: &str,
        ) -> std::result::Result<crate::remote_session::RelayHandle, shelbi_ssh::failure::ConnectionFailure> {
            let root = shelbi_state::sessions_dir()?;
            let (hub, relay) = shelbi_core::platform::ipc::UnixStream::pair().map_err(shelbi_core::Error::Io)?;
            let relay_read = relay.try_clone().map_err(shelbi_core::Error::Io)?;
            let server = std::thread::spawn(move || {
                let _ = shelbi_client::serve_relay(Box::new(relay_read), Box::new(relay), &root);
            });
            let hub_read = hub.try_clone().map_err(shelbi_core::Error::Io)?;
            let channel = shelbi_client::RelayChannel::new(Box::new(hub_read), Box::new(hub))
                .map_err(|e| shelbi_core::Error::Other(format!("relay channel: {e}")))?;
            Ok(crate::remote_session::RelayHandle::new(channel, Box::new(server)))
        }
    }

    /// Isolated home + stub seam for a remote orphan-reap test. Restores the
    /// env and seam on drop and SIGKILLs the stub session in case a test left
    /// it running.
    struct RemoteReapFixture {
        _home: tempfile::TempDir,
        project: Project,
        host: Host,
        addr: SessionTarget,
        prior_home: Option<std::ffi::OsString>,
        prior_hub_sock: Option<std::ffi::OsString>,
    }

    impl RemoteReapFixture {
        /// A project whose one workspace `delta` lives on SSH machine `devbox`,
        /// with its card moved off the slot (parked in `review`, not active) so
        /// the board reads the slot as orphaned, and a live stub agent running
        /// `launch_line` in the slot's remote session.
        fn new(launch_line: &str) -> Self {
            Self::launched_on(launch_line, Some("t-supplanted"))
        }

        /// [`Self::new`], with the session recording `issue` as the one it was
        /// launched on, as a dispatch does (`None`: a shell the user opened).
        fn launched_on(launch_line: &str, issue: Option<&str>) -> Self {
            let home = tempfile::tempdir().unwrap();
            let prior_home = std::env::var_os("SHELBI_HOME");
            let prior_hub_sock = std::env::var_os("SHELBI_HUB_SOCK");
            std::env::set_var("SHELBI_HOME", home.path());
            // Never reach the real hub: events fall back to this home's
            // events.log because no daemon listens on this path.
            std::env::set_var("SHELBI_HUB_SOCK", home.path().join("no-hub.sock"));
            crate::remote_session::set_test_seam(Some(std::sync::Arc::new(InProcessRemoteSeam)));

            let work_dir = home.path().join("repo");
            std::fs::create_dir_all(&work_dir).unwrap();
            let mut project = local_project(&work_dir);
            project.name = "remote-reap".into();
            project.machines[0] = Machine {
                name: "devbox".into(),
                kind: MachineKind::Ssh,
                work_dir: work_dir.clone(),
                host: Some("devbox".into()),
                tags: Vec::new(),
                forward: None,
            };
            project.workspaces[0].name = "delta".into();
            project.workspaces[0].machine = "devbox".into();
            shelbi_state::save_project(&project).unwrap();
            let mut task = in_progress_task("t-supplanted", "delta");
            task.column = Column::review();
            shelbi_state::save_task(&project.name, &task, "supplanted").unwrap();

            let host = project.machines[0].host();
            let addr = crate::workspace::workspace_target(&project, &project.workspaces[0]).unwrap();
            let fixture = Self {
                _home: home,
                project,
                host,
                addr,
                prior_home,
                prior_hub_sock,
            };
            let spec = crate::remote_session::remote_launch_spec(
                crate::session_process_backend::session_name(&fixture.addr),
                std::env::temp_dir(),
                issue.map(str::to_string),
                launch_line.to_string(),
            );
            let bin = crate::remote_session::relay_bin_for_host(&fixture.host);
            crate::remote_session::spawn_remote_session(&fixture.host, &bin, &spec).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !backend().probe(&fixture.host, &fixture.addr, None).is_alive() {
                assert!(Instant::now() < deadline, "stub remote session never came up");
                std::thread::sleep(Duration::from_millis(50));
            }
            fixture
        }

        /// Grace already spent, so the next pass is entitled to reap.
        fn past_grace() -> OrphanReap {
            OrphanReap {
                since: Instant::now().checked_sub(ORPHAN_REAP_GRACE + Duration::from_secs(1)),
                ..OrphanReap::default()
            }
        }

        fn reap(&self, state: &mut OrphanReap) -> bool {
            maybe_reconcile_orphaned_pane(&self.project, &self.project.workspaces[0], &self.host, &self.addr, state)
        }

        fn event_lines(&self, needle: &str) -> usize {
            self.events(needle).len()
        }

        fn events(&self, needle: &str) -> Vec<String> {
            let log = shelbi_state::events_log_path().unwrap();
            std::fs::read_to_string(log)
                .map(|b| b.lines().filter(|l| l.contains(needle)).map(str::to_string).collect())
                .unwrap_or_default()
        }

        fn alive(&self) -> bool {
            backend().probe(&self.host, &self.addr, None).is_alive()
        }

        /// Move the project's issues to a tracker, whose published board (warm,
        /// read `age` ago) is `board`.
        fn on_tracker(
            &mut self,
            tracker: shelbi_core::IssueTrackerConfig,
            board: Vec<(shelbi_state::IssueFile, i64)>,
            age: Duration,
        ) {
            self.project.issue_tracker = tracker;
            shelbi_state::save_project(&self.project).unwrap();
            let numbers = board.iter().map(|(tf, n)| (tf.task.id.clone(), *n)).collect();
            let board = board.into_iter().map(|(tf, _)| tf).collect();
            let fetched_at = (Utc::now() - age).to_rfc3339();
            let mut idx = shelbi_state::BoardIndex::fresh_at(board, numbers, fetched_at, None, None);
            idx.repo = shelbi_state::board_index::expected_board_repo(&self.project.issue_tracker);
            shelbi_state::write_board_index(&self.project.name, &idx).unwrap();
            assert!(warm_board(&self.project).is_some(), "the board under test reads warm");
        }
    }

    impl Drop for RemoteReapFixture {
        fn drop(&mut self) {
            let name = crate::session_process_backend::session_name(&self.addr);
            let _ = crate::remote_session::signal(&self.host, &name, Some(shelbi_core::platform::signal::SIGKILL));
            crate::remote_session::set_test_seam(None);
            match &self.prior_home {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            match &self.prior_hub_sock {
                Some(v) => std::env::set_var("SHELBI_HUB_SOCK", v),
                None => std::env::remove_var("SHELBI_HUB_SOCK"),
            }
        }
    }

    /// Wait for a remote session to read dead, the kill having just been sent.
    fn assert_remote_session_ends(fx: &RemoteReapFixture, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while backend().probe(&fx.host, &fx.addr, None) != crate::session_backend::Liveness::Dead {
            assert!(Instant::now() < deadline, "{what} left the remote agent running");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// [`InProcessRemoteSeam`], for a machine that can go away.
    #[cfg_attr(windows, allow(dead_code))]
    #[derive(Default)]
    struct SeamWithAnOffSwitch {
        down: AtomicBool,
        relays: std::sync::atomic::AtomicUsize,
    }

    impl crate::remote_session::RemoteSsh for SeamWithAnOffSwitch {
        fn launch(&self, host: &Host, bin: &str, spec: &shelbi_session::SpawnSpec) -> shelbi_core::Result<()> {
            InProcessRemoteSeam.launch(host, bin, spec)
        }
        fn open_relay(
            &self,
            host: &Host,
            bin: &str,
        ) -> std::result::Result<crate::remote_session::RelayHandle, shelbi_ssh::failure::ConnectionFailure> {
            self.relays.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Err(shelbi_core::Error::Other("Operation timed out".into()).into());
            }
            InProcessRemoteSeam.open_relay(host, bin)
        }
    }

    /// Failure catalog row 19, with the poll loop itself and only SSH faked. A
    /// machine goes offline under a worker and comes back: the issue stays in
    /// progress, nothing is restarted or even asked, and the worker that was
    /// running all along is picked up again. (The one event is the daemon's,
    /// from its Tailscale readings: `unreachable_becomes_offline_when_the_peer_drops`.)
    // Unix only: `ssh` is a `#!/bin/sh` stub on PATH, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn an_offline_machine_never_loses_its_worker() {
        let _g = crate::test_lock::acquire();
        let mut fx = RemoteReapFixture::new("exec sleep 600");
        let home = shelbi_state::shelbi_home().unwrap();
        fx.project.workspace_poll_interval_secs = 1;
        shelbi_state::save_project(&fx.project).unwrap();
        shelbi_state::save_task("remote-reap", &in_progress_task("t-supplanted", "delta"), "body").unwrap();
        let tcp = shelbi_state::HostForward { mode: shelbi_core::ForwardMode::Tcp, port: Some(47100) };
        shelbi_state::save_host_forward("devbox", Some(tcp)).unwrap();

        // Everything that isn't a relay: the forward's checks, which find it
        // working, and the look for a ready marker, which finds none.
        let log = home.join("ssh.log");
        let stub = format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \" $* \" in *' -O check '*|*shelbi-forward-probe*) exit 0 ;; esac\nexit 1\n",
            log.display()
        );
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        shelbi_state::test_support::write_executable(bin.join("ssh"), stub);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let with_stub = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
        std::env::set_var("PATH", with_stub);

        let seam = std::sync::Arc::new(SeamWithAnOffSwitch::default());
        crate::remote_session::set_test_seam(Some(seam.clone()));
        let relays = || seam.relays.load(Ordering::SeqCst);
        let ssh_runs = |what: &str| {
            let log = std::fs::read_to_string(&log).unwrap_or_default();
            log.lines().filter(|l| l.contains(what)).count()
        };
        let tailscale_says = |state: &str| {
            let known = serde_json::json!({ "tailscale": state });
            shelbi_state::test_support::write_tailnet_file(&home, 1, "devbox", known);
        };
        // A poll that reached the worker leaves its mark.
        let polled = || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let answered = || shelbi_state::tailnet::read().is_some_and(|f| f.hosts["devbox"].last_ssh_ok.is_some());
            while !answered() {
                assert!(Instant::now() < deadline, "the worker wasn't polled");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let ticks = |n: u64| std::thread::sleep(Duration::from_millis(n * 1000 + 300));

        tailscale_says("online");
        let shutdown = Arc::new(AtomicBool::new(false));
        let poller = {
            let shutdown = shutdown.clone();
            std::thread::spawn(move || run_workspace_poll_loop("remote-reap".into(), "delta".into(), shutdown))
        };
        polled();
        assert_eq!((relays(), ssh_runs("shelbi-forward-probe")), (1, 1));

        // Tailscale is wrong: the connection is up, so it's still in use.
        tailscale_says("offline");
        polled();
        assert_eq!(relays(), 1);

        // The machine is gone, and its connection with it.
        seam.down.store(true, Ordering::SeqCst);
        crate::remote_session::reset_relays();
        ticks(0);
        tailscale_says("offline");
        ticks(0);
        let events = || std::fs::read_to_string(home.join("events.log")).unwrap_or_default();
        let before = (relays(), ssh_runs(""), events());
        ticks(3);
        assert_eq!((relays(), ssh_runs(""), events()), before, "nothing is asked, and nothing is reported");
        let issue = shelbi_state::load_task("remote-reap", "t-supplanted").unwrap().task;
        assert_eq!((issue.column, issue.assigned_to.as_deref()), (Column::in_progress(), Some("delta")));

        // It's back: one check of its forward at once, and the same worker.
        let probes = ssh_runs("shelbi-forward-probe");
        seam.down.store(false, Ordering::SeqCst);
        tailscale_says("online");
        polled();
        ticks(2);
        assert_eq!((relays(), ssh_runs("shelbi-forward-probe")), (before.0 + 1, probes + 1));
        assert!(backend().probe(&fx.host, &fx.addr, None).is_alive());
        let issue = shelbi_state::load_task("remote-reap", "t-supplanted").unwrap().task;
        assert_eq!((issue.column, issue.assigned_to.as_deref()), (Column::in_progress(), Some("delta")));
        for restart in ["dispatch", "supervision", "state=dead"] {
            assert_eq!(fx.event_lines(restart), 0, "{restart}: {}", events());
        }
        assert_eq!(shelbi_state::load_host_forward("devbox"), Some(tcp));

        // It stops answering while nobody can say it is offline. That is what
        // the poll watch reports, and takes back when it answers again.
        let stalls = || {
            let changes = crate::poll_watch::check(Duration::from_millis(500)).into_iter();
            let ours = changes.filter(|c| c.project == "remote-reap");
            ours.map(|c| (c.machine, c.workspaces, c.since.is_some())).collect::<Vec<_>>()
        };
        let devbox = |out| vec![("devbox".to_string(), vec!["delta".to_string()], out)];
        assert_eq!(stalls(), [], "it is being polled");
        seam.down.store(true, Ordering::SeqCst);
        crate::remote_session::reset_relays();
        ticks(2);
        assert_eq!(stalls(), devbox(true));
        seam.down.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(15);
        let back = loop {
            let changes = stalls();
            if !changes.is_empty() || Instant::now() > deadline {
                break changes;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(back, devbox(false));

        shutdown.store(true, Ordering::SeqCst);
        poller.join().unwrap();
        std::env::set_var("PATH", path);
    }

    /// The real path the fakes in `quit` can't cover: quitting a project reaches
    /// its machine over the relay and ends an agent registered as
    /// `w-<ws>/ws/agent`, once the open flag no longer names the machine.
    #[test]
    fn quit_project_ends_a_real_remote_agent() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("exec sleep 600");
        shelbi_state::set_project_open(&fx.project.name, true).unwrap();

        let out = crate::quit::quit_project_with(&fx.project.name, std::sync::Arc::new(crate::quit::BackendSessions));

        assert_remote_session_ends(&fx, "Quit Project");
        assert_eq!(out.ended, vec!["w-delta/ws/agent"]);
        assert!(!shelbi_state::is_project_open(&fx.project.name).unwrap());
    }

    #[test]
    fn quit_shelbi_ends_a_real_remote_agent() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("exec sleep 600");
        shelbi_state::set_project_open(&fx.project.name, true).unwrap();

        let out = crate::quit::quit_shelbi_with(std::sync::Arc::new(crate::quit::BackendSessions));

        assert_remote_session_ends(&fx, "Quit Shelbi");
        assert!(out.ended.contains(&"w-delta/ws/agent".to_string()), "{:?}", out.ended);
        assert_eq!(out.closed, vec![fx.project.name.clone()]);
    }

    /// A user shell ignores the session's default SIGTERM, so the quit has to
    /// end it the way a closing terminal would.
    #[test]
    fn a_quit_ends_a_real_user_shell_that_ignores_sigterm() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("exec sleep 600");
        let name = crate::workspace_session::shell_session_name(&fx.project.name, "delta");
        let (cols, rows) = crate::session_process_backend::SessionProcessBackend::default_size();
        crate::remote_session::spawn_remote_session(
            &fx.host,
            "shelbi",
            &shelbi_session::SpawnSpec {
                env: Vec::new(),
                pane: None,
                name: name.clone(),
                cwd: std::env::temp_dir(),
                cols,
                rows,
                task: None,
                raw_output_log: false,
                child_argv: vec!["trap '' TERM; exec sleep 600".into()],
            },
        )
        .unwrap();

        crate::quit::quit_project_with(&fx.project.name, std::sync::Arc::new(crate::quit::BackendSessions));

        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::remote_session::live_session_names(&fx.host).unwrap().contains(&name) {
            assert!(Instant::now() < deadline, "the shell outlived the quit");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The orchestrator's relaunch had no job of its own for a quit to refuse:
    /// a dead orchestrator in a project mid-quit must stay dead, with no
    /// `restart` line claiming otherwise.
    #[test]
    fn a_quitting_project_does_not_relaunch_its_dead_orchestrator() {
        let _g = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let prior_home = std::env::var_os("SHELBI_HOME");
        let prior_hub_sock = std::env::var_os("SHELBI_HUB_SOCK");
        std::env::set_var("SHELBI_HOME", home.path());
        std::env::set_var("SHELBI_HUB_SOCK", home.path().join("no-hub.sock"));
        let mut project = local_project(home.path());
        // Were the gate ever lost, this test's relaunch must not start a real agent.
        project.agent_runners.get_mut("claude").unwrap().command = "true".into();
        shelbi_state::save_project(&project).unwrap();

        // An orchestrator seen alive, now dead: exactly what decides to restart.
        let now = Instant::now();
        let alive = SupervisionInputs { alive: true, intentional_shutdown: false, has_work: true };
        let dead = SupervisionInputs { alive: false, intentional_shutdown: false, has_work: true };
        let mut control = SupervisionState::default();
        control.decide(&alive, now);
        assert_eq!(control.decide(&dead, now), SupervisionAction::Restart);
        let mut state = SupervisionState::default();
        state.decide(&alive, now);

        let phase = crate::cancel::begin_quit(&project.name);
        let mut last_failure = None;
        maybe_supervise_orchestrator(&project, &mut state, &mut last_failure);
        drop(phase);

        let events = std::fs::read_to_string(home.path().join("events.log")).unwrap_or_default();
        match prior_home {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        match prior_hub_sock {
            Some(v) => std::env::set_var("SHELBI_HUB_SOCK", v),
            None => std::env::remove_var("SHELBI_HUB_SOCK"),
        }
        assert!(!events.contains("supervision=restart"), "{events}");
        assert_eq!(last_failure, None, "no relaunch was attempted");
    }

    /// The remote orphan-reap loop: a card supplanted off an SSH workspace left
    /// its remote agent running while the reaper logged a reap every pass (its
    /// kill addressed `w-delta/orch`, a session that doesn't exist, and "no live
    /// session" read as success). One pass must now actually end the remote
    /// session and log exactly one reap.
    #[test]
    fn orphan_reaper_kills_a_remote_session_and_logs_one_reap() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("exec sleep 600");
        let mut state = RemoteReapFixture::past_grace();

        assert!(fx.reap(&mut state), "a live remote orphan past its grace must be reaped");
        assert_eq!(
            backend().probe(&fx.host, &fx.addr, None),
            crate::session_backend::Liveness::Dead,
            "the remote session must be gone once the reaper reports a reap",
        );
        assert_eq!(fx.event_lines("reason=orphaned-slot-reaped"), 1);
        assert_eq!(state, OrphanReap::default(), "a confirmed reap clears the reaper state");

        // The next pass finds nothing live and logs nothing more.
        let mut next = RemoteReapFixture::past_grace();
        assert!(!fx.reap(&mut next));
        assert_eq!(fx.event_lines("reason=orphaned-slot-reaped"), 1);
        assert_eq!(fx.event_lines("orphan_reap=failed"), 0);
    }

    /// A remote kill that does not take (the agent ignores SIGTERM) must log a
    /// distinct failure — never a `pane_alive=false` death — and back off rather
    /// than retrying (and re-logging) every pass.
    // Needs an agent that survives SIGTERM; on Windows every signal terminates.
    #[cfg(unix)]
    #[test]
    fn orphan_reaper_logs_a_failed_remote_reap_once_and_backs_off() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("trap '' TERM; exec sleep 600");
        let mut state = RemoteReapFixture::past_grace();

        assert!(!fx.reap(&mut state), "a reap whose kill did not take is not a reap");
        assert!(backend().probe(&fx.host, &fx.addr, None).is_alive());
        assert_eq!(fx.event_lines("reason=orphaned-slot-reaped"), 0);
        assert_eq!(fx.event_lines("orphan_reap=failed attempt=1 retry_in=60s"), 1);
        assert_eq!(state.failures, 1);
        assert!(state.retry_at.is_some_and(|at| at > Instant::now()));
        assert!(state.since.is_some(), "the slot is still orphaned; the grace clock stays armed");

        // Inside the backoff: no attempt, no new event of either kind.
        assert!(!fx.reap(&mut state));
        assert!(!fx.reap(&mut state));
        assert_eq!(fx.event_lines("orphan_reap=failed"), 1);
        assert_eq!(fx.event_lines("pane_alive=false"), 0);

        // Backoff elapsed: the retry fails again and the next delay doubles.
        state.retry_at = Some(Instant::now());
        assert!(!fx.reap(&mut state));
        assert_eq!(fx.event_lines("orphan_reap=failed attempt=2 retry_in=120s"), 1);
        assert_eq!(fx.event_lines("pane_alive=false"), 0);
    }

    /// A GitHub issue #7, `fresh`, as the API returns it.
    fn gh_fresh(status: &str, state: &str) -> serde_json::Value {
        serde_json::json!({
            "number": 7, "title": "Fresh", "body": "", "state": state,
            "labels": [{ "name": "shelbi:id/fresh" }, { "name": format!("shelbi:status/{status}") }],
            "assignees": [{ "login": "ada" }],
            "html_url": "https://github.com/owner/repo/issues/7",
            "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
        })
    }

    /// A session launched on GitHub issue `fresh`, with every request recorded.
    struct GithubReap {
        fx: RemoteReapFixture,
        world: shelbi_state::tracker_sim::github::GhShared,
        sent: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// While set, every request fails.
        down: std::sync::Arc<AtomicBool>,
    }

    impl GithubReap {
        fn new(on_github: serde_json::Value, board: Vec<shelbi_state::IssueFile>) -> Self {
            let mut fx = RemoteReapFixture::launched_on("exec sleep 600", Some("fresh"));
            let world: shelbi_state::tracker_sim::github::GhShared = Default::default();
            world.lock().unwrap().issues.push(on_github);
            let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let down = std::sync::Arc::new(AtomicBool::new(false));
            let answer = shelbi_state::tracker_sim::github::gh_world_runner(world.clone());
            let (log, off) = (sent.clone(), down.clone());
            shelbi_state::set_test_gh_runner(move |args| {
                log.lock().unwrap().push(args.join(" "));
                if off.load(Ordering::SeqCst) {
                    return Err(Error::Other("gh: connection refused".into()));
                }
                answer(args)
            });
            let tracker = shelbi_core::IssueTrackerConfig {
                backend: IssueTrackerBackend::Github,
                github: Some(shelbi_core::GithubConnection { repo: "owner/repo".into(), rules: Vec::new() }),
                ..Default::default()
            };
            let board = board.into_iter().map(|tf| (tf, 7)).collect();
            fx.on_tracker(tracker, board, Duration::from_secs(20));
            shelbi_state::set_task_assignment(&fx.project.name, "fresh", Some("delta")).unwrap();
            Self { fx, world, sent, down }
        }

        fn requests(&self) -> usize {
            self.sent.lock().unwrap().len()
        }
    }

    impl Drop for GithubReap {
        fn drop(&mut self) {
            shelbi_state::clear_test_gh_runner();
        }
    }

    /// The incident of 2026-12-24: a refresh missed the dispatch's own write,
    /// so the board read warm with the issue still in `todo`, and the reaper
    /// closed a worker 90 seconds into its work. Past every wait, a session
    /// whose issue is active on GitHub stays open, for one request, however
    /// many polls go by before the board catches up.
    #[test]
    fn a_warm_board_missing_a_dispatch_never_closes_the_session() {
        let _g = crate::test_lock::acquire();
        let stale = || vec![idx_issue("fresh", "todo", Some("delta"))];
        let gh = GithubReap::new(gh_fresh("in-progress", "open"), stale());
        let ws = &gh.fx.project.workspaces[0];
        assert!(workspace_orphaned_by_board(&gh.fx.project, ws, &warm_board(&gh.fx.project).unwrap()));

        let mut state = RemoteReapFixture::past_grace();
        assert!(!gh.fx.reap(&mut state), "the issue is active on GitHub");
        assert!(gh.fx.alive(), "the session is left running");
        assert_eq!(gh.requests(), 1);

        // The next refresh puts the stale row back: still no request until
        // another grace window has gone by.
        let mut idx = shelbi_state::read_board_index(&gh.fx.project.name).unwrap();
        idx.board = stale();
        shelbi_state::write_board_index(&gh.fx.project.name, &idx).unwrap();
        for _ in 0..5 {
            assert!(!gh.fx.reap(&mut state));
        }
        assert_eq!(gh.requests(), 1, "one read per attempt, not one per poll");
        assert!(gh.fx.alive());
        assert_eq!(gh.fx.event_lines("pane_alive=false"), 0);
        assert_eq!(gh.fx.event_lines("orphan_reap="), 0);
    }

    /// An issue someone moved out of the active status on GitHub: one read
    /// confirms it, the session is closed, and the line says what it relied on.
    #[test]
    fn a_session_whose_github_issue_was_moved_away_is_closed() {
        let _g = crate::test_lock::acquire();
        let gh = GithubReap::new(gh_fresh("todo", "open"), vec![idx_issue("fresh", "todo", Some("delta"))]);
        assert!(gh.fx.reap(&mut RemoteReapFixture::past_grace()));
        assert!(!gh.fx.alive());
        assert_eq!(gh.requests(), 1);
        let lines = gh.fx.events("reason=orphaned-slot-reaped");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains(
                " project=remote-reap workspace=delta pane_alive=false reason=orphaned-slot-reaped \
                 issue=fresh issue_status=todo issue_owner=delta board_read=github read_age_ms="
            ),
            "{lines:?}"
        );
        assert!(lines[0].contains(" index_age=2"), "{lines:?}");
    }

    /// A closed issue is off the published board altogether; reading it by id
    /// still confirms the session is done with. (That the daemon pays one
    /// request for it is `an_issue_that_closed_is_read_in_one_request`, in the
    /// GitHub store: a store built on a test's `gh` starts with empty caches.)
    #[test]
    fn a_session_whose_github_issue_was_closed_is_closed() {
        let _g = crate::test_lock::acquire();
        let gh = GithubReap::new(gh_fresh("done", "closed"), Vec::new());
        assert!(gh.fx.reap(&mut RemoteReapFixture::past_grace()));
        assert!(!gh.fx.alive());
        assert_eq!(gh.fx.event_lines(" issue=fresh issue_status=done "), 1);
    }

    /// An issue that can't be read confirms nothing: the session stays open and
    /// the reads back off. Once GitHub answers, a real orphan is still closed.
    #[test]
    fn a_session_whose_issue_cant_be_read_stays_open() {
        let _g = crate::test_lock::acquire();
        let gh = GithubReap::new(gh_fresh("todo", "open"), vec![idx_issue("fresh", "todo", Some("delta"))]);
        gh.down.store(true, Ordering::SeqCst);
        let mut state = RemoteReapFixture::past_grace();
        assert!(!gh.fx.reap(&mut state));
        assert!(gh.fx.alive());
        let asked = gh.requests();
        assert!(asked > 0);
        assert!(!gh.fx.reap(&mut state));
        assert_eq!(gh.requests(), asked, "no read inside the backoff");
        assert!(state.retry_at.is_some_and(|at| at > Instant::now()));
        assert_eq!(gh.fx.event_lines("pane_alive=false"), 0);

        gh.down.store(false, Ordering::SeqCst);
        state.retry_at = Some(Instant::now());
        assert!(gh.fx.reap(&mut state));
        assert!(!gh.fx.alive());
    }

    /// An issue GitHub doesn't return may be deleted, or out of the token's
    /// reach. Neither says the work is over.
    #[test]
    fn a_session_whose_issue_the_tracker_doesnt_return_stays_open() {
        let _g = crate::test_lock::acquire();
        let gh = GithubReap::new(gh_fresh("todo", "open"), vec![idx_issue("fresh", "todo", Some("delta"))]);
        gh.world.lock().unwrap().issues.clear();
        assert!(!gh.fx.reap(&mut RemoteReapFixture::past_grace()));
        assert!(gh.fx.alive());
    }

    /// The same two answers from Linear, one `Issues` query each.
    #[test]
    fn linear_confirms_an_orphan_or_keeps_the_session() {
        let _g = crate::test_lock::acquire();
        for (state_id, status, closes) in [("state-progress", "in_progress", false), ("state-todo", "todo", true)] {
            let mut fx = RemoteReapFixture::launched_on("exec sleep 600", Some("eng-1"));
            shelbi_state::linear_store::clear_linear_caches_for_test();
            let sim = shelbi_state::tracker_sim::linear::Sim::new();
            let _guard = sim.install();
            sim.seed("Fresh", state_id, 1.0, serde_json::json!({}));
            let tracker = yaml_serde::from_str("backend: linear\nlinear:\n  team: ENG\n").unwrap();
            fx.on_tracker(tracker, vec![(idx_issue("eng-1", "todo", Some("delta")), 1)], Duration::from_secs(20));
            shelbi_state::set_task_assignment(&fx.project.name, "eng-1", Some("delta")).unwrap();
            // What the daemon's refreshes keep cached: the team and its states.
            let seen = shelbi_state::issue_store_for_project(&fx.project).unwrap().get("eng-1").unwrap().unwrap();
            assert_eq!(seen.task.column, Column::from_status_id(status));
            // That read also refreshed the board's row; put the old one back.
            let mut idx = shelbi_state::read_board_index(&fx.project.name).unwrap();
            idx.board = vec![idx_issue("eng-1", "todo", Some("delta"))];
            shelbi_state::write_board_index(&fx.project.name, &idx).unwrap();

            let before = sim.calls("Issues").len();
            assert_eq!(fx.reap(&mut RemoteReapFixture::past_grace()), closes, "{status}");
            assert_eq!(sim.calls("Issues").len() - before, 1, "{status}");
            assert_eq!(fx.alive(), !closes, "{status}");
            let logged = " issue=eng-1 issue_status=todo issue_owner=delta board_read=linear ";
            assert_eq!(fx.event_lines(logged), usize::from(closes), "{status}");
        }
    }

    /// On a file board the closure names the read it made there; a deleted
    /// issue is known to be gone.
    #[test]
    fn a_file_board_confirms_from_the_issue_file() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::new("exec sleep 600");
        assert!(fx.reap(&mut RemoteReapFixture::past_grace()));
        let lines = fx.events(" issue=t-supplanted issue_status=review issue_owner=delta board_read=file_system ");
        assert_eq!(lines.len(), 1, "{:?}", fx.events("pane_alive"));
        assert!(!lines[0].contains("index_age="), "a file board publishes no index: {lines:?}");
        drop(fx);

        let fx = RemoteReapFixture::launched_on("exec sleep 600", Some("t-deleted"));
        assert!(fx.reap(&mut RemoteReapFixture::past_grace()));
        assert_eq!(fx.event_lines(" issue=t-deleted issue_status=missing issue_owner=none "), 1);
    }

    /// A session that records no issue is a shell the user opened on an idle
    /// workspace: nothing to confirm, and never the reaper's to close.
    #[test]
    fn a_session_that_records_no_issue_is_left_alone() {
        let _g = crate::test_lock::acquire();
        let fx = RemoteReapFixture::launched_on("exec sleep 600", None);
        assert!(!fx.reap(&mut RemoteReapFixture::past_grace()));
        assert!(fx.alive());
        assert_eq!(fx.event_lines("pane_alive=false"), 0);
    }

    #[test]
    fn orphan_reap_backoff_doubles_to_its_ceiling() {
        assert_eq!(OrphanReap::backoff(1), ORPHAN_REAP_RETRY_BASE);
        assert_eq!(OrphanReap::backoff(2), ORPHAN_REAP_RETRY_BASE * 2);
        assert_eq!(OrphanReap::backoff(3), ORPHAN_REAP_RETRY_BASE * 4);
        assert_eq!(OrphanReap::backoff(40), ORPHAN_REAP_RETRY_MAX);
    }









    /// Force `hb` due and run one consideration. Returns the interval that is
    /// now in effect after the call (the back-off level for the *next* gap).
    fn force_tick(project: &Project, hb: &mut HeartbeatSchedule) -> Option<Duration> {
        hb.next_attempt = Some(Instant::now());
        maybe_emit_heartbeat(project, hb, || true);
        hb.interval
    }

    fn hb_line_count() -> usize {
        let log = shelbi_state::events_log_path().unwrap();
        std::fs::read_to_string(&log)
            .map(|b| b.lines().filter(|l| l.contains("heartbeat")).count())
            .unwrap_or(0)
    }

    #[test]
    fn maybe_emit_heartbeat_backs_off_exponentially_while_quiescent() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-backoff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        // Standard 1s, cap 8s → the interval should climb 1→2→4→8 and pin.
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: Duration::from_secs(1),
            max: Duration::from_secs(8),
        };
        // Empty board → quiescent every tick.

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed
        assert_eq!(
            hb.interval,
            Some(Duration::from_secs(1)),
            "seeded at standard"
        );

        // Each forced tick emits once (quiescent) and doubles the cadence,
        // capped at max.
        assert_eq!(force_tick(&project, &mut hb), Some(Duration::from_secs(2)));
        assert_eq!(force_tick(&project, &mut hb), Some(Duration::from_secs(4)));
        assert_eq!(force_tick(&project, &mut hb), Some(Duration::from_secs(8)));
        assert_eq!(force_tick(&project, &mut hb), Some(Duration::from_secs(8)));
        assert_eq!(
            force_tick(&project, &mut hb),
            Some(Duration::from_secs(8)),
            "interval pins at the cap"
        );
        // Five quiescent emissions, one per forced tick.
        assert_eq!(hb_line_count(), 5, "one heartbeat per quiescent tick");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_holds_standard_while_work_in_flight() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-inflight-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: Duration::from_secs(1),
            max: Duration::from_secs(8),
        };
        // An in-progress task assigned to alpha → never quiescent, even though
        // it emits no events of its own. This is exactly the case the sweep
        // exists for.
        shelbi_state::save_task("demo", &in_progress_task("fix-login", "alpha"), "body").unwrap();

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed

        // The cadence must never leave standard while work is in flight.
        for _ in 0..4 {
            assert_eq!(
                force_tick(&project, &mut hb),
                Some(Duration::from_secs(1)),
                "cadence must stay at standard while a task is in flight"
            );
        }

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_emits_despite_preexisting_log_history() {
        // A poller that starts on a board whose events.log already carries old
        // history must still emit its first heartbeat — the seed captures the
        // existing mtime as the baseline, so stale history isn't mistaken for a
        // fresh event and the sweep isn't permanently debounced.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::every(Duration::from_millis(1));

        // Pre-existing history, then a beat so its mtime is safely in the past.
        shelbi_state::append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
            .unwrap();
        std::thread::sleep(Duration::from_millis(10));

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed captures baseline
        let before = hb_line_count();

        // Force a due tick with no new writes: must emit, not debounce forever.
        hb.next_attempt = Some(Instant::now());
        maybe_emit_heartbeat(&project, &mut hb, || true);
        assert_eq!(
            hb_line_count(),
            before + 1,
            "first heartbeat must fire despite pre-existing events.log history"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_resets_to_standard_on_event_mid_backoff() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-reset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: Duration::from_secs(1),
            max: Duration::from_secs(8),
        };

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed

        // Climb into the back-off on a quiescent board.
        force_tick(&project, &mut hb);
        assert_eq!(force_tick(&project, &mut hb), Some(Duration::from_secs(4)));
        let before = hb_line_count();

        // A real event lands mid-backoff (a workspace transition). It advances
        // events.log past our last heartbeat write. Sleep briefly first so the
        // mtime is strictly newer even on a coarse-resolution filesystem.
        std::thread::sleep(Duration::from_millis(10));
        shelbi_state::append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
            .unwrap();

        // Next consideration: the event already woke the orchestrator, so we
        // skip the emission AND snap the cadence back to standard.
        assert_eq!(
            force_tick(&project, &mut hb),
            Some(Duration::from_secs(1)),
            "a real event must reset the cadence to standard"
        );
        assert_eq!(
            hb_line_count(),
            before,
            "reset tick must not emit its own heartbeat (debounced by the event)"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_still_emits_on_a_continuously_active_board() {
        // Regression for the 30-hour heartbeat outage: a board with a fresh
        // event landing before *every* attempt must not starve the safety-net
        // heartbeat. The old reset-on-event branch pushed `next_attempt` one
        // standard interval further out on every tripped tick, so a busy hub —
        // where events never stop — went silent for over a day. The bounded
        // `window_start + standard` deadline guarantees a heartbeat still lands
        // at roughly the standard cadence while work flows.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-busy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        // Standard 30ms with a generous cap: the back-off would happily relax
        // toward the cap, but the debounce deadline is pinned to `standard`, so
        // the continuous activity must keep heartbeats arriving ~every 30ms.
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: Duration::from_millis(30),
            max: Duration::from_secs(1),
        };

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed

        // Twelve rounds of "event, then a due tick" spanning ~240ms of activity
        // at a 30ms floor. Under the old unbounded skip this loop emitted zero
        // heartbeats; the fix must produce several.
        for _ in 0..12 {
            shelbi_state::append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
                .unwrap();
            std::thread::sleep(Duration::from_millis(20));
            hb.next_attempt = Some(Instant::now());
            maybe_emit_heartbeat(&project, &mut hb, || true);
        }

        let count = hb_line_count();
        assert!(
            count >= 3,
            "continuous activity starved the heartbeat: only {count} emitted"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn maybe_emit_heartbeat_self_heals_a_wedged_far_future_schedule() {
        // A `next_attempt` stuck far in the future (a wedged/legacy schedule, a
        // resumed clock oddity) must not permanently block emission. The clamp
        // pulls it back to within `max`, so the emitter recovers on its own —
        // no manual state edit.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-hb-wedge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mut project = local_project(&work_dir);
        project.heartbeat = shelbi_core::HeartbeatConfig::On {
            interval: Duration::from_millis(1),
            max: Duration::from_millis(20),
        };

        let mut hb = HeartbeatSchedule::default();
        maybe_emit_heartbeat(&project, &mut hb, || true); // seed

        // Wedge the schedule an hour into the future — far past any sane
        // cadence. With no clamp this would never become due.
        hb.next_attempt = Some(Instant::now() + Duration::from_secs(3600));

        // First tick clamps the wedged attempt back to within `max` and returns
        // without emitting (not yet due).
        maybe_emit_heartbeat(&project, &mut hb, || true);
        let clamped = hb.next_attempt.expect("schedule stays seeded");
        assert!(
            clamped < Instant::now() + Duration::from_secs(60),
            "a far-future next_attempt must be clamped back to within max"
        );

        // Once the clamped (≤ max) delay elapses, the next tick self-heals into
        // an emission with no manual intervention.
        std::thread::sleep(Duration::from_millis(25));
        let before = hb_line_count();
        maybe_emit_heartbeat(&project, &mut hb, || true);
        assert_eq!(
            hb_line_count(),
            before + 1,
            "wedged schedule must self-heal and emit on the next due tick"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ---------------------------------------------------------------------
    // Agent-transition decision core

    /// A workflow WITH an explicit `transitions:` block. Declares only the
    /// `review -> in-progress` bounce edge (plus the forward `review -> done`),
    /// so any other edge out of `review` is refused for an agent request.
    fn workflow_with_bounce() -> Workflow {
        let yaml = r#"
name: gated
statuses:
  - { id: backlog,     name: Backlog,     category: backlog, owner: user,  agent: orchestrator }
  - { id: todo,        name: Todo,        category: ready,   owner: agent, agent: orchestrator }
  - { id: in-progress, name: In Progress, category: active,  owner: agent, agent: developer    }
  - { id: review,      name: Review,      category: handoff, owner: user,  agent: reviewer     }
  - { id: done,        name: Done,        category: done,    owner: user                       }
transitions:
  - { from: review, to: in-progress }
  - { from: review, to: done, actions: [merge] }
"#;
        Workflow::from_yaml_str(yaml).expect("workflow parses")
    }

    #[test]
    fn decide_transition_accepts_declared_bounce_edge() {
        // review -> in-progress is a declared edge → applied, landing in the
        // active column.
        let wf = workflow_with_bounce();
        assert_eq!(
            decide_transition(&wf, Column::review(), "in-progress"),
            TransitionDecision::Apply {
                from_status: "review".into(),
                to_status: "in-progress".into(),
                to_column: Column::in_progress(),
            }
        );
    }

    #[test]
    fn decide_transition_resolves_reject_verb_to_active_status() {
        // The `reject` / `bounce` sugar resolves to the workflow's active
        // status, and that edge is declared → applied.
        let wf = workflow_with_bounce();
        for verb in ["reject", "bounce"] {
            assert_eq!(
                decide_transition(&wf, Column::review(), verb),
                TransitionDecision::Apply {
                    from_status: "review".into(),
                    to_status: "in-progress".into(),
                    to_column: Column::in_progress(),
                },
                "verb {verb} should resolve to the active status",
            );
        }
    }

    #[test]
    fn decide_transition_rejects_edge_absent_from_transitions_block() {
        // review -> backlog is a legal status pair but NOT a declared edge, and
        // this workflow declares a transitions block → agents may only take
        // sanctioned edges, so it's refused and the task must not move.
        let wf = workflow_with_bounce();
        assert_eq!(
            decide_transition(&wf, Column::review(), "backlog"),
            TransitionDecision::Reject {
                reason: "edge-not-in-workflow"
            }
        );
    }

    #[test]
    fn decide_transition_rejects_unknown_target_status() {
        let wf = workflow_with_bounce();
        assert_eq!(
            decide_transition(&wf, Column::review(), "nonexistent"),
            TransitionDecision::Reject {
                reason: "unknown-target-status"
            }
        );
    }

    #[test]
    fn decide_transition_any_to_any_when_no_transitions_block() {
        // The default workflow declares NO transitions block, so moves are
        // any-to-any (both statuses just have to be declared). A bounce from
        // review back to in-progress is allowed.
        let wf = default_workflow();
        assert_eq!(
            decide_transition(&wf, Column::review(), "in-progress"),
            TransitionDecision::Apply {
                from_status: "review".into(),
                to_status: "in-progress".into(),
                to_column: Column::in_progress(),
            }
        );
        // The verb sugar works there too.
        assert_eq!(
            decide_transition(&wf, Column::review(), "bounce"),
            TransitionDecision::Apply {
                from_status: "review".into(),
                to_status: "in-progress".into(),
                to_column: Column::in_progress(),
            }
        );
    }

    #[test]
    fn decide_transition_rejects_same_status_noop() {
        // A target resolving to the status the task is already in is a no-op
        // → refused (so we never unassign a task that wouldn't actually
        // change lanes).
        let wf = default_workflow();
        assert_eq!(
            decide_transition(&wf, Column::in_progress(), "in-progress"),
            TransitionDecision::Reject {
                reason: "target-is-current-status"
            }
        );
    }

    /// A gated workflow whose developer column (`in-progress`) is declared
    /// *after* the `adversarial-review` gate, with the gate's declared reject
    /// edge `adversarial-review -> in-progress`. Exercises `gate_reject_status`
    /// resolution over a naive "first active status in declaration order" scan,
    /// which here would pick the gate itself.
    fn gate_before_in_progress_workflow() -> Workflow {
        let yaml = r#"
name: gated
statuses:
  - { id: backlog,            name: Backlog,          category: backlog, owner: user,  agent: orchestrator      }
  - { id: adversarial-review, name: AdversarialReview, category: active, owner: agent, agent: adversarial-review }
  - { id: in-progress,        name: In Progress,      category: active,  owner: agent, agent: developer         }
  - { id: review,             name: Review,           category: handoff, owner: user,  agent: reviewer          }
  - { id: done,               name: Done,             category: done,    owner: user                            }
transitions:
  - { from: in-progress,        to: adversarial-review }
  - { from: adversarial-review, to: review }
  - { from: adversarial-review, to: in-progress }
"#;
        Workflow::from_yaml_str(yaml).expect("workflow parses")
    }

    #[test]
    fn decide_transition_bounce_follows_declared_reject_edge_past_a_leading_gate() {
        // Regression (acceptance criterion 4, bounce half): a gate whose
        // developer column (`in-progress`) is declared *after* the gate must
        // still bounce a rejected card to `in-progress`, following the declared
        // `adversarial-review -> in-progress` edge (via `gate_reject_status`).
        // A bare "first active" scan would pick `adversarial-review` — the gate
        // itself — which is a no-op bounce that would strand the reject.
        let wf = gate_before_in_progress_workflow();
        for verb in ["reject", "bounce"] {
            assert_eq!(
                decide_transition(&wf, Column::from_status_id("adversarial-review"), verb),
                TransitionDecision::Apply {
                    from_status: "adversarial-review".into(),
                    to_status: "in-progress".into(),
                    to_column: Column::in_progress(),
                },
                "verb {verb} should follow the declared reject edge to in-progress",
            );
        }
    }

    /// A gate task in the `adversarial-review` column, pinned to `assignee`.
    fn adversarial_gate_task(id: &str, assignee: Option<&str>) -> Issue {
        let mut t = in_progress_task(id, "alpha");
        t.column = Column::from_status_id("adversarial-review");
        t.assigned_to = assignee.map(str::to_string);
        t
    }

    #[test]
    fn gate_task_is_served_is_false_for_an_unassigned_gate() {
        // A gate with no assignment has no worker — the parked case the pass
        // dispatches. Deterministic: no assignment, so no pane is probed.
        let _g = crate::test_lock::acquire();
        let work_dir = std::env::temp_dir();
        let project = local_project(&work_dir);
        assert!(!gate_task_is_served(
            &project,
            &adversarial_gate_task("t-gate", None)
        ));
    }

    #[test]
    fn gate_task_is_served_is_false_for_an_unknown_released_slot() {
        // A stale `assigned_to` naming a slot no longer declared (e.g. a
        // released developer workspace) is treated as parked, not served — the
        // stale value must never suppress the gate dispatch. Deterministic: an
        // unknown workspace resolves to no machine/addr, so no pane is probed.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-gate-ghost-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);
        assert!(!gate_task_is_served(
            &project,
            &adversarial_gate_task("t-gate", Some("ghost-slot"))
        ));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn gate_task_is_served_honors_a_recent_dispatch_confirmation() {
        // A dispatch that just confirmed the assigned slot busy is authoritative:
        // the gate is served (its agent is booting/running), so the pass leaves
        // it alone and never re-dispatches it. Deterministic: the confirmation
        // short-circuits before any pane probe.
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-poller-gate-served-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let work_dir = home.join("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        let project = local_project(&work_dir);

        // The launch path's `status=confirmed` line for `alpha`.
        shelbi_state::append_dispatch_event("demo", "t-gate", "alpha", "confirmed", "busy pane observed")
            .unwrap();

        assert!(gate_task_is_served(
            &project,
            &adversarial_gate_task("t-gate", Some("alpha"))
        ));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    // -- handoff-push retry ledger ------------------------------------------

    #[test]
    fn push_retry_ledger_round_trips() {
        let l = PushRetryLedger {
            tip: "abc123".into(),
            attempts: 3,
            blocked: true,
        };
        assert_eq!(PushRetryLedger::parse(&l.encode()), Some(l.clone()));
        let r = PushRetryLedger {
            tip: "def456".into(),
            attempts: 1,
            blocked: false,
        };
        assert_eq!(PushRetryLedger::parse(&r.encode()), Some(r));
        // Garbage / empty parses to None rather than a bogus ledger.
        assert_eq!(PushRetryLedger::parse(""), None);
        assert_eq!(PushRetryLedger::parse("onlytip"), None);
    }

    #[test]
    fn push_surfaces_quietly_only_for_a_matching_blocked_tip() {
        let blocked = PushRetryLedger {
            tip: "abc".into(),
            attempts: 5,
            blocked: true,
        };
        // A matching blocked tip is "already surfaced": the poller re-attempts
        // quietly (no re-emit) rather than announcing the block again.
        assert!(PushRetryLedger::already_surfaced(Some(&blocked), "abc"));
        // A different tip (worker committed a fix) reports normally again.
        assert!(!PushRetryLedger::already_surfaced(Some(&blocked), "xyz"));
        // A non-blocked (still-retrying) ledger was never surfaced as blocked.
        let retrying = PushRetryLedger {
            tip: "abc".into(),
            attempts: 2,
            blocked: false,
        };
        assert!(!PushRetryLedger::already_surfaced(Some(&retrying), "abc"));
        assert!(!PushRetryLedger::already_surfaced(None, "abc"));
    }

    #[test]
    fn transient_push_failures_retry_then_block_at_the_cap() {
        // Drive the pure policy through repeated transient failures on one tip:
        // it must retry (incrementing) up to the cap, then block — never loop
        // unbounded (the incident was 482 retries).
        let tip = "sha-1";
        let mut prior: Option<PushRetryLedger> = None;
        let mut blocked_at = None;
        for attempt in 1..=(MAX_HANDOFF_PUSH_ATTEMPTS + 3) {
            match decide_push_failure(prior.as_ref(), tip, false) {
                PushFailureAction::Retry(l) => {
                    assert!(!l.blocked);
                    assert_eq!(l.attempts, attempt);
                    assert!(attempt < MAX_HANDOFF_PUSH_ATTEMPTS);
                    prior = Some(l);
                }
                PushFailureAction::Block { ledger, cap } => {
                    assert!(cap, "a transient cap-exceed must be a cap block");
                    assert!(ledger.blocked);
                    assert_eq!(ledger.attempts, MAX_HANDOFF_PUSH_ATTEMPTS);
                    blocked_at = Some(attempt);
                    break;
                }
            }
        }
        assert_eq!(
            blocked_at,
            Some(MAX_HANDOFF_PUSH_ATTEMPTS),
            "must block exactly at the retry cap"
        );
    }

    #[test]
    fn foreign_commit_block_is_terminal_on_the_first_failure() {
        // A terminal block (PushOutcome::Blocked — origin has foreign commits)
        // stops immediately, with no transient retries first.
        let action = decide_push_failure(None, "sha-1", true);
        match action {
            PushFailureAction::Block { ledger, cap } => {
                assert!(!cap, "a foreign-commit block is not a cap block");
                assert!(ledger.blocked);
                assert_eq!(ledger.attempts, 0);
            }
            other => panic!("expected an immediate Block, got {other:?}"),
        }
    }

    #[test]
    fn parse_pushed_tip_trusts_only_a_matching_branch() {
        // A well-formed body for the SAME branch yields its sha.
        assert_eq!(
            parse_pushed_tip("jlong/feat abc1234", "jlong/feat").as_deref(),
            Some("abc1234"),
        );
        // A body recorded for a DIFFERENT branch (a reused workspace) must be
        // ignored, so a stale branch's pushed tip can never authorise a force
        // over this branch's remote.
        assert_eq!(parse_pushed_tip("jlong/other abc1234", "jlong/feat"), None);
        // Malformed bodies (missing sha, empty, blank) yield None → fall back to
        // blocking a non-ff remote rather than forcing on garbage.
        assert_eq!(parse_pushed_tip("jlong/feat", "jlong/feat"), None);
        assert_eq!(parse_pushed_tip("", "jlong/feat"), None);
        assert_eq!(parse_pushed_tip("   ", "jlong/feat"), None);
        // One line per branch: the matching line answers wherever it sits.
        let body = "jlong/feat abc1234\njlong/other def5678";
        assert_eq!(parse_pushed_tip(body, "jlong/feat").as_deref(), Some("abc1234"));
        assert_eq!(parse_pushed_tip(body, "jlong/other").as_deref(), Some("def5678"));
    }

    #[test]
    fn upsert_pushed_tip_keeps_other_branches_and_replaces_this_one() {
        let one = upsert_pushed_tip(None, "jlong/a", "aaa1111");
        assert_eq!(one, "jlong/a aaa1111");
        // A workspace that hands off A, then runs B, still remembers A.
        let two = upsert_pushed_tip(Some(&one), "jlong/b", "bbb2222");
        assert_eq!(parse_pushed_tip(&two, "jlong/a").as_deref(), Some("aaa1111"));
        assert_eq!(parse_pushed_tip(&two, "jlong/b").as_deref(), Some("bbb2222"));
        // Re-pushing A replaces its line (moved last) rather than adding one.
        let three = upsert_pushed_tip(Some(&two), "jlong/a", "aaa3333");
        assert_eq!(three, "jlong/b bbb2222\njlong/a aaa3333");
        // Malformed lines are dropped, and the file stays bounded.
        let mut body = "garbage\n".to_string();
        for i in 0..(crate::workspace::MAX_PUSHED_TIP_BRANCHES + 5) {
            body = upsert_pushed_tip(Some(&body), &format!("b{i}"), "0123456");
        }
        assert_eq!(body.lines().count(), crate::workspace::MAX_PUSHED_TIP_BRANCHES);
        assert!(!body.contains("garbage"));
        assert_eq!(
            parse_pushed_tip(&body, &format!("b{}", crate::workspace::MAX_PUSHED_TIP_BRANCHES + 4)).as_deref(),
            Some("0123456")
        );
        assert_eq!(parse_pushed_tip(&body, "b0"), None);
    }

    #[test]
    fn a_new_tip_resets_the_retry_budget() {
        // After blocking on one tip, a failure on a *different* tip starts its
        // own fresh count — the worker's fix shouldn't inherit the old verdict.
        let old = PushRetryLedger {
            tip: "old".into(),
            attempts: MAX_HANDOFF_PUSH_ATTEMPTS,
            blocked: true,
        };
        match decide_push_failure(Some(&old), "new", false) {
            PushFailureAction::Retry(l) => {
                assert_eq!(l.tip, "new");
                assert_eq!(l.attempts, 1, "a new tip starts counting from zero");
                assert!(!l.blocked);
            }
            other => panic!("expected a fresh Retry for the new tip, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod sleep_interruptible_tests {
    use super::*;

    #[test]
    fn a_cancelled_job_wakes_from_its_tick_sleep() {
        // A quit cancels the poll thread's job and waits for it to stop; the
        // thread must not sleep out the rest of its 5s tick first.
        let job = crate::cancel::register("sleep-wakes", Some("dev"), crate::cancel::JobKind::Poll);
        let _quit = crate::cancel::begin_quit("sleep-wakes");
        let shutdown = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        sleep_interruptible(Duration::from_secs(5), &shutdown, &job);
        assert!(start.elapsed() < Duration::from_secs(1), "slept {:?}", start.elapsed());
    }
}

/// Sleep for `dur`, but wake every 100ms to honor a shutdown request or the
/// job's cancellation, so a stop or a quit doesn't wait out the tick.
fn sleep_interruptible(dur: Duration, shutdown: &Arc<AtomicBool>, job: &crate::cancel::JobGuard) {
    // The job's flag too, not just the shutdown: a quit cancels the job and then
    // waits for it to stop, so a thread asleep for its 5s tick would otherwise
    // hold every quit up for the rest of that tick.
    let step = Duration::from_millis(100);
    let mut elapsed = Duration::ZERO;
    while elapsed < dur {
        if shutdown.load(Ordering::SeqCst) || job.is_cancelled() {
            return;
        }
        let chunk = step.min(dur - elapsed);
        thread::sleep(chunk);
        elapsed += chunk;
    }
}
