//! Per-project poller manager (Phase 3 of the remove-tmux effort,
//! `rt-daemon-poller`; design: `docs/removing-tmux/phase3-daemon.md`).
//!
//! The daemon is hub-global, but a sidebar was per-project. This manager runs
//! one [`WorkspacePoller`] per open project, following the precedent of the
//! board-refresh manager ([`super::board::spawn_refresh_manager`]): on an
//! interval it reconciles the running pollers against
//! [`shelbi_state::list_open_projects`], starting a poller for a newly opened
//! project and stopping the one for a project that has closed.
//!
//! The per-project poller lock ([`shelbi_state::acquire_poller_lock`], taken
//! inside `WorkspacePoller::start`) is the hard backstop: only the lock holder
//! polls, and this manager retries an inert start on its next tick.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use shelbi_orchestrator::poll_watch;
use shelbi_orchestrator::poller::WorkspacePoller;
use shelbi_state::{MachineEvent, MachineWork};

/// How often the manager wakes to reconcile running pollers against the open
/// set. Matches the board refresh manager's cadence so a freshly opened project
/// gets a poller within a couple of seconds.
const MANAGER_TICK: Duration = Duration::from_secs(2);

/// Slice the manager sleeps in so a stop signal is noticed within ~250ms rather
/// than up to a full [`MANAGER_TICK`]. Overridable (ms) so tests drive it fast.
const STOP_POLL_SLICE: Duration = Duration::from_millis(250);

/// Env override (milliseconds) for [`MANAGER_TICK`], so a test sees a reconcile
/// within a tick or two instead of waiting the production cadence.
const MANAGER_TICK_ENV: &str = "SHELBI_POLLER_MANAGER_TICK_MS";

fn manager_tick() -> Duration {
    match std::env::var(MANAGER_TICK_ENV).ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(ms) if ms > 0 => Duration::from_millis(ms),
        _ => MANAGER_TICK,
    }
}

/// Spawn the per-project poller manager thread. Exits when the shared stop flag
/// is set (the same flag the accept loop and the other managers watch, so one
/// signal stops them all); dropping the pollers on the way out joins their
/// threads and releases their per-project locks.
pub(super) fn spawn_poller_manager(stop: Arc<AtomicBool>) {
    let watched = stop.clone();
    thread::Builder::new()
        .name("shelbi-poller-mgr".into())
        .spawn(move || poller_manager_loop(&stop))
        .ok();
    // Apart from the manager, which can wait on a poller itself (for one to
    // stop when its project closes).
    thread::Builder::new()
        .name("shelbi-poll-watch".into())
        .spawn(move || poll_watch_loop(&watched))
        .ok();
}

/// Report workspaces that stop being polled, and that are polled again.
fn poll_watch_loop(stop: &AtomicBool) {
    let tick = manager_tick();
    while !stop.load(Ordering::SeqCst) {
        report_stalls(poll_watch::limit());
        sleep_until_stop(tick, stop);
    }
}

fn report_stalls(limit: Duration) {
    for change in poll_watch::check(limit) {
        let names = change.workspaces.join(", ");
        let event = match change.since {
            Some(since) => {
                tracing::warn!(project = %change.project, machine = %change.machine, "not being polled: {names}");
                let busy = shelbi_state::load_project(&change.project)
                    .ok()
                    .and_then(|project| super::tailnet::busy_workspaces(&change.project, &project));
                let work = MachineWork {
                    workspaces: change.workspaces.len(),
                    active: busy.map(|busy| change.workspaces.iter().filter(|w| busy.contains(*w)).count()),
                };
                MachineEvent::NotPolled { since, names: change.workspaces, work }
            }
            None => {
                tracing::info!(project = %change.project, machine = %change.machine, "polled again: {names}");
                MachineEvent::Polled { names: change.workspaces }
            }
        };
        if let Err(e) = shelbi_state::append_machine_event(&change.project, &change.machine, event) {
            tracing::warn!(project = %change.project, error = %e, "couldn't report what isn't polled: {names}");
        }
    }
}

fn poller_manager_loop(stop: &AtomicBool) {
    let tick = manager_tick();
    let mut running: HashMap<String, WorkspacePoller> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        reconcile(&mut running);
        sleep_until_stop(tick, stop);
    }
    // On stop, drop every poller; each `Drop` asks its thread to exit, joins it,
    // and releases the per-project lock.
    running.clear();
}

