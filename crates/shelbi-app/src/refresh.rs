//! Background refresh.
//!
//! State reads (the board, the error log, workspace statuses) can block —
//! they touch disk, and for a remote board they can touch the network. In
//! a single-process UI a blocking read on the UI thread freezes every
//! terminal view, so the reads run on a worker thread that publishes
//! immutable [`Snapshot`]s back over a channel.
//!
//! The worker uses only `std::thread` and `std::sync::mpsc` — no tokio — so
//! a gpui desktop client can consume it exactly like the ratatui TUI. The
//! reader is injected as a closure, which keeps this module free of any
//! `shelbi-state` IO (the host supplies the real reader; tests supply a
//! canned one).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::SystemTime;

use crate::activity::Feed;
use crate::view::{ErrorLogModel, IssuesModel, MachinesModel, SidebarModel};

/// One immutable published view of the world. A refresh produces exactly
/// one of these. Fields are `Option` so a reader that can't currently
/// produce a surface (e.g. a cold board) can still publish the ones it has.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// A monotonically increasing counter the worker stamps on each
    /// snapshot, so a consumer can tell a newer snapshot from an older one
    /// and drop stale ones.
    pub generation: u64,
    /// When the worker finished the read.
    pub taken_at: Option<SystemTime>,
    pub sidebar: Option<SidebarModel>,
    pub issues: Option<IssuesModel>,
    pub activity: Option<Feed>,
    pub machines: Option<MachinesModel>,
    pub errors: Option<ErrorLogModel>,
}

/// A handle to a running refresh worker. Dropping it stops the worker and
/// joins its thread.
pub struct RefreshHandle {
    /// Taken (dropped) on stop so the worker's `recv` ends and the thread
    /// exits.
    request_tx: Option<Sender<()>>,
    snapshot_rx: Receiver<Snapshot>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    reads: ReadCount,
}

/// How far a worker's reads have gone: how many it has begun (the worker
/// counts one just before it calls the reader) and how many results the
/// consumer has taken. Reads run one at a time and publish in order, so the
/// result taken as number `n + 1` is the read begun as number `n + 1`: a host
/// that notes [`ReadCount::started`] at some moment knows a later result was
/// read after it once [`ReadCount::taken`] passes that note. The desktop's
/// feed and the TUI use it to wait for a read made after the daemon came back
/// (`crate::daemon_link`).
#[derive(Debug, Clone, Default)]
pub struct ReadCount {
    started: Arc<AtomicU64>,
    taken: Arc<AtomicU64>,
}

impl ReadCount {
    /// Reads the worker has begun.
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::Acquire)
    }

    /// Results the consumer has taken.
    pub fn taken(&self) -> u64 {
        self.taken.load(Ordering::Acquire)
    }

    pub(crate) fn begin(&self) {
        self.started.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn take<T>(&self, result: Option<T>) -> Option<T> {
        if result.is_some() {
            self.taken.fetch_add(1, Ordering::AcqRel);
        }
        result
    }
}

/// Spawn a refresh worker driven by `reader`. The worker blocks until
/// [`RefreshHandle::request`] asks for a refresh, then calls `reader(gen)`
/// off the caller's thread and publishes the returned [`Snapshot`].
///
/// `reader` is handed the generation number to stamp onto the snapshot it
/// builds (so the worker never overwrites the field the reader set). The
/// host's reader calls the `shelbi-state` board/error/activity readers and
/// runs the [`view`](crate::view) builders over their output.
pub fn spawn_refresher<F>(reader: F) -> RefreshHandle
where
    F: Fn(u64) -> Snapshot + Send + 'static,
{
    let (request_tx, request_rx) = mpsc::channel::<()>();
    let (snapshot_tx, snapshot_rx) = mpsc::channel::<Snapshot>();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let reads = ReadCount::default();
    let worker_reads = reads.clone();

    let join = std::thread::Builder::new()
        .name("shelbi-app-refresh".to_string())
        .spawn(move || {
            let mut generation: u64 = 0;
            // One refresh per request. `recv` ends (Err) when every sender
            // is dropped, which is how `stop` / `Drop` wind the thread down.
            while request_rx.recv().is_ok() {
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                // Coalesce: if several requests piled up while a read was in
                // flight, drain them and do a single refresh.
                while request_rx.try_recv().is_ok() {}

                worker_reads.begin();
                let snapshot = reader(generation);
                generation = generation.wrapping_add(1);
                // A closed receiver (consumer went away) just ends the loop.
                if snapshot_tx.send(snapshot).is_err() {
                    break;
                }
            }
        })
        .expect("spawn refresh worker thread");

    RefreshHandle {
        request_tx: Some(request_tx),
        snapshot_rx,
        stop,
        join: Some(join),
        reads,
    }
}

