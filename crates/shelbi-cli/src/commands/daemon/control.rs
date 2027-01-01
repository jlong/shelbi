//! The daemon's **mutation control socket** (`control.sock`), the one owner of
//! issue mutations. See the "Removing tmux" plan, "The daemon executes
//! mutations", and [`shelbi_proto::control`] for the wire protocol.
//!
//! A client connects, says hello, then either runs one mutation or subscribes
//! to change notifications. For a mutation the daemon:
//!
//! - runs **one mutation per issue at a time**, queued — a per-`(project, id)`
//!   mutex each job holds for its duration, so mutations on *different* issues
//!   run concurrently;
//! - takes an **expected state** (`status` + `updated_at`) and rejects the job
//!   if the issue has already moved on, and **rechecks** it immediately before
//!   the irreversible step (via the `recheck` closure `mutate::apply` invokes);
//! - **finishes even if the client disconnects** — the job runs on a detached
//!   thread holding its own output channel clone, so a closed socket only makes
//!   the output sends no-op; the merge/dispatch still completes;
//! - **finishes before the daemon exits** — every job is counted in
//!   [`ControlJobs`], the shutdown drain waits for them, and once a shutdown has
//!   begun new work is refused with [`MutationError::ShuttingDown`], so a client
//!   resends it to the next daemon;
//! - streams progress and the result to the requesting client and **announces
//!   the change to every other connected client**.
//!
//! All std threads, no async — matching the hub socket next door. The hub
//! socket's worker/event protocol is untouched.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use shelbi_core::platform::ipc::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use shelbi_orchestrator::mutate::{self, MutateError, OutputSink};
use shelbi_proto::control::{
    self, AppRequest, AttachedClient, ChangeNote, ClientInfo, ClientKind, ClientMsg, DetachSelector,
    FromClient, MutationError, MutationKind, MutationRequest, ReviewRole, ReviewSessionOp, ReviewSessionRequest,
    SaveConfigRequest, ServerMsg, StateWriteRequest, Stream, WorkspaceSessionOp, WorkspaceSessionRequest,
    CONTROL_PROTOCOL_VERSION,
};
use shelbi_state::CLIENT_VERSION;

/// The control jobs this daemon has accepted and not yet finished: what the
/// shutdown drain waits for, and the gate that refuses new work once a shutdown
/// has begun. Reads the daemon's shared stop flag rather than having its own
/// "draining" state, so every way of stopping the daemon drains the same way.
///
/// A job is admitted under the `running` lock, after checking the flag, and the
/// drain reads `running` under that lock after the flag is set. So an admission
/// either is seen by the drain or saw the flag: no job can slip past both.
pub(super) struct ControlJobs {
    stop: Arc<AtomicBool>,
    running: Mutex<BTreeMap<u64, String>>,
    next_id: AtomicU64,
}

impl ControlJobs {
    pub(super) fn new(stop: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            stop,
            running: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
        })
    }

    /// Count work that runs whether or not a shutdown has begun.
    fn track(self: &Arc<Self>, label: String) -> JobGuard {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        self.insert(&mut running, label)
    }

    /// Count a new job: `Ok` to run it, `Err` when a shutdown has begun and it
    /// must be refused. Either way the guard holds the drain until the reply is
    /// on its way, so the client hears the answer.
    fn admit(self: &Arc<Self>, label: String) -> Result<JobGuard, JobGuard> {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        let draining = self.stop.load(Ordering::SeqCst);
        let guard = self.insert(&mut running, label);
        if draining {
            Err(guard)
        } else {
            Ok(guard)
        }
    }

    fn insert(self: &Arc<Self>, running: &mut BTreeMap<u64, String>, label: String) -> JobGuard {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        running.insert(id, label);
        JobGuard {
            jobs: self.clone(),
            id,
        }
    }

    /// Count a job from a test outside this module; dropping the answer ends it.
    #[cfg(test)]
    pub(super) fn begin_for_test(self: &Arc<Self>, label: &str) -> impl Drop {
        self.track(label.to_string())
    }

    /// Whether nothing is running.
    pub(super) fn is_idle(&self) -> bool {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
    }

    /// The jobs still running, named, oldest first.
    pub(super) fn running(&self) -> Vec<String> {
        let running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        running.values().cloned().collect()
    }
}

/// One counted job. Released on drop, so a panicking job can't hold the drain
/// for its whole deadline.
struct JobGuard {
    jobs: Arc<ControlJobs>,
    id: u64,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        let mut running = self.jobs.running.lock().unwrap_or_else(|p| p.into_inner());
        running.remove(&self.id);
    }
}

/// What a connection's writer thread takes from its queue.
enum Outgoing {
    /// A frame to write to the client.
    Msg(ServerMsg),
    /// Queued behind a job's reply: reached once that reply is written, and only
    /// then does the drain stop counting the job. So a job the drain waited for
    /// has told its client, rather than exiting with the reply still queued.
    Flushed(JobGuard),
}

/// The sending side of a connection's writer queue. Job threads and the
/// broadcaster push whole messages through it, so frames never interleave.
#[derive(Clone)]
struct Outbox(Sender<Outgoing>);

impl Outbox {
    /// Queue `msg`. A failure means the client is gone, which never stops a job.
    fn send(&self, msg: ServerMsg) -> Result<(), std::sync::mpsc::SendError<Outgoing>> {
        self.0.send(Outgoing::Msg(msg))
    }

    /// Release `job` once everything queued so far is written. With the writer
    /// gone the send fails and drops the guard, which releases it at once.
    fn release_after_flush(&self, job: JobGuard) {
        let _ = self.0.send(Outgoing::Flushed(job));
    }
}

/// Shared control-socket state: per-issue serialization locks and the set of
/// connected subscribers to notify of changes. Cheap to clone (`Arc`).
#[derive(Clone)]
pub(super) struct ControlState {
    inner: Arc<Inner>,
}

/// Key into the per-issue lock table: `(project, issue id)`.
type IssueKey = (String, String);

/// The mutation executor the daemon runs under the per-issue lock. Defaults to
/// [`mutate::apply`]; a test substitutes a stub so no real git/`gh`/agent runs.
/// Signature mirrors [`mutate::apply`].
type ApplyFn = dyn Fn(
        &str,
        &str,
        &MutationKind,
        &mut dyn OutputSink,
        &mut dyn FnMut() -> Result<(), MutateError>,
    ) -> Result<ChangeNote, MutateError>
    + Send
    + Sync;

/// The project/shelbi quit and daemon-stop operations behind the control
/// socket's lifecycle commands (removing-tmux Phase 4f). Behind a trait so the
/// in-process control-socket tests can assert the wiring (which command ran,
/// whether the daemon was asked to stop) without ending real sessions or
/// killing the test's own process. The production impl composes
/// [`shelbi_orchestrator::quit`] and the daemon's shutdown.
pub(super) trait LifecycleOps: Send + Sync {
    /// Quit one project: end its sessions, drain the quit barrier, mark closed.
    ///
    /// Each step is reported to `report` as it starts and finishes.
    fn quit_project(&self, project: &str, report: QuitReport);
    /// Quit Shelbi: close every project and end all sessions (but do NOT stop
    /// the daemon yet — the handler acks the client first, then calls
    /// [`stop_daemon`](Self::stop_daemon)).
    fn quit_shelbi(&self, report: QuitReport);
    /// Stop the daemon: flip the shared stop flag and wake the hub accept loop
    /// so the process drains and exits. Nothing restarts it (the projects are
    /// already closed).
    fn stop_daemon(&self);
    /// This daemon's version, for the out-of-date check against a subscriber's
    /// announced client version.
    fn daemon_version(&self) -> String;
}

/// Where a quit reports its steps ([`shelbi_orchestrator::quit::Report`]).
pub(super) type QuitReport<'a> = shelbi_orchestrator::quit::Report<'a>;

/// A quit's step reporter for the client on `tx`: each step goes to it as a
/// [`ServerMsg::Progress`], but only when the client announced this daemon's
/// own version. That's the one client sure to read the message; any other sees
/// the quit's `Done` alone, as before, so this needs no protocol bump.
fn progress_to(
    tx: &Outbox,
    request_id: u64,
    client_version: &Option<String>,
    state: &ControlState,
) -> impl Fn(shelbi_proto::control::Step) + Sync {
    let tx = std::sync::Mutex::new(
        (client_version.as_deref() == Some(state.inner.lifecycle.daemon_version().as_str()))
            .then(|| tx.0.clone()),
    );
    move |step| {
        if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            let _ = tx.send(Outgoing::Msg(ServerMsg::Progress { request_id, step }));
        }
    }
}

/// The production [`LifecycleOps`]: real quit composition + daemon shutdown.
pub(super) struct DaemonLifecycle {
    /// The daemon's shared stop flag (shared with the hub + control accept
    /// loops and the idle monitor).
    pub stop: Arc<AtomicBool>,
    /// The hub socket path — a self-connect to it wakes the blocking hub accept
    /// loop so a stop takes effect promptly (the same wake the idle monitor and
    /// signal path use).
    pub hub_sock: std::path::PathBuf,
}

impl LifecycleOps for DaemonLifecycle {
    fn quit_project(&self, project: &str, report: QuitReport) {
        let _ = shelbi_orchestrator::quit::quit_project(project, report);
    }

    fn quit_shelbi(&self, report: QuitReport) {
        let _ = shelbi_orchestrator::quit::quit_shelbi(report);
    }

    fn stop_daemon(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking hub accept loop; the control accept loop polls the
        // flag on its own 50ms cadence so it needs no wake.
        let _ = UnixStream::connect(&self.hub_sock);
    }

    fn daemon_version(&self) -> String {
        CLIENT_VERSION.to_string()
    }
}

/// An inert [`LifecycleOps`] for the unit tests that never exercise the quit
/// path: quitting is a no-op and the daemon is never stopped, so a test that
/// only checks the mutation / broadcast behavior can't accidentally kill the
/// test process.
#[cfg(test)]
struct InertLifecycle;

#[cfg(test)]
impl LifecycleOps for InertLifecycle {
    fn quit_project(&self, _project: &str, _report: QuitReport) {}
    fn quit_shelbi(&self, _report: QuitReport) {}
    fn stop_daemon(&self) {}
    fn daemon_version(&self) -> String {
        CLIENT_VERSION.to_string()
    }
}