/// Reconcile the running pollers against the open set for one tick. Split from
/// the loop so a test can drive a single reconcile without threads or timing.
fn reconcile(running: &mut HashMap<String, WorkspacePoller>) {
    let open = shelbi_state::list_open_projects().unwrap_or_default();

    // Stop pollers for projects that have closed. A close is a quit: cancel the
    // project's in-flight jobs (the poll threads, and any dispatch/launch still
    // running), drop the poller so its supervisor stops and its threads unwind,
    // then wait on the quit barrier for them to acknowledge cancellation before
    // the project is considered torn down — so no thread for a closed project
    // survives, even one that was wedged on a dead host
    // (`rt-daemon-cancellation`, acceptance criteria 2 & 6; the per-project
    // keying means quitting one project never touches another's jobs).
    let closing: Vec<String> = running
        .keys()
        .filter(|p| !open.iter().any(|o| o == *p))
        .cloned()
        .collect();
    for project in &closing {
        let barrier = shelbi_orchestrator::cancel::quit_project(project);
        // Drop the poller first (sets its shutdown flag, joins the supervisor),
        // then wait for the now-cancelled threads to drain.
        running.remove(project);
        poll_watch::forget(project);
        if !barrier.wait() {
            tracing::warn!(
                project = %project,
                "quit barrier timed out before every job acknowledged cancellation; \
                 a wedged job is left for the OS to reap at process exit",
            );
        }
    }

    // Start a poller for each open project that isn't already running. A start
    // that comes back inert (the per-project lock is still held by a stale
    // sidebar) is dropped so the next tick retries, rather than cached as a
    // dead entry that would never poll.
    for project in &open {
        // A quit cancelled this poller and the project reopened before a tick
        // saw it closed, or while the quit was still running (a poller started
        // then is cancelled from birth). Its loop is gone; replace it.
        if running.get(project).is_some_and(WorkspacePoller::is_finished) {
            running.remove(project);
        }
        if running.contains_key(project) {
            continue;
        }
        let poller = WorkspacePoller::start(project.clone());
        if poller.is_active() {
            running.insert(project.clone(), poller);
        }
    }
}