impl RefreshHandle {
    /// Ask for a refresh. Returns immediately — the read happens on the
    /// worker thread. Multiple requests before a read completes coalesce
    /// into a single refresh. Returns `false` if the worker has stopped.
    pub fn request(&self) -> bool {
        match &self.request_tx {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// The most recent snapshot available without blocking, draining any
    /// older queued snapshots so the caller always gets the freshest one.
    /// `None` when no new snapshot has arrived since the last call.
    pub fn latest(&self) -> Option<Snapshot> {
        let mut newest = None;
        while let Some(s) = self.reads.take(self.snapshot_rx.try_recv().ok()) {
            newest = Some(s);
        }
        newest
    }

    /// How far its reads have gone ([`ReadCount`]).
    pub fn reads(&self) -> &ReadCount {
        &self.reads
    }

    /// Block up to `timeout` for the next snapshot. Used by tests and by a
    /// consumer that wants to wait rather than poll.
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<Snapshot> {
        self.reads.take(self.snapshot_rx.recv_timeout(timeout).ok())
    }

    /// Stop the worker without waiting for it: a read in flight finishes on
    /// the worker's own thread and its result is dropped. For a host tearing
    /// a view down on its UI thread (the desktop's project switch), where a
    /// join could wait on a slow read. Idempotent; a later [`Self::stop`] (or
    /// the drop) has nothing left to join.
    pub fn stop_without_waiting(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(tx) = self.request_tx.take() {
            let _ = tx.send(());
        }
        drop(self.join.take());
    }

    /// Stop the worker and join its thread. Idempotent; also runs on drop.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Drop the request sender so the worker's blocking `recv` ends, then
        // wake it in case it is parked on `recv` right now.
        let tx = self.request_tx.take();
        if let Some(tx) = &tx {
            let _ = tx.send(());
        }
        drop(tx);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for RefreshHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A refresh worker generic over the payload `T` it publishes: the same
/// request / coalesce / publish loop as [`spawn_refresher`], for a host whose
/// reads don't fit [`Snapshot`] (the TUI shell's board / activity / closed-page
/// refreshers, the desktop board's open and closed reads). Dropping it stops
/// the worker and joins its thread.
pub struct Refresher<T> {
    request_tx: Option<Sender<()>>,
    snapshot_rx: Receiver<T>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    /// Set for an [`inline_worker`]: the reader runs on the caller's thread.
    inline: Option<Inline<T>>,
    reads: ReadCount,
}

/// An [`inline_worker`]'s reader, the sender its results go back through,
/// and the next generation to hand it.
struct Inline<T> {
    reader: Box<dyn Fn(u64) -> T + Send>,
    result_tx: Sender<T>,
    generation: AtomicU64,
}

/// Spawn a [`Refresher`] driven by `reader`. The worker blocks until
/// [`Refresher::request`] asks for a refresh, then calls `reader(gen)` off the
/// caller's thread and publishes the result. Requests that pile up while a
/// read is in flight coalesce into one read.
pub fn spawn_worker<T, F>(reader: F) -> Refresher<T>
where
    T: Send + 'static,
    F: Fn(u64) -> T + Send + 'static,
{
    let (request_tx, request_rx) = mpsc::channel::<()>();
    let (snapshot_tx, snapshot_rx) = mpsc::channel::<T>();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let reads = ReadCount::default();
    let worker_reads = reads.clone();

    let join = std::thread::Builder::new()
        .name("shelbi-app-refresh".to_string())
        .spawn(move || {
            let mut generation: u64 = 0;
            while request_rx.recv().is_ok() {
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                while request_rx.try_recv().is_ok() {}
                worker_reads.begin();
                let snapshot = reader(generation);
                generation = generation.wrapping_add(1);
                if snapshot_tx.send(snapshot).is_err() {
                    break;
                }
            }
        })
        .expect("spawn refresh worker thread");

    Refresher {
        request_tx: Some(request_tx),
        snapshot_rx,
        stop,
        join: Some(join),
        inline: None,
        reads,
    }
}

/// A [`Refresher`] with no worker thread: [`Refresher::request`] calls
/// `reader(gen)` on the caller's thread before it returns, and the next
/// [`Refresher::latest`] hands the result back. For tests that drive a view's
/// refresh loop deterministically (no thread to wait on, no wall-clock
/// budget): one request then one `latest` always sees the read. Never for a
/// UI thread in production, where a slow read would freeze it.
pub fn inline_worker<T, F>(reader: F) -> Refresher<T>
where
    T: Send + 'static,
    F: Fn(u64) -> T + Send + 'static,
{
    let (result_tx, snapshot_rx) = mpsc::channel::<T>();
    Refresher {
        request_tx: None,
        snapshot_rx,
        stop: Arc::new(AtomicBool::new(false)),
        join: None,
        inline: Some(Inline {
            reader: Box::new(reader),
            result_tx,
            generation: AtomicU64::new(0),
        }),
        reads: ReadCount::default(),
    }
}

impl<T> Refresher<T> {
    /// Ask for a refresh. Returns immediately; the read happens on the worker
    /// (an [`inline_worker`] reads before returning). Returns `false` if the
    /// worker has stopped.
    pub fn request(&self) -> bool {
        if let Some(inline) = &self.inline {
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            let generation = inline.generation.fetch_add(1, Ordering::Relaxed);
            self.reads.begin();
            return inline.result_tx.send((inline.reader)(generation)).is_ok();
        }
        match &self.request_tx {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// The most recent result available without blocking, draining older
    /// queued ones. `None` when nothing new has arrived since the last call.
    pub fn latest(&self) -> Option<T> {
        let mut newest = None;
        while let Some(s) = self.reads.take(self.snapshot_rx.try_recv().ok()) {
            newest = Some(s);
        }
        newest
    }

    /// Block up to `timeout` for the next result.
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<T> {
        self.reads.take(self.snapshot_rx.recv_timeout(timeout).ok())
    }

    /// How far its reads have gone ([`ReadCount`]).
    pub fn reads(&self) -> &ReadCount {
        &self.reads
    }

    /// Stop the worker without waiting for it: a read in flight finishes on
    /// the worker's own thread and its result is dropped. For a host tearing
    /// a view down on its UI thread (the desktop's project switch), where a
    /// join could wait on a slow read. Idempotent; a later [`Self::stop`] (or
    /// the drop) has nothing left to join.
    pub fn stop_without_waiting(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(tx) = self.request_tx.take() {
            let _ = tx.send(());
        }
        drop(self.join.take());
    }

    /// Stop the worker and join its thread. Idempotent; also runs on drop.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let tx = self.request_tx.take();
        if let Some(tx) = &tx {
            let _ = tx.send(());
        }
        drop(tx);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl<T> Drop for Refresher<T> {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    fn canned(generation: u64) -> Snapshot {
        Snapshot {
            generation,
            taken_at: Some(SystemTime::now()),
            sidebar: Some(SidebarModel {
                project_label: "Alpha".into(),
                nav: vec![],
                workspaces: vec![],
                reviews: vec![],
                config_error: None,
                board_loading: false,
                board_failed: false,
                collapsed_machines: Default::default(),
                board_banner: None,
                daemon_version_line: None,
                daemon_version_mismatch: false,
                status_line: String::new(),
                zen_mode: shelbi_state::ZenModeState::Off,
                unread_errors: 0,
                session_lost: None,
                orchestrator_status: None,
                active_jobs: 0,
                running_jobs: Vec::new(),
                running_sims: Vec::new(),
                review_bumps: Vec::new(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn publishes_a_snapshot_on_request() {
        let handle = spawn_refresher(canned);
        assert!(handle.request());
        let snap = handle
            .recv_timeout(crate::TEST_WAIT)
            .expect("a snapshot should arrive");
        assert_eq!(snap.sidebar.unwrap().project_label, "Alpha");
    }

    #[test]
    fn request_does_not_block_on_a_slow_read() {
        // A read still in flight must not stall `request()`. The reader holds
        // until the test releases it, so the read not having finished when
        // `request()` returns is the evidence, not how long it took: had it
        // waited, the read would have finished on its fallback first.
        let (release, held) = mpsc::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&finished);
        let handle = spawn_refresher(move |gen| {
            let _ = held.recv_timeout(Duration::from_secs(10));
            done.store(true, Ordering::Release);
            canned(gen)
        });
        assert!(handle.request());
        assert!(!finished.load(Ordering::Acquire), "request() waited on the read");
        // The snapshot still arrives, after the read completes.
        drop(release);
        let snap = handle.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(snap.taken_at.is_some());
    }

    #[test]
    fn generations_increase_across_refreshes() {
        let handle = spawn_refresher(canned);
        handle.request();
        let a = handle.recv_timeout(crate::TEST_WAIT).unwrap();
        handle.request();
        let b = handle.recv_timeout(crate::TEST_WAIT).unwrap();
        assert!(b.generation > a.generation, "{} > {}", b.generation, a.generation);
    }

    #[test]
    fn latest_drains_to_the_freshest_snapshot() {
        let handle = spawn_refresher(canned);
        // Fire several refreshes; give the worker a moment to service them.
        for _ in 0..5 {
            handle.request();
        }
        std::thread::sleep(Duration::from_millis(100));
        let latest = handle.latest().expect("at least one snapshot");
        // Nothing left queued after a drain.
        assert!(handle.latest().is_none());
        assert!(latest.sidebar.is_some());
    }

    #[test]
    fn a_generic_worker_publishes_coalesces_and_stops() {
        let mut worker = spawn_worker(|gen| gen * 10);
        assert!(worker.request());
        assert_eq!(worker.recv_timeout(crate::TEST_WAIT), Some(0));
        for _ in 0..5 {
            worker.request();
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(worker.latest().is_some());
        assert!(worker.latest().is_none(), "drained");
        worker.stop();
        assert!(!worker.request());
    }

    #[test]
    fn stop_winds_down_the_worker() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let mut handle = spawn_refresher(|gen| {
            READS.fetch_add(1, Ordering::SeqCst);
            canned(gen)
        });
        handle.request();
        let _ = handle.recv_timeout(crate::TEST_WAIT);
        handle.stop();
        // After stop, requests are refused and the thread is joined.
        assert!(!handle.request());
        // A second stop is a no-op.
        handle.stop();
    }

    #[test]
    fn stopping_without_waiting_returns_before_a_slow_read_finishes() {
        // The read holds until the test releases it, so the read not having
        // finished when stop + drop return is the evidence they didn't wait on
        // it, not how long they took.
        let (release, held) = mpsc::channel::<()>();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let mut worker = spawn_worker(move |_| {
            flag.store(true, Ordering::Release);
            let _ = held.recv_timeout(Duration::from_secs(10));
            done.store(true, Ordering::Release);
        });
        assert!(worker.request());
        let deadline = Instant::now() + crate::TEST_WAIT;
        while !started.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the read never started");
            std::thread::sleep(Duration::from_millis(2));
        }
        worker.stop_without_waiting();
        drop(worker);
        assert!(!finished.load(Ordering::Acquire), "stopping waited on the read");
        drop(release);
    }

    #[test]
    fn an_inline_worker_reads_on_the_callers_thread() {
        let caller = std::thread::current().id();
        let mut worker = inline_worker(move |generation| (generation, std::thread::current().id() == caller));
        assert_eq!(worker.latest(), None, "nothing read before a request");
        assert!(worker.request());
        assert_eq!(worker.latest(), Some((0, true)), "the read lands before request returns");
        assert_eq!(worker.latest(), None, "drained");
        assert!(worker.request());
        assert!(worker.request());
        assert_eq!(worker.latest(), Some((2, true)), "each request reads; latest is the freshest");
        worker.stop();
        assert!(!worker.request(), "a stopped worker refuses requests");
        assert_eq!(worker.latest(), None);
    }
}