struct Inner {
    /// One mutex per `(project, id)`. A mutation job holds its issue's mutex for
    /// its whole duration; different issues use different mutexes and run
    /// concurrently. Entries are never removed — there are only as many as there
    /// are distinct issues touched in a daemon's lifetime.
    issue_locks: Mutex<HashMap<IssueKey, Arc<Mutex<()>>>>,
    /// Connected subscriber connections, keyed by connection id, each with the
    /// sender feeding its writer thread. Every subscriber (including an info-less
    /// internal watcher) is here, for `Changed`/`Reexec` broadcasts.
    subscribers: Mutex<HashMap<u64, Outbox>>,
    /// The **attached UI clients** registry: the subset of subscribers that
    /// announced a [`ClientInfo`], keyed by connection id, each with its info,
    /// attach time, and writer sender. This is what `shelbi detach` lists and
    /// targets; an entry is removed when its connection closes (detected by the
    /// handler's read loop ending, so a client that dies without a goodbye is
    /// still reaped).
    clients: Mutex<HashMap<u64, RegisteredClient>>,
    next_conn_id: AtomicU64,
    /// The mutation executor (see [`ApplyFn`]).
    apply: Box<ApplyFn>,
    /// The quit/stop operations behind the lifecycle commands.
    lifecycle: Arc<dyn LifecycleOps>,
    /// The app requests' runner (see [`FarFn`]).
    far: Arc<FarFn>,
    /// The jobs the shutdown drain waits for.
    jobs: Arc<ControlJobs>,
}

/// Runs one app request ([`ClientMsg::AppRequest`]) for a project. Defaults
/// to [`shelbi_orchestrator::far::answer`]; a test substitutes a stub.
type FarFn = dyn Fn(&str, shelbi_app::far::Request) -> shelbi_app::far::Reply + Send + Sync;

/// One attached UI client in the registry: its announced identity, the time it
/// attached (daemon-stamped RFC3339), and the sender feeding its writer thread
/// (so the daemon can push it a [`ServerMsg::Detach`]).
struct RegisteredClient {
    info: ClientInfo,
    attached_at: String,
    tx: Outbox,
}

impl ControlState {
    /// Production state: the real `mutate::apply` executor, the given lifecycle
    /// ops (which capture the daemon's stop flag + hub socket), and the job
    /// count the daemon's shutdown drain watches.
    pub(super) fn production(lifecycle: Arc<dyn LifecycleOps>, jobs: Arc<ControlJobs>) -> Self {
        Self::build(
            Box::new(|project, id, kind, sink, recheck| {
                mutate::apply(project, id, kind, sink, recheck)
            }),
            lifecycle,
            jobs,
        )
    }

    /// Test/default state: production executor, inert lifecycle ops (no project
    /// is quit and the daemon is never stopped). Used by the broadcast/lock
    /// unit tests that never exercise the lifecycle path.
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_apply(Box::new(|project, id, kind, sink, recheck| {
            mutate::apply(project, id, kind, sink, recheck)
        }))
    }

    #[cfg(test)]
    fn with_apply(apply: Box<ApplyFn>) -> Self {
        Self::with_apply_and_lifecycle(apply, Arc::new(InertLifecycle))
    }

    #[cfg(test)]
    fn with_apply_and_lifecycle(apply: Box<ApplyFn>, lifecycle: Arc<dyn LifecycleOps>) -> Self {
        let jobs = ControlJobs::new(Arc::new(AtomicBool::new(false)));
        Self::build(apply, lifecycle, jobs)
    }

    fn build(apply: Box<ApplyFn>, lifecycle: Arc<dyn LifecycleOps>, jobs: Arc<ControlJobs>) -> Self {
        Self {
            inner: Arc::new(Inner {
                issue_locks: Mutex::new(HashMap::new()),
                subscribers: Mutex::new(HashMap::new()),
                clients: Mutex::new(HashMap::new()),
                next_conn_id: AtomicU64::new(1),
                apply,
                lifecycle,
                far: Arc::new(shelbi_orchestrator::far::answer),
                jobs,
            }),
        }
    }

    /// This state running app requests with `far` instead (tests).
    #[cfg(test)]
    fn with_far(self, far: Arc<FarFn>) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|_| panic!("a fresh state"));
        Self {
            inner: Arc::new(Inner { far, ..inner }),
        }
    }

    fn issue_lock(&self, project: &str, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.inner.issue_locks.lock().unwrap();
        locks
            .entry((project.to_string(), id.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn register(&self, conn_id: u64, tx: Outbox) {
        self.inner.subscribers.lock().unwrap().insert(conn_id, tx);
    }

    fn unregister(&self, conn_id: u64) {
        self.inner.subscribers.lock().unwrap().remove(&conn_id);
        self.inner.clients.lock().unwrap().remove(&conn_id);
    }

    /// Register (or refresh, on a reconnect) an attached UI client. Stamps the
    /// attach time daemon-side so a client can't spoof it.
    fn register_client(&self, conn_id: u64, info: ClientInfo, tx: Outbox) {
        let attached_at = now_rfc3339();
        self.inner.clients.lock().unwrap().insert(
            conn_id,
            RegisteredClient {
                info,
                attached_at,
                tx,
            },
        );
    }

    /// A snapshot of the attached UI clients, newest first by attach time, for
    /// [`ServerMsg::ClientList`].
    fn list_clients(&self) -> Vec<AttachedClient> {
        let clients = self.inner.clients.lock().unwrap();
        let mut out: Vec<AttachedClient> = clients
            .values()
            .map(|c| AttachedClient {
                client_id: c.info.client_id.clone(),
                kind: c.info.kind,
                host: c.info.host.clone(),
                pid: c.info.pid,
                project: c.info.project.clone(),
                attached_at: c.attached_at.clone(),
            })
            .collect();
        // Stable, readable order: oldest attach first (then by id to break ties).
        out.sort_by(|a, b| {
            a.attached_at
                .cmp(&b.attached_at)
                .then_with(|| a.client_id.cmp(&b.client_id))
        });
        out
    }

    /// Push a [`ServerMsg::Detach`] to every attached client matching `selector`,
    /// returning how many were signalled. The entries are *not* removed here —
    /// each client disconnects in response and the handler's read loop reaps it,
    /// which also handles a client that never acts on the push.
    fn detach_clients(&self, selector: &DetachSelector, reason: &str) -> u32 {
        let clients = self.inner.clients.lock().unwrap();
        let mut count = 0u32;
        for c in clients.values() {
            let matches = match selector {
                DetachSelector::All => true,
                DetachSelector::AllExcept { client_id } => c.info.client_id != *client_id,
                DetachSelector::One { client_id } => c.info.client_id == *client_id,
            };
            if matches {
                let _ = c.tx.send(ServerMsg::Detach {
                    reason: reason.to_string(),
                });
                count += 1;
            }
        }
        count
    }

    /// Announce `note` to every subscriber except `origin` (which gets the
    /// mutation's own `Done`). A dead subscriber's send just fails and is
    /// ignored; its handler unregisters it on disconnect.
    fn broadcast(&self, origin: u64, note: &ChangeNote) {
        let subs = self.inner.subscribers.lock().unwrap();
        for (&conn_id, tx) in subs.iter() {
            if conn_id == origin {
                continue;
            }
            let _ = tx.send(ServerMsg::Changed(note.clone()));
        }
    }

    /// Push `msg` to *every* subscriber (the reload re-exec signal, which must
    /// reach all attached clients including whoever asked for the reload if it
    /// happens to be subscribed). A dead subscriber's send just fails.
    fn broadcast_all(&self, msg: &ServerMsg) {
        let subs = self.inner.subscribers.lock().unwrap();
        for tx in subs.values() {
            let _ = tx.send(msg.clone());
        }
    }
}

/// The current time as an RFC3339 string (seconds precision, UTC), for a
/// client's daemon-stamped attach time.
fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Bind the control socket (0600, like the hub socket). Returns the listener for
/// [`serve`] to run on its own thread.
pub(super) fn bind(path: &std::path::Path) -> anyhow::Result<UnixListener> {
    use anyhow::Context;
    // A stale socket from a crashed daemon blocks bind; the hub's single-instance
    // lock guarantees we are the only daemon, so removing it is safe.
    let _ = std::fs::remove_file(path);
    // Tighten the umask around bind() so the socket inode is created 0600 from
    // the start, closing the window between bind() and the chmod below where a
    // local peer could connect. Mask only the group/other bits (`0o077`), never
    // owner-execute: `umask` is process-global, and a value that cleared
    // owner-x (e.g. `0o177`) would strip the search bit from any *directory* a
    // concurrent thread creates in this same window, leaving it unusable
    // (EACCES). Harmless for a lone daemon process, but in the test binary many
    // threads create board/home dirs in parallel — see the rt-cli test env-lock
    // race. `0o077` yields the identical 0600 socket while leaving 0700 dirs.
    let bind_result = shelbi_core::platform::with_umask(0o077, || UnixListener::bind(path));
    let listener =
        bind_result.with_context(|| format!("binding control socket at {}", path.display()))?;
    // Windows: the socket inherits its directory's per-user ACL.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 600 {}", path.display()))?;
    }
    Ok(listener)
}

/// Accept loop for the control socket. Polls `close` between accepts (nonblocking
/// listener), so it needs no self-connect wake. `close` is not the daemon's stop
/// flag: this keeps accepting through the shutdown drain, so a client that
/// connects then is told to retry (a `ShuttingDown` refusal) instead of being
/// turned away with a connection error it can't tell from a dead daemon.
pub(super) fn serve(listener: UnixListener, state: ControlState, close: Arc<AtomicBool>) {
    if listener.set_nonblocking(true).is_err() {
        eprintln!("shelbi daemon: control socket could not enter nonblocking mode; not serving");
        return;
    }
    while !close.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                // The listener is nonblocking so we can poll `stop` between
                // accepts; on macOS/BSD an accepted socket *inherits* that flag,
                // which would make the per-connection blocking read loop treat a
                // momentary WouldBlock as EOF. Force each connection back to
                // blocking.
                let _ = stream.set_nonblocking(false);
                let state = state.clone();
                thread::spawn(move || handle_client(stream, state));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("shelbi daemon: control accept error: {e}");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Handle one control connection: hello, then a mix of mutate / subscribe
/// requests until the client goes away.
fn handle_client(stream: UnixStream, state: ControlState) {
    let conn_id = state.inner.next_conn_id.fetch_add(1, Ordering::SeqCst);
    let Ok(write_half) = stream.try_clone() else {
        return;
    };

    // One writer thread owns the socket write-half; job threads and the
    // broadcaster push whole `ServerMsg`s through this channel, so frames are
    // never interleaved mid-write.
    let (tx, rx): (Sender<Outgoing>, Receiver<Outgoing>) = std::sync::mpsc::channel();
    let tx = Outbox(tx);
    let writer = thread::spawn(move || writer_loop(write_half, rx));

    // The version the client announced in its hello, so a `Subscribe` can be
    // told straight away that it is out of date (Phase 4f).
    let mut client_version: Option<String> = None;

    let mut reader = FrameReader::new(stream);
    loop {
        let msg = match reader.next() {
            Ok(Some(FromClient::Message(m))) => m,
            // From a newer Shelbi on another machine: say so, and go on.
            Ok(Some(FromClient::Unknown { request_id })) => {
                if let Some(id) = request_id {
                    let _ = tx.send(control::unknown_request(id));
                }
                continue;
            }
            Ok(None) => break,  // clean EOF
            Err(_) => break,    // framing/io error: drop the connection
        };
        match msg {
            ClientMsg::Hello {
                client_version: cv,
                ..
            } => {
                client_version = Some(cv);
                let _ = tx.send(ServerMsg::Hello {
                    protocol: CONTROL_PROTOCOL_VERSION,
                    daemon_version: state.inner.lifecycle.daemon_version(),
                });
            }
            ClientMsg::Subscribe { info } => {
                state.register(conn_id, tx.clone());
                // A remote window's link (another machine's app, over this
                // machine's relay) agreed on features before it opened
                // and can't re-exec this daemon's binary anyway: it is never
                // told to for a version difference. A deliberate reload still
                // reaches it (`ReloadClients` broadcasts to every subscriber).
                let remote = info.as_ref().is_some_and(|i| i.kind == ClientKind::Remote);
                // When the subscriber announced its identity, track it as an
                // attached UI client so `shelbi detach` can list and target it.
                if let Some(info) = info {
                    state.register_client(conn_id, info, tx.clone());
                }
                // If this subscriber announced a different version than ours it
                // is out of date: tell it to re-exec (a TUI) / prompt for
                // relaunch (the desktop app) right away, so it stops sending
                // commands before it does anything else.
                if let Some(cv) = client_version.as_ref().filter(|_| !remote) {
                    if *cv != state.inner.lifecycle.daemon_version() {
                        let _ = tx.send(ServerMsg::Reexec {
                            reason: format!(
                                "client {cv} is out of date (daemon {})",
                                state.inner.lifecycle.daemon_version()
                            ),
                        });
                    }
                }
            }
            ClientMsg::Mutate(req) => {
                // Detached: the job outlives this connection so a client that
                // closes mid-merge doesn't abandon the work half-done.
                let label = format!("{}:{}/{}", req.kind.verb(), req.project, req.id);
                let job_state = state.clone();
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_job(conn_id, req, job_state, tx)
                });
            }
            ClientMsg::QuitProject {
                request_id,
                project,
            } => {
                // Runs inline on this connection's handler thread (other clients
                // have their own threads). Marks the project closed, drains its
                // quit barrier, ends its sessions, then acks. Runs during a
                // shutdown too (a quit is how a user gets out, and its client
                // doesn't retry), counted so the daemon doesn't exit mid-quit.
                let job = state.inner.jobs.track(format!("quit:{project}"));
                let report = progress_to(&tx, request_id, &client_version, &state);
                state.inner.lifecycle.quit_project(&project, &report);
                let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
                tx.release_after_flush(job);
            }
            ClientMsg::QuitShelbi { request_id } => {
                // Close every project and end all sessions, ACK the client, then
                // stop the daemon — acking before the stop so the reply isn't
                // lost to the shutdown race. Counted like a project quit.
                let job = state.inner.jobs.track("quit-shelbi".to_string());
                let report = progress_to(&tx, request_id, &client_version, &state);
                state.inner.lifecycle.quit_shelbi(&report);
                let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
                tx.release_after_flush(job);
                state.inner.lifecycle.stop_daemon();
            }
            ClientMsg::ReloadClients { request_id } => {
                // Tell every attached client to re-exec, then ack the requester.
                state.broadcast_all(&ServerMsg::Reexec {
                    reason: "shelbi reload".to_string(),
                });
                let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
            }
            ClientMsg::ReviewSession(req) => {
                // Detached like a mutation: the daemon owns the review sessions'
                // lifetime, so a client that detaches right after asking doesn't
                // abandon a half-spawned (or half-torn-down) interface.
                let label = format!("review-session:{}/{}", req.project, req.task);
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_review_session_job(req, tx)
                });
            }
            ClientMsg::WorkspaceSession(req) => {
                // The dev-workspace twin of ReviewSession; detached for the same
                // reason (the daemon owns the editor/diff sessions' lifetime).
                let label = format!("workspace-session:{}/{}", req.project, req.workspace);
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_workspace_session_job(req, tx)
                });
            }
            ClientMsg::ListClients { request_id } => {
                let clients = state.list_clients();
                let _ = tx.send(ServerMsg::ClientList {
                    request_id,
                    clients,
                });
            }
            ClientMsg::DetachClients {
                request_id,
                selector,
                reason,
            } => {
                // Push a Detach to every matching attached client, then ack with
                // the count. Each client leaves on its own; the registry entries
                // are reaped as their connections close.
                let count = state.detach_clients(&selector, &reason);
                let _ = tx.send(ServerMsg::Detached { request_id, count });
            }
            ClientMsg::WriteState(req) => {
                // Detached like a mutation, so a client that leaves right after
                // asking still gets its write made (and announced).
                let label = format!("write-state:{}", req.project);
                let job_state = state.clone();
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_state_write(conn_id, req, job_state, tx)
                });
            }
            ClientMsg::SaveConfig(req) => {
                // Detached like a mutation: a save the client walked away
                // from still lands whole (or not at all).
                let label = format!("save-config:{}/{}", req.project, req.surface);
                let job_state = state.clone();
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_save_config(req, job_state, tx)
                });
            }
            ClientMsg::AppRequest(req) => {
                let label = format!("app-request:{}", req.project);
                let job_state = state.clone();
                spawn_job(&state, &tx, req.request_id, label, move |tx| {
                    run_app_request(req, job_state, tx)
                });
            }
        }
    }

    // The client is gone. Stop announcing to it and drop our sender so the
    // writer thread finishes once in-flight job threads release their clones.
    state.unregister(conn_id);
    drop(tx);
    let _ = writer.join();
}