/// Sleep up to `total`, waking early (within [`STOP_POLL_SLICE`]) when `stop`
/// is set — the manager's responsiveness to SIGTERM.
fn sleep_until_stop(total: Duration, stop: &AtomicBool) {
    let mut waited = Duration::ZERO;
    while waited < total && !stop.load(Ordering::SeqCst) {
        thread::sleep(STOP_POLL_SLICE);
        waited += STOP_POLL_SLICE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Point `$SHELBI_HOME` at a fresh temp dir and turn the daemon-poller
    /// setting on for the test, restoring both on drop. Holds the shared env
    /// lock because `set_var` is process-global.
    struct DaemonPollerHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_home: Option<std::ffi::OsString>,
        home: PathBuf,
    }
    impl DaemonPollerHome {
        fn new(tag: &str) -> Self {
            let lock = crate::commands::test_support::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = std::env::temp_dir().join(format!(
                "shelbi-poller-mgr-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(home.join("projects")).unwrap();
            let prev_home = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &home);
            Self {
                _lock: lock,
                prev_home,
                home,
            }
        }
        /// Register a project (so `list_open_projects` sees it) and mark it open.
        /// A minimal `file_system` project YAML is enough: the manager only keys
        /// off the registered-and-open set, and a poller started for it idles
        /// harmlessly against the fixture workspace.
        fn open_project(&self, name: &str) {
            std::fs::write(
                self.home.join("projects").join(format!("{name}.yaml")),
                format!(
                    "name: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
                     orchestrator:\n  runner: claude\n\
                     agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                     machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\n\
                     workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n"
                ),
            )
            .unwrap();
            shelbi_state::set_project_open(name, true).unwrap();
        }
    }
    impl Drop for DaemonPollerHome {
        fn drop(&mut self) {
            match self.prev_home.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn reconcile_starts_a_poller_per_open_project_and_stops_closed_ones() {
        let home = DaemonPollerHome::new("lifecycle");
        home.open_project("alpha");
        home.open_project("beta");

        let mut running: HashMap<String, WorkspacePoller> = HashMap::new();
        reconcile(&mut running);
        let mut names: Vec<&String> = running.keys().collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"], "one poller per open project");
        assert!(running.values().all(|p| p.is_active()), "both pollers are active");

        // Close beta; the next reconcile stops its poller without restarting the
        // daemon and without disturbing alpha's.
        shelbi_state::set_project_open("beta", false).unwrap();
        reconcile(&mut running);
        let names: Vec<&String> = running.keys().collect();
        assert_eq!(names, vec![&"alpha".to_string()], "closed project's poller stopped");
    }

    #[test]
    fn closing_one_project_drains_its_jobs_and_leaves_another_untouched() {
        // Acceptance criteria 2 & 6 at the manager: closing a project runs the
        // quit barrier for it (its poll threads drain — no thread survives),
        // while a sibling project's poller and jobs are untouched.
        let home = DaemonPollerHome::new("quit-barrier");
        // A short barrier bound keeps the test snappy; local fixture threads
        // drain near-instantly, so this only guards against a slow CI.
        std::env::set_var("SHELBI_QUIT_BARRIER_MS", "4000");
        std::env::set_var("SHELBI_POLL_SUBPROC_DEADLINE_MS", "200");
        home.open_project("alpha");
        home.open_project("beta");

        let mut running: HashMap<String, WorkspacePoller> = HashMap::new();
        reconcile(&mut running);
        // Both pollers have spun up their supervisor + per-workspace jobs.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline
            && !(shelbi_orchestrator::cancel::live_job_count("alpha") > 0
                && shelbi_orchestrator::cancel::live_job_count("beta") > 0)
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            shelbi_orchestrator::cancel::live_job_count("alpha") > 0
                && shelbi_orchestrator::cancel::live_job_count("beta") > 0,
            "both projects registered their poll jobs"
        );

        // Close beta: the next reconcile quits it (barrier drains its jobs) and
        // drops its poller, leaving alpha's poller and jobs alone.
        shelbi_state::set_project_open("beta", false).unwrap();
        reconcile(&mut running);

        assert_eq!(
            running.keys().collect::<Vec<_>>(),
            vec![&"alpha".to_string()],
            "beta's poller stopped, alpha's kept"
        );
        assert_eq!(
            shelbi_orchestrator::cancel::live_job_count("beta"),
            0,
            "no job for the closed project survives (quit barrier drained)"
        );
        assert!(
            shelbi_orchestrator::cancel::live_job_count("alpha") > 0,
            "the still-open project's jobs are untouched by the sibling's quit"
        );

        std::env::remove_var("SHELBI_QUIT_BARRIER_MS");
        std::env::remove_var("SHELBI_POLL_SUBPROC_DEADLINE_MS");
    }

    #[test]
    fn reconcile_replaces_a_poller_a_quit_cancelled_once_the_project_is_open_again() {
        // A reopen inside the manager's tick: no reconcile ever saw the project
        // closed, so the cancelled poller was still in `running`, and an open
        // project would have gone unpolled until the daemon restarted.
        let home = DaemonPollerHome::new("reopen");
        home.open_project("alpha");
        let mut running: HashMap<String, WorkspacePoller> = HashMap::new();
        reconcile(&mut running);
        // A cancelled supervisor notices at the top of its next 5s tick.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while shelbi_orchestrator::cancel::live_job_count("alpha") == 0 {
            assert!(std::time::Instant::now() < deadline, "the poller never registered");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // A quit that finished between ticks, the project already open again.
        let phase = shelbi_orchestrator::cancel::begin_quit("alpha");
        while !running["alpha"].is_finished() {
            assert!(std::time::Instant::now() < deadline, "the poller ignored the quit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(phase);
        while shelbi_orchestrator::cancel::live_job_count("alpha") > 0 {
            assert!(std::time::Instant::now() < deadline, "the poller's jobs never drained");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        reconcile(&mut running);

        assert!(!running["alpha"].is_finished(), "the open project gets a live poller");
        drop(home);
    }

    #[test]
    fn two_pollers_never_run_for_one_project_at_once() {
        let home = DaemonPollerHome::new("exclusion");
        home.open_project("alpha");

        // The manager starts alpha's poller and holds its lock.
        let mut running: HashMap<String, WorkspacePoller> = HashMap::new();
        reconcile(&mut running);
        assert!(running["alpha"].is_active());

        // A second poller for the same project — a stale sidebar — can't run
        // while the manager holds the lock: its handle comes back inert.
        let stale = WorkspacePoller::start("alpha");
        assert!(!stale.is_active(), "the lock blocks a second concurrent poller");
    }
}