/// Start one counted job on a detached thread, or, when the daemon is shutting
/// down, refuse it: the refusal promises it didn't start, so the client can send
/// it again to the next daemon.
fn spawn_job(
    state: &ControlState,
    tx: &Outbox,
    request_id: u64,
    label: String,
    job: impl FnOnce(Outbox) + Send + 'static,
) {
    match state.inner.jobs.admit(label) {
        Ok(guard) => {
            let tx = tx.clone();
            thread::spawn(move || {
                job(tx.clone());
                tx.release_after_flush(guard);
            });
        }
        Err(guard) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::ShuttingDown,
            });
            tx.release_after_flush(guard);
        }
    }
}

/// Drain `rx`, encoding each message to a frame on the socket. Exits when the
/// channel closes (all senders dropped) or a write fails (client gone).
fn writer_loop(mut sock: UnixStream, rx: Receiver<Outgoing>) {
    while let Ok(item) = rx.recv() {
        let msg = match item {
            Outgoing::Msg(msg) => msg,
            Outgoing::Flushed(job) => {
                drop(job);
                continue;
            }
        };
        let Ok(bytes) = control::encode(&msg) else {
            continue;
        };
        if sock.write_all(&bytes).is_err() || sock.flush().is_err() {
            // Client gone — keep draining so senders don't block, but stop
            // writing. (The channel is unbounded, so recv never blocks a sender.)
            break;
        }
    }
    // Drain any remaining queued messages so job-thread sends return promptly.
    // Dropping a queued `Flushed` here is what releases a job whose client left.
    while rx.recv().is_ok() {}
}

/// Run one mutation under its per-issue lock, with the expected-state gate and
/// the recheck closure, then report the result and broadcast the change.
fn run_job(origin: u64, req: MutationRequest, state: ControlState, tx: Outbox) {
    let request_id = req.request_id;

    // Serialize per issue. `add` with no explicit id uses an empty key — those
    // can't collide meaningfully (the store's create is exclusive), so they
    // share one lock harmlessly.
    let lock = state.issue_lock(&req.project, &req.id);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    let mut sink = DaemonSink {
        tx: tx.clone(),
        request_id,
    };
    // Expected-state gate: refused up front if the issue already moved on,
    // and rechecked immediately before the irreversible step `mutate::apply`
    // performs. A pure revision bump with an unchanged status on a remote
    // board is a self-write, not a conflict: see `mutate::is_stale_change`.
    let apply = |project: &str, id: &str, kind: &MutationKind, sink: &mut dyn OutputSink, recheck: mutate::Recheck<'_>| {
        (state.inner.apply)(project, id, kind, sink, recheck)
    };
    match mutate::apply_expecting(&req.project, &req.id, req.expected.as_ref(), &req.kind, &mut sink, &apply) {
        Ok(note) => {
            // The requester learns the revision its own change produced, so a
            // follow-up on the same issue isn't refused as stale.
            let _ = tx.send(ServerMsg::Done {
                request_id,
                state: note.state(),
                // The issue it acted on: for an add, the id just created.
                id: (!note.id.is_empty()).then(|| note.id.clone()),
            });
            // Announce to the other connected clients.
            state.broadcast(origin, &note);
        }
        Err(e) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: e.into(),
            });
        }
    }
}

/// Make one project-state write (protocol v7) through
/// [`shelbi_orchestrator::state_write::apply`], reply to the requester, and
/// announce it to every other subscriber, so their views of the project
/// refresh. Not an issue mutation: no per-issue lock or expected state (the
/// state files carry their own locks), and the note names no issue.
fn run_state_write(origin: u64, req: StateWriteRequest, state: ControlState, tx: Outbox) {
    let request_id = req.request_id;
    let mut progress = |text: &str| {
        let _ = tx.send(ServerMsg::Line {
            request_id,
            stream: Stream::Stderr,
            text: text.to_string(),
        });
    };
    match shelbi_orchestrator::state_write::apply_with_progress(&req.project, &req.write, &mut progress) {
        Ok(()) => {
            let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
            state.broadcast(origin, &state_write_note(&req));
        }
        Err(message) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend { message },
            });
        }
    }
}

/// The `Changed` note announcing `req`: the project, no issue, the write's verb.
fn state_write_note(req: &StateWriteRequest) -> ChangeNote {
    ChangeNote {
        project: req.project.clone(),
        id: String::new(),
        verb: req.write.verb().to_string(),
        status: String::new(),
        updated_at: String::new(),
    }
}

/// Carry out one review-session request (`rt-tui-review`): start/stop the
/// editor/diff/server sessions of a review slot through
/// [`shelbi_orchestrator::review_session`], then report the result keyed by
/// `request_id`. These are not issue mutations (no board change, no
/// expected-state gate), so they skip the per-issue lock and the recheck; the
/// orchestrator calls are themselves idempotent and best-effort.
fn run_review_session_job(req: ReviewSessionRequest, tx: Outbox) {
    use shelbi_orchestrator::review_session::{self, ReviewContentRole};
    let request_id = req.request_id;
    let result = match req.op {
        ReviewSessionOp::Ensure { role } => {
            let role = match role {
                ReviewRole::Editor => ReviewContentRole::Editor,
                ReviewRole::Diff => ReviewContentRole::Diff,
            };
            review_session::ensure_content_session(&req.project, &req.task, role)
        }
        ReviewSessionOp::Close => review_session::close_review(&req.project, &req.task),
        ReviewSessionOp::Load { workspace } => {
            // Load a queued review task onto the chosen (free) slot — the same
            // path the tmux review-load Enter runs: check out the branch, run
            // the status's enter transition to boot and health-check the dev
            // server, and start the review agent. On success publish the
            // `ReviewOpened` layout event so subscribed clients open the native
            // review interface now the slot is serving
            // (`rt-tui-review-load-queued`). The load is self-locking (the
            // project-scoped review-load lock) and non-evicting, so a busy slot
            // is rejected rather than evicted.
            let loaded =
                shelbi_orchestrator::load::load_review_task(&req.project, &req.task, &workspace);
            if loaded.is_ok() {
                shelbi_state::publish_layout(
                    &req.project,
                    shelbi_state::LayoutEvent::ReviewOpened {
                        workspace: workspace.clone(),
                        task: req.task.clone(),
                    },
                );
            }
            loaded.map(|_| ())
        }
        ReviewSessionOp::Bump { workspace } => {
            // Bump a queued issue onto an occupied review slot
            // (`bump-queued-review`): at once when its agent is idle (then
            // open it, as a Load does), else a pending bump the poller
            // completes when the turn ends; the client hears which from the
            // waiting line.
            use shelbi_orchestrator::review_bump::{self, BumpOutcome};
            match review_bump::request_bump(&req.project, &req.task, &workspace) {
                Ok(BumpOutcome::Loaded { .. }) => {
                    shelbi_state::publish_layout(
                        &req.project,
                        shelbi_state::LayoutEvent::ReviewOpened {
                            workspace: workspace.clone(),
                            task: req.task.clone(),
                        },
                    );
                    Ok(())
                }
                Ok(BumpOutcome::Waiting { .. }) => {
                    let _ = tx.send(ServerMsg::Line {
                        request_id,
                        stream: Stream::Stdout,
                        text: shelbi_proto::control::BUMP_WAITING_LINE.to_string(),
                    });
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        ReviewSessionOp::CancelBump { workspace } => {
            shelbi_orchestrator::review_bump::cancel_bump(&req.project, &req.task, &workspace).map(|_| ())
        }
    };
    match result {
        Ok(()) => {
            let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
        }
        Err(e) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend {
                    message: e.to_string(),
                },
            });
        }
    }
}

/// Carry out one workspace-session request (the workspace-sidebar task):
/// start/stop a dev workspace's editor/diff content sessions, or its user
/// shell (`dt-workspace-view`), through
/// [`shelbi_orchestrator::workspace_session`], then report the result keyed by
/// `request_id`. The dev-workspace twin of [`run_review_session_job`]; like it,
/// these are not issue mutations, so they skip the per-issue lock and recheck —
/// the orchestrator calls are idempotent and best-effort.
fn run_workspace_session_job(req: WorkspaceSessionRequest, tx: Outbox) {
    use shelbi_orchestrator::review_session::ReviewContentRole;
    use shelbi_orchestrator::workspace_session;
    let request_id = req.request_id;
    let result = match req.op {
        WorkspaceSessionOp::Ensure { role } => {
            let role = match role {
                ReviewRole::Editor => ReviewContentRole::Editor,
                ReviewRole::Diff => ReviewContentRole::Diff,
            };
            workspace_session::ensure_content_session(&req.project, &req.workspace, role)
        }
        WorkspaceSessionOp::Close => {
            workspace_session::close_content(&req.project, &req.workspace)
        }
        WorkspaceSessionOp::EnsureShell => {
            workspace_session::ensure_user_shell(&req.project, &req.workspace)
        }
        WorkspaceSessionOp::CloseShell => {
            workspace_session::close_user_shell(&req.project, &req.workspace)
        }
    };
    match result {
        Ok(()) => {
            let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
        }
        Err(e) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend {
                    message: e.to_string(),
                },
            });
        }
    }
}

/// Write one config save a client planned (`SaveConfig`, protocol v8):
/// [`shelbi_state::config_write::apply`] validates it against the project
/// (paths inside the surface's config, YAML re-parsed with this binary's
/// loader), checks each file is as the client read it, and writes it. Saves
/// of one project's surface run one at a time, so two can't both pass their
/// checks before either writes.
fn run_save_config(req: SaveConfigRequest, state: ControlState, tx: Outbox) {
    use shelbi_state::config_write::{self, WriteError};
    let request_id = req.request_id;
    let failed = |error: MutationError| {
        let _ = tx.send(ServerMsg::Failed { request_id, error });
    };
    let plan: config_write::Plan = match serde_json::from_value(req.plan) {
        Ok(plan) => plan,
        Err(e) => {
            return failed(MutationError::Backend {
                message: format!("a config save this daemon can't read: {e}"),
            })
        }
    };
    if plan.surface.as_str() != req.surface {
        return failed(MutationError::Backend {
            message: format!("a {} save that writes {}", req.surface, plan.surface.as_str()),
        });
    }
    let lock = state.issue_lock(&req.project, &format!("config:{}", req.surface));
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    match config_write::apply(&req.project, &plan) {
        Ok(()) => {
            let _ = tx.send(ServerMsg::Done { request_id, state: None, id: None });
        }
        Err(WriteError::Changed(paths)) => failed(MutationError::ConfigChanged {
            paths: paths.iter().map(|p| p.display().to_string()).collect(),
        }),
        Err(e) => failed(MutationError::Backend { message: e.to_string() }),
    }
}

/// Run one app request (`AppRequest`, protocol v8) and reply with its
/// answer: a workspace or machine change, a machine check, an editor
/// session (`shelbi_orchestrator::far`).
fn run_app_request(req: AppRequest, state: ControlState, tx: Outbox) {
    let request_id = req.request_id;
    // What a newer Shelbi says that this one has no field for.
    let mut unread = Vec::new();
    let read: Result<shelbi_app::far::Request, _> = serde_ignored::deserialize(req.body, |path| unread.push(path.to_string()));
    let request = match read {
        Ok(r) if unread.is_empty() || !r.saves_settings() => r,
        // Saving the rest would report a setting saved that wasn't.
        Ok(_) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend {
                    message: format!(
                        "its Shelbi doesn't know a setting in this ({}), so nothing was saved. Update Shelbi there",
                        unread.join(", ")
                    ),
                },
            });
            return;
        }
        Err(e) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend {
                    // `unknown variant`: the near side of an older Shelbi reads
                    // that as "update Shelbi there" (`far_files`).
                    message: format!("{} ({e})", control::UNKNOWN_REQUEST),
                },
            });
            return;
        }
    };
    let reply = (state.inner.far)(&req.project, request);
    match serde_json::to_value(&reply) {
        Ok(body) => {
            let _ = tx.send(ServerMsg::Reply { request_id, body });
        }
        Err(e) => {
            let _ = tx.send(ServerMsg::Failed {
                request_id,
                error: MutationError::Backend { message: e.to_string() },
            });
        }
    }
}

/// An [`OutputSink`] that streams each line to the requesting client as a
/// [`ServerMsg::Line`]. A failed send (client gone) is ignored — the mutation
/// still runs to completion.
struct DaemonSink {
    tx: Outbox,
    request_id: u64,
}

impl OutputSink for DaemonSink {
    fn emit(&mut self, stream: Stream, text: &str) {
        let _ = self.tx.send(ServerMsg::Line {
            request_id: self.request_id,
            stream,
            text: text.to_string(),
        });
    }
}

/// Reads length-prefixed control frames off a blocking socket, buffering partial
/// reads. (A sibling of the client's reader; kept local so the daemon doesn't
/// depend on `shelbi-client`.)
struct FrameReader {
    inner: UnixStream,
    buf: Vec<u8>,
    start: usize,
}

impl FrameReader {
    fn new(inner: UnixStream) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(4096),
            start: 0,
        }
    }

    fn next(&mut self) -> Result<Option<FromClient>, shelbi_proto::ProtoError> {
        loop {
            match control::decode_client(&self.buf[self.start..]) {
                Ok((msg, consumed)) => {
                    self.start += consumed;
                    if self.start > 1 << 16 {
                        self.buf.drain(..self.start);
                        self.start = 0;
                    }
                    return Ok(Some(msg));
                }
                Err(shelbi_proto::ProtoError::Incomplete { .. }) => {
                    let mut chunk = [0u8; 4096];
                    // A read error (reset, timeout) is treated like EOF: the
                    // handler drops the connection either way.
                    let n = match self.inner.read(&mut chunk) {
                        Ok(n) => n,
                        Err(_) => return Ok(None),
                    };
                    if n == 0 {
                        // EOF, whole or partial frame — a clean close.
                        return Ok(None);
                    }
                    self.buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_lock_is_shared_per_key_and_distinct_across_keys() {
        let state = ControlState::new();
        let a1 = state.issue_lock("p", "t1");
        let a2 = state.issue_lock("p", "t1");
        let b = state.issue_lock("p", "t2");
        // Same key → same mutex (so same-issue mutations serialize).
        assert!(Arc::ptr_eq(&a1, &a2));
        // Different key → different mutex (so different issues run concurrently).
        assert!(!Arc::ptr_eq(&a1, &b));
    }

    #[test]
    fn broadcast_reaches_other_subscribers_but_not_the_origin() {
        let state = ControlState::new();
        let (tx1, rx1) = test_outbox();
        let (tx2, rx2) = test_outbox();
        state.register(1, tx1);
        state.register(2, tx2);

        let note = ChangeNote {
            project: "p".into(),
            id: "t1".into(),
            verb: "move".into(),
            status: "todo".into(),
            updated_at: String::new(),
        };
        state.broadcast(1, &note);

        // Origin (conn 1) is not notified of its own change.
        assert!(rx1.try_recv().is_err());
        // The other subscriber is.
        match rx2.try_recv() {
            Ok(ServerMsg::Changed(got)) => assert_eq!(got, note),
            other => panic!("expected a Changed note, got {other:?}"),
        }

        // After unregister, a subscriber stops receiving.
        state.unregister(2);
        state.broadcast(1, &note);
        assert!(rx2.try_recv().is_err());
    }

    // --- in-process control-socket tests with a STUB executor ----------------
    //
    // These drive the real control server (ControlState + serve + run_job) over
    // a real socket, in-process, with `mutate::apply` replaced by a stub so no
    // git/`gh`/agent runs. The stub performs the status move through the real
    // filesystem store (so the expected-state gate sees the change) and records
    // whether it "merged"/"started an agent"; one stub can block on a barrier to
    // model a mutation still running when the client disconnects.

    use crate::commands::test_support::ENV_LOCK;
    use shelbi_client::ControlClient;
    use shelbi_core::Column;
    use shelbi_proto::control::{ExpectedState, MutationKind};
    use std::net::Shutdown;
    use shelbi_core::platform::ipc::UnixStream;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AOrd};
    use std::sync::Barrier;
    use std::time::{Duration, Instant};

    const T0: &str = "2026-01-01T00:00:00+00:00";

    fn wait_until(deadline: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < deadline {
            if cond() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        cond()
    }

    /// An isolated `SHELBI_HOME` with a filesystem project `p`. Holds the env
    /// lock for the whole test (the daemon job threads read `SHELBI_HOME`).
    struct Home {
        path: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new(tag: &str) -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let path = std::env::temp_dir().join(format!(
                "shb-ctl-unit-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(path.join("projects/p/tasks")).unwrap();
            std::fs::write(
                path.join("projects/p.yaml"),
                "name: p\nrepo: /tmp/p\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/p\n\
                 workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
            )
            .unwrap();
            std::env::set_var("SHELBI_HOME", &path);
            Self { path, _guard: guard }
        }

        fn write_issue(&self, id: &str, column: &str) {
            std::fs::write(
                self.path.join(format!("projects/p/tasks/{id}.md")),
                format!(
                    "---\nid: {id}\ntitle: {id}\ncolumn: {column}\npriority: 0\n\
                     created_at: {T0}\nupdated_at: {T0}\n---\nbody\n"
                ),
            )
            .unwrap();
        }

        fn column_of(&self, id: &str) -> String {
            std::fs::read_to_string(self.path.join(format!("projects/p/tasks/{id}.md")))
                .unwrap_or_default()
                .lines()
                .find_map(|l| l.strip_prefix("column:"))
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// Records what the stub executor did, so a test can assert that the loser of
    /// a race never ran (no merge / no second agent) and that a job finished.
    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<(String, String)>>,
        merges: AtomicUsize,
        agent_starts: AtomicUsize,
        started: AtomicBool,
        finished: AtomicBool,
    }

    /// A [`ControlState`] whose executor is a stub: it honors the recheck, records
    /// the call, simulates the side effect (merge / agent start) without touching
    /// git/`gh`/tmux, optionally blocks on `gate`, then performs the real status
    /// move through the filesystem store so the next request's gate sees it.
    fn stub_state(rec: Arc<Recorder>, gate: Option<Arc<Barrier>>) -> ControlState {
        ControlState::with_apply(Box::new(move |project, id, kind, _sink, recheck| {
            recheck()?;
            rec.started.store(true, AOrd::SeqCst);
            rec.calls
                .lock()
                .unwrap()
                .push((id.to_string(), kind.verb().to_string()));
            match kind {
                MutationKind::Approve => {
                    rec.merges.fetch_add(1, AOrd::SeqCst);
                }
                MutationKind::Start { .. } => {
                    rec.agent_starts.fetch_add(1, AOrd::SeqCst);
                }
                _ => {}
            }
            if let Some(b) = &gate {
                b.wait();
            }
            let target_name = match kind {
                MutationKind::Move { to, .. } => to.as_str(),
                MutationKind::Approve => "done",
                MutationKind::Reject { .. } => "todo",
                MutationKind::Start { .. } => "in-progress",
                _ => "todo",
            };
            let target = Column::from_status_id(target_name);
            let store = shelbi_state::issue_store_for(project).map_err(MutateError::backend)?;
            store
                .move_status(id, &target, "test:stub")
                .map_err(MutateError::backend)?;
            rec.finished.store(true, AOrd::SeqCst);
            Ok(ChangeNote {
                project: project.to_string(),
                id: id.to_string(),
                verb: kind.verb().to_string(),
                status: target.as_str().to_string(),
                updated_at: String::new(),
            })
        }))
    }

    /// A writer queue for a test with no socket: the receiving side yields the
    /// frames a writer thread would write.
    fn test_outbox() -> (Outbox, TestInbox) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Outbox(tx), TestInbox(rx))
    }

    struct TestInbox(Receiver<Outgoing>);

    impl TestInbox {
        fn try_recv(&self) -> Result<ServerMsg, std::sync::mpsc::TryRecvError> {
            loop {
                match self.0.try_recv()? {
                    Outgoing::Msg(msg) => return Ok(msg),
                    Outgoing::Flushed(_) => continue,
                }
            }
        }
    }

    /// A control server running on a real socket in a background thread.
    struct Served {
        sock: PathBuf,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    fn serve_bg(state: ControlState, tag: &str) -> Served {
        let sock = crate::commands::test_support::sock_dir()
            .join(format!("shb-ctlu-{}-{tag}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = bind(&sock).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let stop = stop.clone();
            thread::spawn(move || serve(listener, state, stop))
        };
        assert!(
            wait_until(crate::TEST_WAIT, || ControlClient::connect(
                &sock,
                "test"
            )
            .is_ok()),
            "control server never came up"
        );
        Served {
            sock,
            stop,
            handle: Some(handle),
        }
    }

    impl Drop for Served {
        fn drop(&mut self) {
            self.stop.store(true, AOrd::SeqCst);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
            let _ = std::fs::remove_file(&self.sock);
        }
    }

    fn req(request_id: u64, id: &str, kind: MutationKind, expected: ExpectedState) -> MutationRequest {
        MutationRequest {
            request_id,
            project: "p".into(),
            id: id.into(),
            expected: Some(expected),
            kind,
        }
    }

    fn at_review() -> ExpectedState {
        ExpectedState {
            status: "review".into(),
            updated_at: T0.into(),
        }
    }

    fn at_todo() -> ExpectedState {
        ExpectedState {
            status: "todo".into(),
            updated_at: T0.into(),
        }
    }

    fn is_stale(r: &Result<(), shelbi_client::ClientError>) -> bool {
        matches!(
            r,
            Err(shelbi_client::ClientError::Mutation(MutationError::Stale { .. }))
        )
    }

    /// Run `kind` against the server at `sock` on its own thread/connection.
    fn fire(
        sock: &std::path::Path,
        request_id: u64,
        kind: MutationKind,
        expected: ExpectedState,
    ) -> thread::JoinHandle<Result<(), shelbi_client::ClientError>> {
        let sock = sock.to_path_buf();
        thread::spawn(move || {
            let mut client = ControlClient::connect(&sock, "test").unwrap();
            client
                .mutate(&req(request_id, "t1", kind, expected), &mut |_s, _t| {})
                .map(|_| ())
        })
    }

    #[test]
    fn approve_against_reject_from_two_clients_one_wins_the_other_is_stale_with_no_merge() {
        let home = Home::new("appvrej");
        home.write_issue("t1", "review");
        let rec = Arc::new(Recorder::default());
        let served = serve_bg(stub_state(rec.clone(), None), "appvrej");

        let a = fire(&served.sock, 1, MutationKind::Approve, at_review());
        let r = fire(
            &served.sock,
            2,
            MutationKind::Reject {
                reason: "no".into(),
            },
            at_review(),
        );
        let ra = a.join().unwrap();
        let rr = r.join().unwrap();

        let oks = [&ra, &rr].iter().filter(|x| x.is_ok()).count();
        let stales = [&ra, &rr].iter().filter(|x| is_stale(x)).count();
        assert_eq!(oks, 1, "exactly one of approve/reject wins: {ra:?} {rr:?}");
        assert_eq!(stales, 1, "the loser is rejected as stale: {ra:?} {rr:?}");
        // The loser never reached the executor — so it ran no merge.
        assert_eq!(
            rec.calls.lock().unwrap().len(),
            1,
            "only the winner executed"
        );
        assert!(
            rec.merges.load(AOrd::SeqCst) <= 1,
            "the loser performed no merge"
        );
    }

    #[test]
    fn the_same_issue_started_twice_at_once_starts_exactly_one_agent() {
        let home = Home::new("dbldisp");
        home.write_issue("t1", "todo");
        let rec = Arc::new(Recorder::default());
        let served = serve_bg(stub_state(rec.clone(), None), "dbldisp");

        let start = || MutationKind::Start {
            workspace: Some("dev".into()),
            branch: None,
            reason: None,
            force: false,
            take: false,
        };
        let a = fire(&served.sock, 1, start(), at_todo());
        let b = fire(&served.sock, 2, start(), at_todo());
        let ra = a.join().unwrap();
        let rb = b.join().unwrap();

        assert_eq!(
            [&ra, &rb].iter().filter(|x| x.is_ok()).count(),
            1,
            "exactly one dispatch wins: {ra:?} {rb:?}"
        );
        assert_eq!([&ra, &rb].iter().filter(|x| is_stale(x)).count(), 1);
        assert_eq!(
            rec.agent_starts.load(AOrd::SeqCst),
            1,
            "exactly one agent is started"
        );
        // The canonical on-disk spelling of the active status.
        assert_eq!(home.column_of("t1"), "in_progress");
    }

    #[test]
    fn a_merge_crossing_mutation_finishes_after_the_client_disconnects() {
        let home = Home::new("midmerge");
        home.write_issue("t1", "review");
        let rec = Arc::new(Recorder::default());
        // The approve stub blocks at this barrier, so the "merge" is still in
        // flight when we close the client below.
        let gate = Arc::new(Barrier::new(2));
        let served = serve_bg(stub_state(rec.clone(), Some(gate.clone())), "midmerge");

        // Send approve on a raw connection, then close it WITHOUT reading the
        // reply, while the stub is blocked mid-merge.
        {
            let mut raw = UnixStream::connect(&served.sock).unwrap();
            raw.write_all(
                &control::encode(&ClientMsg::Hello {
                    protocol: CONTROL_PROTOCOL_VERSION,
                    client_version: "test".into(),
                })
                .unwrap(),
            )
            .unwrap();
            raw.write_all(
                &control::encode(&ClientMsg::Mutate(req(
                    1,
                    "t1",
                    MutationKind::Approve,
                    at_review(),
                )))
                .unwrap(),
            )
            .unwrap();
            raw.flush().unwrap();
            // Wait until the job is inside the (blocked) merge, then leave.
            assert!(
                wait_until(crate::TEST_WAIT, || rec.started.load(AOrd::SeqCst)),
                "the job never started the merge"
            );
            raw.shutdown(Shutdown::Both).unwrap();
        }

        // The client is gone; now let the merge proceed. It must finish and the
        // status must be written even though no one is listening.
        gate.wait();
        assert!(
            wait_until(crate::TEST_WAIT, || rec.finished.load(AOrd::SeqCst)),
            "the merge did not finish after the client left"
        );
        assert!(
            wait_until(crate::TEST_WAIT, || home.column_of("t1") == "done"),
            "the status was not written (got `{}`)",
            home.column_of("t1")
        );
        assert_eq!(rec.merges.load(AOrd::SeqCst), 1);
    }

    // --- project-state writes (protocol v7) ----------------------------------

    #[test]
    fn a_state_write_lands_on_disk_and_is_announced_to_the_other_subscribers() {
        use shelbi_proto::control::{StateWrite, StateWriteRequest};
        let _home = Home::new("statewr");
        let served = serve_bg(ControlState::new(), "statewr");

        let watcher = ControlClient::connect(&served.sock, CLIENT_VERSION).unwrap();
        let mut sub = watcher.subscribe().unwrap();
        // Give the daemon a moment to register the watcher.
        thread::sleep(Duration::from_millis(150));

        let mut client = ControlClient::connect(&served.sock, CLIENT_VERSION).unwrap();
        client
            .write_state(&StateWriteRequest {
                request_id: 3,
                project: "p".into(),
                write: StateWrite::SetWorkspaceFilter {
                    filter: Some("ws:dev".into()),
                },
            })
            .unwrap();
        assert_eq!(
            shelbi_state::read_state("p").unwrap().workspace_filter.as_deref(),
            Some("ws:dev")
        );
        match sub.recv() {
            Ok(Some(Notice::Changed(note))) => {
                assert_eq!(note.project, "p");
                assert_eq!(note.id, "", "a state write names no issue");
                assert_eq!(note.verb, "workspace-filter");
            }
            other => panic!("the watcher should hear of the write, got {other:?}"),
        }

        client
            .write_state(&StateWriteRequest {
                request_id: 4,
                project: "p".into(),
                write: StateWrite::AppendError {
                    message: "boom".into(),
                    source: Some("zen".into()),
                },
            })
            .unwrap();
        let errors = shelbi_state::read_errors("p").unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, "boom");
    }

    #[test]
    fn a_state_write_that_fails_says_why_and_announces_nothing() {
        use shelbi_proto::control::{StateWrite, StateWriteRequest};
        let home = Home::new("statewf");
        // A directory where state.json belongs: nothing can be written there.
        std::fs::create_dir_all(home.path.join("projects/p/state.json")).unwrap();
        let state = ControlState::new();
        let (tx, rx) = test_outbox();
        state.register(7, tx);
        let (reply_tx, reply_rx) = test_outbox();
        run_state_write(
            1,
            StateWriteRequest {
                request_id: 9,
                project: "p".into(),
                write: StateWrite::ToggleZen {
                    source: "user:palette".into(),
                },
            },
            state,
            reply_tx,
        );
        assert!(matches!(
            reply_rx.try_recv(),
            Ok(ServerMsg::Failed {
                request_id: 9,
                error: MutationError::Backend { .. }
            })
        ));
        assert!(rx.try_recv().is_err(), "a failed write announces nothing");
    }

    // --- lifecycle commands (Phase 4f) ---------------------------------------
    //
    // These drive the real control server with a RECORDING LifecycleOps so the
    // wiring (which command ran, in what order, whether the daemon was asked to
    // stop) is asserted without ending real sessions or killing the test
    // process. The quit *composition* (ordering, scoping, barrier) is tested in
    // `shelbi_orchestrator::quit`.

    use shelbi_client::Notice;

    /// Records the lifecycle operations the control handler invokes.
    #[derive(Default)]
    struct RecordingLifecycle {
        calls: Mutex<Vec<String>>,
        version: String,
    }

    impl RecordingLifecycle {
        fn new(version: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                version: version.to_string(),
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl LifecycleOps for RecordingLifecycle {
        fn quit_project(&self, project: &str, report: QuitReport) {
            self.calls.lock().unwrap().push(format!("quit_project:{project}"));
            report_test_step(report);
        }
        fn quit_shelbi(&self, report: QuitReport) {
            self.calls.lock().unwrap().push("quit_shelbi".into());
            report_test_step(report);
        }
        fn stop_daemon(&self) {
            self.calls.lock().unwrap().push("stop_daemon".into());
        }
        fn daemon_version(&self) -> String {
            self.version.clone()
        }
    }

    /// A control server with a recording lifecycle and the production mutation
    /// executor (never reached by these tests).
    fn serve_lifecycle(life: Arc<RecordingLifecycle>, tag: &str) -> Served {
        let state = ControlState::with_apply_and_lifecycle(
            Box::new(|project, id, kind, sink, recheck| mutate::apply(project, id, kind, sink, recheck)),
            life,
        );
        serve_bg(state, tag)
    }

    #[test]
    fn quit_project_command_runs_quit_project_and_acks() {
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life.clone(), "qp-cmd");
        let mut client = ControlClient::connect(&served.sock, "v1").unwrap();
        client.quit_project("alpha").unwrap();
        assert!(
            wait_until(crate::TEST_WAIT, || life.calls()
                == vec!["quit_project:alpha".to_string()]),
            "quit_project was invoked for the right project: {:?}",
            life.calls()
        );
    }

    #[test]
    fn quit_shelbi_command_acks_then_stops_the_daemon() {
        // AC4: quit shelbi ends everything and stops the daemon. The handler
        // must ack BEFORE stopping (so the reply isn't lost), so the recorded
        // order is quit_shelbi → stop_daemon and the client's call returns Ok.
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life.clone(), "qs-cmd");
        let mut client = ControlClient::connect(&served.sock, "v1").unwrap();
        client.quit_shelbi().unwrap();
        assert!(
            wait_until(crate::TEST_WAIT, || life.calls()
                == vec!["quit_shelbi".to_string(), "stop_daemon".to_string()]),
            "quit_shelbi then stop_daemon, in that order: {:?}",
            life.calls()
        );
    }

    /// What the recording lifecycle reports for every quit: one step, started
    /// and finished.
    fn report_test_step(report: QuitReport) {
        use shelbi_proto::control::{Step, StepState};
        let step = |state| Step {
            id: "handoff".into(),
            label: "asked orchestrator for handoff".into(),
            state,
        };
        report(step(StepState::Started));
        report(step(StepState::Done {
            elapsed_ms: 1100,
            note: None,
        }));
    }

    #[test]
    fn a_quit_streams_its_steps_to_a_client_of_the_same_version() {
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life, "qp-progress");
        let mut client = ControlClient::connect(&served.sock, "v1").unwrap();
        let mut seen = Vec::new();
        client
            .quit_project_with_progress("alpha", &mut |step| seen.push(step.state.clone()))
            .unwrap();
        assert_eq!(
            seen,
            vec![
                shelbi_proto::control::StepState::Started,
                shelbi_proto::control::StepState::Done {
                    elapsed_ms: 1100,
                    note: None
                },
            ],
            "both of the step's reports arrive before the ack",
        );

        let mut client = ControlClient::connect(&served.sock, "v1").unwrap();
        let mut steps = 0;
        client.quit_shelbi_with_progress(&mut |_| steps += 1).unwrap();
        assert_eq!(steps, 2, "Quit Shelbi reports its steps too");
    }

    #[test]
    fn a_quit_sends_no_steps_to_a_client_of_another_version() {
        // A client of another build may not know the Progress message at all;
        // it gets the ack alone, exactly as before steps existed.
        let life = RecordingLifecycle::new("daemon-NEW");
        let served = serve_lifecycle(life.clone(), "qp-progress-old");
        let mut client = ControlClient::connect(&served.sock, "client-OLD").unwrap();
        let mut steps = 0;
        client
            .quit_project_with_progress("alpha", &mut |_| steps += 1)
            .unwrap();
        assert_eq!(steps, 0);
        assert_eq!(life.calls(), vec!["quit_project:alpha".to_string()]);
    }

    #[test]
    fn reload_broadcasts_reexec_to_a_subscriber() {
        // AC5: `shelbi reload` signals attached clients to re-exec. A subscribed
        // client receives a Reexec push when another client sends reload.
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life, "reload");

        // Subscriber A.
        let a = ControlClient::connect(&served.sock, "v1").unwrap();
        let mut sub = a.subscribe().unwrap();
        // Give the daemon a moment to register A before B triggers the reload.
        thread::sleep(Duration::from_millis(150));

        // Client B triggers the reload.
        let mut b = ControlClient::connect(&served.sock, "v1").unwrap();
        b.reload_clients().unwrap();

        match sub.recv() {
            Ok(Some(Notice::Reexec { reason })) => {
                assert!(reason.contains("reload"), "reason names the reload: {reason}")
            }
            other => panic!("subscriber A should receive a Reexec push, got {other:?}"),
        }
    }

    #[test]
    fn an_out_of_date_subscriber_is_told_to_reexec_immediately() {
        // AC6/AC7: a client whose version differs from the daemon's is out of
        // date. On subscribe the daemon pushes Reexec straight away so the
        // client re-execs / relaunches and sends no mutations.
        let life = RecordingLifecycle::new("daemon-NEW");
        let served = serve_lifecycle(life, "stale-sub");
        let a = ControlClient::connect(&served.sock, "client-OLD").unwrap();
        assert!(a.is_out_of_date("client-OLD"), "daemon reports a newer version");
        let mut sub = a.subscribe().unwrap();
        match sub.recv() {
            Ok(Some(Notice::Reexec { reason })) => {
                assert!(reason.contains("out of date"), "reason: {reason}")
            }
            other => panic!("an out-of-date subscriber must be told to re-exec, got {other:?}"),
        }
    }

    fn remote_info(id: &str) -> shelbi_proto::control::ClientInfo {
        shelbi_proto::control::ClientInfo {
            client_id: id.into(),
            kind: shelbi_proto::control::ClientKind::Remote,
            host: "laptop".into(),
            pid: Some(7),
            project: Some("p".into()),
        }
    }

    #[test]
    fn a_remote_subscriber_on_another_version_is_not_told_to_reexec() {
        // A remote window's link subscribes as `ClientKind::Remote`. Its
        // version difference never earns a Reexec: the first push it sees is
        // the next real one (here a reload), not an "out of date".
        let life = RecordingLifecycle::new("daemon-NEW");
        let served = serve_lifecycle(life, "remote-sub");
        let a = ControlClient::connect(&served.sock, "client-OLD").unwrap();
        let mut sub = a.subscribe_as(remote_info("far")).unwrap();
        thread::sleep(Duration::from_millis(150));
        let mut b = ControlClient::connect(&served.sock, "daemon-NEW").unwrap();
        b.reload_clients().unwrap();
        match sub.recv() {
            Ok(Some(Notice::Reexec { reason })) => assert!(
                reason.contains("reload") && !reason.contains("out of date"),
                "a remote subscriber only hears the reload: {reason}"
            ),
            other => panic!("expected the reload push, got {other:?}"),
        }
    }

    #[test]
    fn a_deliberate_reload_still_reaches_a_remote_subscriber() {
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life, "remote-reload");
        let a = ControlClient::connect(&served.sock, "v1").unwrap();
        let mut sub = a.subscribe_as(remote_info("far")).unwrap();
        thread::sleep(Duration::from_millis(150));
        let mut b = ControlClient::connect(&served.sock, "v1").unwrap();
        b.reload_clients().unwrap();
        match sub.recv() {
            Ok(Some(Notice::Reexec { reason })) => assert!(reason.contains("reload"), "{reason}"),
            other => panic!("a remote subscriber still hears a reload, got {other:?}"),
        }
    }

    // --- attached-client registry + detach (v4) ------------------------------

    use shelbi_proto::control::{ClientInfo, DetachSelector};

    fn info(id: &str) -> ClientInfo {
        ClientInfo {
            client_id: id.into(),
            kind: ClientKind::Tui,
            host: "studio".into(),
            pid: Some(42),
            project: Some("p".into()),
        }
    }

    #[test]
    fn client_registry_lists_and_detaches_by_selector() {
        // The registry lists attached clients and the three selectors target the
        // right ones: All (everyone), AllExcept (everyone but the named id — the
        // "detach other clients" case), and One (just that id).
        let state = ControlState::new();
        let (tx1, rx1) = test_outbox();
        let (tx2, rx2) = test_outbox();
        state.register_client(1, info("aaa"), tx1);
        state.register_client(2, info("bbb"), tx2);

        let listed = state.list_clients();
        let ids: Vec<String> = listed.iter().map(|c| c.client_id.clone()).collect();
        assert_eq!(listed.len(), 2);
        assert!(ids.contains(&"aaa".to_string()) && ids.contains(&"bbb".to_string()));

        // AllExcept aaa → only bbb is told to detach.
        let n = state.detach_clients(
            &DetachSelector::AllExcept {
                client_id: "aaa".into(),
            },
            "bye",
        );
        assert_eq!(n, 1);
        assert!(rx1.try_recv().is_err(), "the excepted client gets no push");
        match rx2.try_recv() {
            Ok(ServerMsg::Detach { reason }) => assert_eq!(reason, "bye"),
            other => panic!("bbb should receive a Detach push, got {other:?}"),
        }

        // One aaa → just aaa.
        let n = state.detach_clients(&DetachSelector::One { client_id: "aaa".into() }, "x");
        assert_eq!(n, 1);
        assert!(matches!(rx1.try_recv(), Ok(ServerMsg::Detach { .. })));

        // All → both remaining registered clients.
        let n = state.detach_clients(&DetachSelector::All, "all");
        assert_eq!(n, 2);

        // One with an unknown id detaches nobody.
        let n = state.detach_clients(&DetachSelector::One { client_id: "zzz".into() }, "x");
        assert_eq!(n, 0);

        // Unregister drops the entry from the registry (and the subscriber set).
        state.unregister(1);
        let listed = state.list_clients();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].client_id, "bbb");
    }

    #[test]
    fn an_info_less_subscriber_is_not_a_listable_client() {
        // A plain Subscribe (an internal watcher) still gets pushes but must not
        // appear in the attached-clients registry.
        let state = ControlState::new();
        let (tx, _rx) = test_outbox();
        state.register(9, tx);
        assert!(state.list_clients().is_empty());
    }

    #[test]
    fn a_subscribed_client_that_dies_without_goodbye_is_reaped() {
        // A client registers by subscribing with its info; when it dies WITHOUT a
        // goodbye (socket closed) the daemon's read loop hits EOF and reaps it, so
        // the registry does not leak dead clients.
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life, "reap");

        let a = ControlClient::connect(&served.sock, "v1").unwrap();
        let sub = a.subscribe_as(info("ghost")).unwrap();

        // A separate lister connection observes the registry.
        let count = || {
            let mut c = ControlClient::connect(&served.sock, "v1").unwrap();
            c.list_clients().unwrap().len()
        };
        assert!(
            wait_until(crate::TEST_WAIT, || count() == 1),
            "the subscribed client registers"
        );

        // It dies without a goodbye: dropping the subscription closes the socket.
        drop(sub);

        assert!(
            wait_until(crate::TEST_WAIT, || count() == 0),
            "the dead client is reaped from the registry"
        );
    }

    #[test]
    fn detach_push_reaches_a_subscribed_client_over_the_socket() {
        // End to end over a real socket: one client subscribes with its info,
        // another sends DetachClients(All); the subscriber receives a Detach push
        // and the requester gets the count back.
        let life = RecordingLifecycle::new("v1");
        let served = serve_lifecycle(life, "detach-push");

        let a = ControlClient::connect(&served.sock, "v1").unwrap();
        let mut sub = a.subscribe_as(info("one")).unwrap();
        // Let the daemon register A before B detaches.
        assert!(
            wait_until(crate::TEST_WAIT, || {
                let mut c = ControlClient::connect(&served.sock, "v1").unwrap();
                !c.list_clients().unwrap().is_empty()
            }),
            "A registered"
        );

        let mut b = ControlClient::connect(&served.sock, "v1").unwrap();
        let n = b
            .detach_clients(DetachSelector::All, "Detached by 'shelbi detach' from studio.")
            .unwrap();
        assert_eq!(n, 1, "one client was detached");

        match sub.recv() {
            Ok(Some(Notice::Detach { reason })) => {
                assert!(reason.contains("shelbi detach"), "reason: {reason}")
            }
            other => panic!("the subscriber should receive a Detach push, got {other:?}"),
        }
    }

    // --- settings writes (protocol v8) ----------------------------------------

    #[test]
    fn a_config_save_is_written_and_one_planned_against_a_changed_file_is_refused() {
        use shelbi_proto::control::{MutationError, SaveConfigRequest};
        use shelbi_state::config_write::{content_hash, Check, Contents, Op, Plan, Surface};
        let home = Home::new("savecfg");
        let workflows = home.path.join("projects/p/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        let statuses = workflows.join("statuses.yaml");
        let before = "# Ours.\nstatuses:\n- id: todo\n  name: Todo\n  category: ready\n- id: done\n  name: Done\n  category: done\n";
        std::fs::write(&statuses, before).unwrap();
        let after = before.replace("name: Todo", "name: Up next");
        let plan = Plan {
            surface: Surface::Workflows,
            checks: vec![Check::File {
                path: statuses.clone(),
                hash: Some(content_hash(before.as_bytes())),
            }],
            ops: vec![Op::Write {
                path: statuses.clone(),
                contents: Contents::Text(after.clone()),
            }],
        };
        let served = serve_bg(ControlState::new(), "savecfg");
        let save = |request_id| {
            let mut client = ControlClient::connect(&served.sock, CLIENT_VERSION).unwrap();
            client.save_config(&SaveConfigRequest {
                request_id,
                project: "p".into(),
                surface: "workflows".into(),
                plan: serde_json::to_value(&plan).unwrap(),
            })
        };
        save(1).expect("written");
        assert_eq!(std::fs::read_to_string(&statuses).unwrap(), after);
        match save(2) {
            Err(shelbi_client::ClientError::Mutation(MutationError::ConfigChanged { paths })) => {
                assert_eq!(paths, [statuses.display().to_string()]);
            }
            other => panic!("expected ConfigChanged, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&statuses).unwrap(), after, "nothing written");
    }

    #[test]
    fn an_app_request_is_answered_with_the_far_reply() {
        use shelbi_app::far::{FarFile, Reply, Request};
        let seen: Arc<Mutex<Vec<(String, Request)>>> = Arc::default();
        let far: Arc<FarFn> = {
            let seen = seen.clone();
            Arc::new(move |project: &str, request: Request| {
                seen.lock().unwrap().push((project.to_string(), request));
                Reply::Editor(Ok("p/edit/k1".into()))
            })
        };
        let served = serve_bg(ControlState::new().with_far(far), "appreq");
        let mut client = ControlClient::connect(&served.sock, CLIENT_VERSION).unwrap();
        let request = Request::OpenEditor {
            key: "k1".into(),
            file: FarFile::path("/srv/p/notes.md"),
        };
        let body = client
            .app_request(&AppRequest {
                request_id: 3,
                project: "p".into(),
                body: serde_json::to_value(&request).unwrap(),
            })
            .unwrap();
        assert_eq!(serde_json::from_value::<Reply>(body).unwrap(), Reply::Editor(Ok("p/edit/k1".into())));
        assert_eq!(seen.lock().unwrap().clone(), [("p".to_string(), request)]);
    }

    /// A newer window asks for something this daemon has no name for, or saves
    /// a setting it has no field for: each is answered, nothing runs, and the
    /// connection goes on.
    #[test]
    fn a_newer_window_s_request_is_refused_with_the_reason_and_the_next_one_answered() {
        use shelbi_app::far::{Reply, Request};
        use shelbi_proto::control::MutationError;
        let seen: Arc<Mutex<Vec<Request>>> = Arc::default();
        let far: Arc<FarFn> = {
            let seen = seen.clone();
            Arc::new(move |_: &str, request: Request| {
                seen.lock().unwrap().push(request);
                Reply::Editor(Ok("p/edit/k1".into()))
            })
        };
        let served = serve_bg(ControlState::new().with_far(far), "newerwin");
        let mut client = ControlClient::connect(&served.sock, CLIENT_VERSION).unwrap();
        let mut ask = |body: serde_json::Value| {
            client.app_request(&AppRequest { request_id: 1, project: "p".into(), body })
        };
        let why = |answer: Result<serde_json::Value, shelbi_client::ClientError>| match answer {
            Err(shelbi_client::ClientError::Mutation(MutationError::Backend { message })) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };

        let odd = serde_json::json!({ "hologram": { "size": 3 } });
        assert!(why(ask(odd)).starts_with(control::UNKNOWN_REQUEST));

        let save = Request::RemoveWorkspace(shelbi_core::pool::RemoveWorkspace {
            name: "alpha".into(),
            expected: None,
            force: false,
        });
        let mut body = serde_json::to_value(&save).unwrap();
        body["remove_workspace"]["archive"] = true.into();
        let refused = why(ask(body));
        assert!(refused.contains("archive") && refused.contains("nothing was saved"), "{refused}");
        assert!(seen.lock().unwrap().is_empty(), "nothing ran");

        ask(serde_json::to_value(&save).unwrap()).expect("the same connection still works");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    // --- the shutdown drain ---------------------------------------------------

    /// A mutation that runs until the test lets it go, reporting when it began
    /// and finished. Everything the drain cares about, with no real git.
    struct SlowJob {
        began: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
        release: Arc<AtomicBool>,
    }

    impl SlowJob {
        fn new() -> Self {
            Self {
                began: Arc::default(),
                finished: Arc::default(),
                calls: Arc::default(),
                release: Arc::default(),
            }
        }

        fn apply(&self) -> Box<ApplyFn> {
            let (began, finished, calls, release) = (
                self.began.clone(),
                self.finished.clone(),
                self.calls.clone(),
                self.release.clone(),
            );
            Box::new(move |project, id, kind, _sink, _recheck| {
                calls.fetch_add(1, AOrd::SeqCst);
                began.store(true, AOrd::SeqCst);
                while !release.load(AOrd::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
                finished.store(true, AOrd::SeqCst);
                Ok(ChangeNote {
                    project: project.to_string(),
                    id: id.to_string(),
                    verb: kind.verb().to_string(),
                    status: "todo".to_string(),
                    updated_at: String::new(),
                })
            })
        }

        fn wait_began(&self) {
            assert!(
                wait_until(crate::TEST_WAIT, || self.began.load(AOrd::SeqCst)),
                "the job never started"
            );
        }
    }

    /// A served state whose jobs answer to `stop`, standing in for the daemon's
    /// stop flag.
    fn serve_draining(job: &SlowJob, tag: &str) -> (Served, Arc<ControlJobs>, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let jobs = ControlJobs::new(stop.clone());
        let state = ControlState::build(job.apply(), Arc::new(InertLifecycle), jobs.clone());
        (serve_bg(state, tag), jobs, stop)
    }

    fn unassign(request_id: u64) -> MutationRequest {
        MutationRequest {
            request_id,
            project: "p".into(),
            id: "t1".into(),
            expected: None,
            kind: MutationKind::Unassign,
        }
    }

    fn is_shutting_down<T>(r: &Result<T, shelbi_client::ClientError>) -> bool {
        matches!(
            r,
            Err(shelbi_client::ClientError::Mutation(MutationError::ShuttingDown))
        )
    }

    #[test]
    fn a_running_job_holds_the_drain_until_it_finishes_and_its_client_is_told() {
        let job = SlowJob::new();
        let (served, jobs, stop) = serve_draining(&job, "dr-hold");
        let sock = served.sock.clone();
        let client = thread::spawn(move || {
            ControlClient::connect(&sock, "test")
                .unwrap()
                .mutate(&unassign(1), &mut |_, _| {})
                .map(|_| ())
        });
        job.wait_began();
        assert_eq!(jobs.running(), vec!["unassign:p/t1".to_string()]);

        stop.store(true, AOrd::SeqCst);
        thread::sleep(Duration::from_millis(50));
        assert!(!jobs.is_idle(), "the shutdown must wait for a running job");

        job.release.store(true, AOrd::SeqCst);
        assert!(wait_until(crate::TEST_WAIT, || jobs.is_idle()), "the job never drained");
        assert!(job.finished.load(AOrd::SeqCst));
        // Idle means the reply is written, not merely queued: this is the moment
        // the process would exit, and the client still gets its answer.
        client.join().unwrap().expect("the client hears the job's result");
    }

    #[test]
    fn new_work_during_a_drain_is_refused_and_does_not_run() {
        let job = SlowJob::new();
        let (served, jobs, stop) = serve_draining(&job, "dr-refuse");
        // A client connected before the shutdown, like an open TUI or desktop app.
        let mut before = ControlClient::connect(&served.sock, "test").unwrap();
        let _in_flight = {
            let sock = served.sock.clone();
            thread::spawn(move || {
                let _ = ControlClient::connect(&sock, "test")
                    .unwrap()
                    .mutate(&unassign(1), &mut |_, _| {});
            })
        };
        job.wait_began();
        stop.store(true, AOrd::SeqCst);

        // The listener is still up, so a client connecting now hears why.
        let mut during = ControlClient::connect(&served.sock, "test").unwrap();
        assert!(is_shutting_down(&before.mutate(&unassign(2), &mut |_, _| {})));
        assert!(is_shutting_down(&during.mutate(&unassign(3), &mut |_, _| {})));
        assert!(is_shutting_down(&during.write_state(&StateWriteRequest {
            request_id: 4,
            project: "p".into(),
            write: shelbi_proto::control::StateWrite::ToggleZen { source: "user:palette".into() },
        })));
        assert!(is_shutting_down(&during.save_config(&SaveConfigRequest {
            request_id: 5,
            project: "p".into(),
            surface: "workflows".into(),
            plan: serde_json::Value::Null,
        })));
        assert!(is_shutting_down(&during.app_request(&AppRequest {
            request_id: 6,
            project: "p".into(),
            body: serde_json::Value::Null,
        })));
        assert!(is_shutting_down(&during.review_session(
            &ReviewSessionRequest {
                request_id: 7,
                project: "p".into(),
                task: "t1".into(),
                op: ReviewSessionOp::Close,
            },
            &mut |_, _| {},
        )));
        assert!(is_shutting_down(&during.workspace_session(
            &WorkspaceSessionRequest {
                request_id: 8,
                project: "p".into(),
                workspace: "dev".into(),
                op: WorkspaceSessionOp::Close,
            },
            &mut |_, _| {},
        )));
        assert_eq!(job.calls.load(AOrd::SeqCst), 1, "only the job from before the shutdown ran");

        job.release.store(true, AOrd::SeqCst);
        assert!(wait_until(crate::TEST_WAIT, || jobs.is_idle()));
    }

    #[test]
    fn a_job_whose_client_left_still_holds_the_drain_then_releases_it() {
        let job = SlowJob::new();
        let (served, jobs, stop) = serve_draining(&job, "dr-left");
        let sock = served.sock.clone();
        {
            // A raw hello + mutate, then gone: the client never reads a reply.
            let mut raw = UnixStream::connect(&sock).unwrap();
            let hello = ClientMsg::Hello {
                protocol: CONTROL_PROTOCOL_VERSION,
                client_version: "test".into(),
            };
            raw.write_all(&control::encode(&hello).unwrap()).unwrap();
            raw.write_all(&control::encode(&ClientMsg::Mutate(unassign(1))).unwrap()).unwrap();
            job.wait_began();
        }
        stop.store(true, AOrd::SeqCst);
        thread::sleep(Duration::from_millis(50));
        assert!(!jobs.is_idle(), "the client leaving doesn't end the job");
        job.release.store(true, AOrd::SeqCst);
        assert!(wait_until(crate::TEST_WAIT, || jobs.is_idle()));
        assert!(job.finished.load(AOrd::SeqCst));
    }

    #[test]
    fn a_panicking_job_releases_the_drain() {
        let stop = Arc::new(AtomicBool::new(false));
        let jobs = ControlJobs::new(stop);
        let apply: Box<ApplyFn> = Box::new(|_, _, _, _, _| panic!("a job bug"));
        let state = ControlState::build(apply, Arc::new(InertLifecycle), jobs.clone());
        let served = serve_bg(state, "dr-panic");
        let mut raw = UnixStream::connect(&served.sock).unwrap();
        let hello = ClientMsg::Hello {
            protocol: CONTROL_PROTOCOL_VERSION,
            client_version: "test".into(),
        };
        raw.write_all(&control::encode(&hello).unwrap()).unwrap();
        raw.write_all(&control::encode(&ClientMsg::Mutate(unassign(1))).unwrap()).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(wait_until(crate::TEST_WAIT, || jobs.is_idle()));
    }

    #[test]
    fn a_quit_during_a_drain_still_runs_and_is_waited_for() {
        let stop = Arc::new(AtomicBool::new(true));
        let jobs = ControlJobs::new(stop);
        let life = RecordingLifecycle::new("v1");
        let job = SlowJob::new();
        let state = ControlState::build(job.apply(), life.clone(), jobs.clone());
        let served = serve_bg(state, "dr-quit");
        let mut client = ControlClient::connect(&served.sock, "v1").unwrap();
        client.quit_project("p").expect("a quit isn't refused");
        assert!(life.calls().iter().any(|c| c.contains("quit_project")), "{:?}", life.calls());
        assert!(wait_until(crate::TEST_WAIT, || jobs.is_idle()));
    }

    #[test]
    fn a_job_admitted_before_the_flag_flips_is_seen_by_the_drain() {
        let stop = Arc::new(AtomicBool::new(false));
        let jobs = ControlJobs::new(stop.clone());
        let held = jobs.admit("a".into()).ok().expect("no shutdown yet");
        stop.store(true, AOrd::SeqCst);
        assert!(!jobs.is_idle());
        assert!(jobs.admit("b".into()).is_err(), "a shutdown refuses new work");
        drop(held);
        assert!(jobs.is_idle(), "a refusal's guard is gone once dropped too");
    }
}
