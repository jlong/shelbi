//! Client-side on-demand daemon lifecycle.
//!
//! The hub daemon is started on demand and exits when no project is open (the
//! launchd/systemd units are retired). This module is the client half: the
//! shared `ensure_daemon_running` that any client calls before it needs the
//! daemon, a root-scoped `stop_daemon` used by `shelbi daemon stop`/`restart`, and the
//! single-instance lock helpers shared with the daemon's own bind lock.
//!
//! See `docs/removing-tmux/phase3-daemon.md` (Lifecycle).

use std::collections::BTreeMap;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::{hub_socket_path, probe_daemon_hello, DaemonProbe};
use shelbi_core::{Error, Result};

/// How long [`ensure_daemon_running`] waits for a freshly spawned daemon to
/// bind its socket before giving up. Startup is sub-second in practice; this is
/// generous headroom for a loaded host.
const START_DEADLINE: Duration = Duration::from_secs(10);

/// How long [`stop_daemon`] waits for a signalled daemon to release its lock
/// and exit. The daemon's graceful drain is a few seconds (`SHUTDOWN_DRAIN_
/// TIMEOUT`); this leaves margin before falling back to a stronger signal.
const STOP_DEADLINE: Duration = Duration::from_secs(8);

/// How long a stopping daemon waits for the control jobs it already accepted
/// (a merge, a board move, a config save) before it exits anyway. Long enough
/// for a merge, whose `gh` calls alone can each take 45s. A job past this is
/// abandoned, and the daemon says so on `events.log`.
pub const DAEMON_JOB_DRAIN: Duration = Duration::from_secs(120);

/// The most [`stop_daemon`] waits for a daemon that keeps answering its hello:
/// it is draining ([`DAEMON_JOB_DRAIN`]), not wedged.
const DRAINING_STOP_DEADLINE: Duration = Duration::from_secs(DAEMON_JOB_DRAIN.as_secs() + STOP_DEADLINE.as_secs());

/// How long a client keeps resending a request a stopping daemon refused
/// (`MutationError::ShuttingDown`) before giving up: the longest a daemon can
/// take to stop, then the time its successor can take to start.
pub const DAEMON_RESTART_WINDOW: Duration =
    Duration::from_secs(DRAINING_STOP_DEADLINE.as_secs() + START_DEADLINE.as_secs());

/// After how long a stop tells its caller it is still waiting on a drain.
const STOP_NOTICE_AFTER: Duration = Duration::from_secs(2);

/// Poll granularity for the two deadlines above.
const POLL_SLICE: Duration = Duration::from_millis(100);

/// The daemon's single-instance lock file (`<hub.sock>.lock`). The daemon holds
/// an exclusive `flock` on it for its whole lifetime; a client uses
/// [`daemon_lock_held`] to tell whether a daemon is running or starting.
pub fn hub_lock_path() -> Result<PathBuf> {
    let sock = hub_socket_path()?;
    let mut os = sock.into_os_string();
    os.push(".lock");
    Ok(PathBuf::from(os))
}

/// Whether the daemon's single-instance lock is currently held — i.e. a daemon
/// is running or mid-startup.
///
/// Opens the lock file and attempts a non-blocking exclusive `flock`. Success
/// means no one holds it (we immediately release), so the answer is `false`;
/// `EWOULDBLOCK` means a daemon holds it, so the answer is `true`. Any other
/// error (the file can't be opened) conservatively reads as "not held" so a
/// client still tries to start a daemon rather than wrongly assuming one is up.
pub fn daemon_lock_held() -> bool {
    let Ok(path) = hub_lock_path() else {
        return false;
    };
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(_) => return false,
    };
    // SAFETY: flock on a valid fd we own; no memory is dereferenced.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        // We acquired it, so no daemon holds it. Release before returning so we
        // don't block the daemon we may be about to spawn.
        // SAFETY: same fd, still open and owned.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        false
    } else {
        // Any failure to acquire (EWOULDBLOCK and friends) means a live holder.
        true
    }
}

/// Whether the hub socket currently answers — a daemon is listening.
fn socket_answers() -> bool {
    !matches!(probe_daemon_hello(), DaemonProbe::NotRunning)
}

/// How a client launches `shelbi daemon` when none is running.
///
/// The default (no launcher installed, see [`set_daemon_launcher`]) re-runs the
/// current executable, which is right for the `shelbi` binary itself and the
/// TUI it hosts. A client that is **not** the `shelbi` binary (the desktop app)
/// installs a launcher naming the CLI it discovered, so every on-demand start in
/// that process, including the ones buried in shared code like
/// `shelbi_app::execute_mutation`, runs `<cli> daemon` instead of re-running
/// the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonLauncher {
    /// The `shelbi` executable to run as `<exe> daemon`.
    pub exe: PathBuf,
    /// The daemon's complete environment (applied after `env_clear`), or
    /// `None` to inherit the caller's.
    pub env: Option<BTreeMap<String, String>>,
    /// Where the daemon's stderr goes (truncated on each start), so a daemon
    /// that dies during startup leaves its reason behind. `None` discards it.
    pub stderr_log: Option<PathBuf>,
}

/// How [`ensure_daemon_running`] starts a daemon in this process.
#[derive(Debug, Clone)]
enum Launch {
    /// Run this launcher.
    Run(DaemonLauncher),
    /// Never start one (a daemon already answering is still used). The text
    /// says why, for the error a start gets.
    Refuse(&'static str),
}

/// The process-wide launch rule [`ensure_daemon_running`] uses; `None` = re-run
/// the current executable.
static LAUNCHER: RwLock<Option<Launch>> = RwLock::new(None);

/// Install the launcher every later [`ensure_daemon_running`] in this process
/// uses (replacing any earlier one, or a [`refuse_daemon_starts`]).
pub fn set_daemon_launcher(launcher: DaemonLauncher) {
    *LAUNCHER.write().unwrap_or_else(|p| p.into_inner()) = Some(Launch::Run(launcher));
}

/// Make every later [`ensure_daemon_running`] in this process refuse to start
/// a daemon, failing with `why` unless one already answers the socket
/// (replacing any installed launcher).
///
/// For a process that renders over fake daemons (the desktop app's offscreen
/// visual checks): shared code that starts a daemon on demand would otherwise
/// re-run the current executable, which there is the app, not the CLI, and
/// leave it running in the sandbox after the check exits.
pub fn refuse_daemon_starts(why: &'static str) {
    *LAUNCHER.write().unwrap_or_else(|p| p.into_inner()) = Some(Launch::Refuse(why));
}

/// Why this process's own executable must never be run as the daemon, when
/// its client said so ([`refuse_current_exe_daemon`]).
static NOT_THE_CLI: RwLock<Option<&'static str>> = RwLock::new(None);

/// Declare that this process's executable is not the `shelbi` CLI, so
/// [`ensure_daemon_running`] must never fall back to running
/// `<current_exe> daemon`. With no launcher installed it fails with `why`
/// instead (unless a daemon already answers), the way a test binary's start
/// does.
///
/// For the desktop app, whose `current_exe()` is the app itself: `<app>
/// daemon` started a second app instance, detached into its own session, that
/// never answered the socket and outlived the run (an extra Dock icon each).
/// Call it first thing in `main`. A launcher installed later
/// ([`set_daemon_launcher`], the CLI the app found) still runs, and
/// [`refuse_daemon_starts`] still refuses every start.
pub fn refuse_current_exe_daemon(why: &'static str) {
    *NOT_THE_CLI.write().unwrap_or_else(|p| p.into_inner()) = Some(why);
}

/// What [`refuse_current_exe_daemon`] declared for this process, if anything.
pub fn current_exe_daemon_refusal() -> Option<&'static str> {
    *NOT_THE_CLI.read().unwrap_or_else(|p| p.into_inner())
}

/// The `shelbi` CLI this process's hub runs: the installed launcher's (the CLI
/// the desktop app found), else this executable. `None` when this executable
/// isn't the CLI ([`refuse_current_exe_daemon`]) and no launcher names one.
pub fn hub_cli() -> Option<PathBuf> {
    if let Some(Launch::Run(l)) = &*LAUNCHER.read().unwrap_or_else(|p| p.into_inner()) {
        return Some(l.exe.clone());
    }
    match current_exe_daemon_refusal() {
        Some(_) => None,
        None => std::env::current_exe().ok(),
    }
}

/// Why [`ensure_daemon_running_with`] could not bring a daemon up.
#[derive(Debug)]
pub enum DaemonStartError {
    /// The daemon executable could not be spawned at all.
    Spawn(std::io::Error),
    /// The daemon we spawned exited before any daemon answered the socket.
    /// `status` is its exit status as text (`exit status: 1`).
    Exited { status: String },
    /// Nothing answered the socket within the deadline.
    Timeout { after: Duration },
}

impl std::fmt::Display for DaemonStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaemonStartError::Spawn(e) => write!(f, "could not run `shelbi daemon`: {e}"),
            DaemonStartError::Exited { status } => {
                write!(f, "`shelbi daemon` exited during startup ({status})")
            }
            DaemonStartError::Timeout { after } => write!(
                f,
                "hub daemon did not start within {}s (check `shelbi daemon status`)",
                after.as_secs()
            ),
        }
    }
}

impl std::error::Error for DaemonStartError {}

/// Ensure a hub daemon is running, starting one on demand if not.
///
/// 1. Return immediately if the socket already answers.
/// 2. Otherwise, if the single-instance lock is free, spawn `shelbi daemon`
///    detached (through the installed [`DaemonLauncher`], if any).
/// 3. Wait for the socket to answer, up to [`START_DEADLINE`].
///
/// Safe when several clients race: the daemon takes the single-instance lock
/// for its whole lifetime at startup, so if two clients both spawn a daemon,
/// exactly one wins the bind and the losers exit without touching the live
/// socket. Every caller then observes the one surviving daemon.
pub fn ensure_daemon_running() -> Result<()> {
    let installed = LAUNCHER.read().unwrap_or_else(|p| p.into_inner()).clone();
    let launcher = match installed {
        Some(Launch::Run(l)) => l,
        Some(Launch::Refuse(why)) => {
            return if socket_answers() {
                Ok(())
            } else {
                Err(Error::Other(why.into()))
            };
        }
        None => match current_exe_refusal() {
            Some(why) => {
                return if socket_answers() {
                    Ok(())
                } else {
                    Err(Error::Other(why.into()))
                };
            }
            None => DaemonLauncher {
                exe: std::env::current_exe().map_err(Error::Io)?,
                env: None,
                stderr_log: None,
            },
        },
    };
    ensure_daemon_running_with(&launcher, START_DEADLINE).map_err(|e| Error::Other(e.to_string()))
}

/// Why [`ensure_daemon_running`] must not run `<current_exe> daemon` in this
/// process, if it must not: a client declared its executable isn't the CLI
/// ([`refuse_current_exe_daemon`]), or `current_exe` is a test harness, where
/// `<harness> daemon` runs its tests whose names contain "daemon", detached,
/// over and over.
fn current_exe_refusal() -> Option<&'static str> {
    current_exe_daemon_refusal()
        .or_else(|| crate::root::in_test_binary().then_some("a test binary can't start a daemon"))
}

/// [`ensure_daemon_running`] with an explicit launcher and deadline, returning
/// a typed error so a client can render each failure (the desktop app's
/// "daemon failed to start" screen reads `launcher.stderr_log` on
/// [`DaemonStartError::Exited`] / [`DaemonStartError::Timeout`]).
///
/// A spawned daemon that exits while no daemon holds the lock or answers the
/// socket fails fast with [`DaemonStartError::Exited`] instead of waiting out
/// the deadline. (A daemon that loses a start race also exits, but then the
/// winner holds the lock, so the wait continues.)
pub fn ensure_daemon_running_with(
    launcher: &DaemonLauncher,
    deadline: Duration,
) -> std::result::Result<(), DaemonStartError> {
    if socket_answers() {
        return Ok(());
    }
    // No daemon answering. If the lock is free, no daemon is starting either —
    // spawn one. If it's held, a daemon is mid-startup; just wait for it. A
    // redundant spawn is harmless (the daemon's bind lock dedups), so the lock
    // check is an optimization, not a correctness gate.
    let child = if daemon_lock_held() {
        None
    } else {
        Some(spawn_daemon_detached(launcher).map_err(DaemonStartError::Spawn)?)
    };
    wait_for_socket(child, deadline)
}

/// Launch `<exe> daemon` as a detached background process in its own session,
/// so it outlives the launching client and a launching `ssh`/terminal does not
/// hang on its stdio.
fn spawn_daemon_detached(launcher: &DaemonLauncher) -> std::io::Result<Child> {
    let mut cmd = Command::new(&launcher.exe);
    cmd.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null());
    match &launcher.stderr_log {
        Some(path) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            cmd.stderr(std::fs::File::create(path)?);
        }
        None => {
            cmd.stderr(Stdio::null());
        }
    }
    if let Some(env) = &launcher.env {
        cmd.env_clear().envs(env);
    }
    // The daemon serves every project: never hand it the launching pane's
    // project identity (it drops any it still finds at start, too).
    for key in shelbi_core::PROJECT_SCOPED_VARS {
        cmd.env_remove(key);
    }
    // Detach into a new session so a quitting client's process-group kill (and
    // the controlling terminal going away) never reaches the daemon.
    // SAFETY: `setsid` is async-signal-safe and touches no shared state; the
    // closure runs in the forked child before exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                // ESRCH/EPERM only when we're already a group leader, which a
                // freshly forked child is not; ignore so the spawn still
                // succeeds rather than failing the whole start.
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// Block until the hub socket answers or `deadline` elapses. `child` is the
/// daemon this call spawned, if any: its early exit ends the wait (see
/// [`ensure_daemon_running_with`]), and it is reaped either way so a
/// long-lived client never collects zombies.
fn wait_for_socket(
    mut child: Option<Child>,
    deadline: Duration,
) -> std::result::Result<(), DaemonStartError> {
    let start = Instant::now();
    let result = loop {
        if socket_answers() {
            break Ok(());
        }
        if let Some(c) = child.as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                child = None;
                if !daemon_lock_held() && !socket_answers() {
                    break Err(DaemonStartError::Exited {
                        status: status.to_string(),
                    });
                }
            }
        }
        if start.elapsed() >= deadline {
            break Err(DaemonStartError::Timeout { after: deadline });
        }
        std::thread::sleep(POLL_SLICE);
    };
    if let Some(mut c) = child {
        // The daemon runs for as long as projects are open; reap it off-thread
        // whenever it eventually exits.
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
    result
}

/// What [`stop_daemon`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    /// No daemon is running under this root (its lock is free and its socket
    /// is silent). Nothing was signalled.
    NotRunning,
    /// This root's recorded daemon `pid` was signalled and has exited.
    Stopped { pid: libc::pid_t },
    /// A daemon appears to be up, but this root's `shelbi.pid` doesn't identify
    /// a process that is safe to signal. Nothing was signalled; `reason` says
    /// why and what to fix.
    Refused { reason: String },
}

/// The pure decision [`stop_daemon`] makes before it sends any signal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StopDecision {
    Nothing,
    Signal(libc::pid_t),
    Refuse(String),
}

/// Decide which pid (if any) a stop may signal.
///
/// * `up` — this root's daemon lock is held or its hub socket answers.
/// * `record` — this root's `shelbi.pid`: the recorded pid and whether it is
///   provably that same process still ([`crate::recorded_daemon_is_same_process`]).
/// * `answering` — the pid the hub socket's hello reported, when it did.
///
/// The only pid that is ever signalled is the one recorded under **this** root,
/// and only when nothing contradicts it: a recycled/stale record or a socket
/// answered by a different pid (the socket env and the root disagree, e.g. a
/// sandbox `SHELBI_ROOT` with the pane's real `SHELBI_HUB_SOCK` still set) is
/// refused rather than guessed at.
fn decide_stop(
    up: bool,
    record: Option<(libc::pid_t, bool)>,
    answering: Option<u32>,
    pid_file: &std::path::Path,
) -> StopDecision {
    if !up {
        return StopDecision::Nothing;
    }
    let Some((pid, same_process)) = record else {
        return StopDecision::Refuse(format!(
            "a hub daemon is up, but {} records no pid to signal; \
             if it is still starting, retry in a moment",
            pid_file.display()
        ));
    };
    if !same_process {
        return StopDecision::Refuse(format!(
            "{} records pid {pid}, which is no longer that daemon (stale or recycled pid); \
             refusing to signal it",
            pid_file.display()
        ));
    }
    if let Some(answering) = answering {
        if answering as libc::pid_t != pid {
            return StopDecision::Refuse(format!(
                "the hub socket is answered by pid {answering}, but {} records pid {pid}; \
                 the socket env (SHELBI_HUB_SOCK) and the root disagree, refusing to signal either",
                pid_file.display()
            ));
        }
    }
    StopDecision::Signal(pid)
}

/// Whether a stop gives up on the daemon it signalled and sends SIGKILL, given
/// how long ago it signalled and how long ago the daemon last answered a hello.
/// A draining daemon keeps answering, because its hub socket serves until its
/// jobs are done; only a daemon that stopped answering is treated as wedged.
fn should_escalate_stop(since_signal: Duration, since_answered: Duration) -> bool {
    since_answered >= STOP_DEADLINE || since_signal >= DRAINING_STOP_DEADLINE
}

/// Stop this root's hub daemon and wait for it to exit. Used by `shelbi daemon
/// stop` and `shelbi daemon restart`.
///
/// Root-scoped by construction: the only pid it ever signals is the one in
/// **this root's** `shelbi.pid` (`$SHELBI_ROOT`/`$SHELBI_HOME`/`--root`), and
/// only after [`decide_stop`] finds nothing contradicting it — the record must
/// still name the same process (start-time identity), and when the hub socket
/// answers, it must answer as that same pid. So a stop under a sandbox root can
/// never reach the live hub's daemon, even with the pane's real hub-socket env
/// leaking in. (Stopping a daemon is not fatal for in-flight work in any case:
/// session hosts run in their own sessions, outlive the daemon, and a restarted
/// daemon finds them on disk.)
///
/// Sends SIGTERM (the daemon drains and exits on it), then waits for the
/// process to go away or its single-instance lock to release. A daemon that
/// keeps answering its hello is draining: it gets [`DRAINING_STOP_DEADLINE`],
/// so a merge it is finishing isn't killed. One that goes silent for
/// [`STOP_DEADLINE`] is wedged (see [`should_escalate_stop`]). The SIGKILL
/// fallback fires only if that same process is still there.
pub fn stop_daemon() -> Result<StopOutcome> {
    stop_daemon_with(&mut || {})
}

/// [`stop_daemon`], calling `on_draining` once if the daemon is still finishing
/// its jobs a moment after the signal, so a command can say why it is waiting.
pub fn stop_daemon_with(on_draining: &mut dyn FnMut()) -> Result<StopOutcome> {
    let up = daemon_lock_held() || socket_answers();
    if !up {
        // Nothing under this root: the fast path a sandbox stop takes, which
        // never even reads a pid.
        return Ok(StopOutcome::NotRunning);
    }
    let record = crate::read_daemon_pid_record()?;
    let answering = match probe_daemon_hello() {
        DaemonProbe::Hello(hello) => hello.pid,
        _ => None,
    };
    let pid_file = crate::daemon_pid_file_path()?;
    let pid = match decide_stop(
        up,
        record
            .as_ref()
            .map(|r| (r.pid, crate::recorded_daemon_is_same_process(r))),
        answering,
        &pid_file,
    ) {
        StopDecision::Nothing => return Ok(StopOutcome::NotRunning),
        StopDecision::Refuse(reason) => return Ok(StopOutcome::Refused { reason }),
        StopDecision::Signal(pid) => pid,
    };
    let record = record.expect("decide_stop signals only a recorded pid");
    let still_there = || crate::recorded_daemon_is_same_process(&record);

    // SAFETY: kill with a real signal to the pid this root recorded, verified
    // above to still be that process; only affects that process.
    unsafe { libc::kill(pid, libc::SIGTERM) };

    let start = Instant::now();
    let mut last_answered = start;
    let mut noticed = false;
    while still_there() && daemon_lock_held() {
        if matches!(probe_daemon_hello(), DaemonProbe::Hello(_)) {
            last_answered = Instant::now();
            if !noticed && start.elapsed() >= STOP_NOTICE_AFTER {
                noticed = true;
                on_draining();
            }
        }
        if should_escalate_stop(start.elapsed(), last_answered.elapsed()) {
            // The drain wedged. Escalate once so a restart isn't blocked
            // forever by a stuck daemon — re-checking identity first.
            if still_there() {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            break;
        }
        std::thread::sleep(POLL_SLICE);
    }
    // Give a SIGKILLed daemon a final moment to let the lock die with it.
    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while still_there() && daemon_lock_held() && Instant::now() < kill_deadline {
        std::thread::sleep(POLL_SLICE);
    }
    Ok(StopOutcome::Stopped { pid })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK;
    use std::os::unix::net::UnixListener;

    /// Point `SHELBI_HUB_SOCK` at a short, unique path for a test, restoring it
    /// on drop. macOS caps Unix-socket paths at ~104 bytes, so the path stays
    /// under `/tmp`. Callers hold [`LOCK`] for the guard's lifetime so the
    /// process-wide env var isn't mutated under a parallel test.
    struct SockGuard {
        prev: Option<std::ffi::OsString>,
        path: PathBuf,
    }
    impl SockGuard {
        fn new(tag: &str) -> Self {
            let prev = std::env::var_os("SHELBI_HUB_SOCK");
            let path = PathBuf::from(format!("/tmp/shb-dl-{tag}-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let mut lock = path.clone().into_os_string();
            lock.push(".lock");
            let _ = std::fs::remove_file(PathBuf::from(lock));
            std::env::set_var("SHELBI_HUB_SOCK", &path);
            Self { prev, path }
        }
    }
    impl Drop for SockGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let mut lock = self.path.clone().into_os_string();
            lock.push(".lock");
            let _ = std::fs::remove_file(PathBuf::from(lock));
            match &self.prev {
                Some(v) => std::env::set_var("SHELBI_HUB_SOCK", v),
                None => std::env::remove_var("SHELBI_HUB_SOCK"),
            }
        }
    }

    #[test]
    fn lock_path_is_the_socket_plus_lock_suffix() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("lockpath");
        let sock = hub_socket_path().unwrap();
        let lock = hub_lock_path().unwrap();
        assert_eq!(lock, PathBuf::from(format!("{}.lock", sock.display())));
    }

    #[test]
    fn daemon_lock_held_tracks_an_exclusive_flock() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("held");
        // Nobody holds it yet.
        assert!(!daemon_lock_held(), "fresh lock must read as free");

        // Simulate a daemon holding the lock for its lifetime.
        let path = hub_lock_path().unwrap();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(rc, 0, "test must acquire the lock");
        assert!(daemon_lock_held(), "a held lock must read as held");

        // Releasing it flips the answer back.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        assert!(!daemon_lock_held(), "released lock must read as free");
    }

    #[test]
    fn a_stop_never_kills_a_daemon_that_is_still_answering_within_the_drain() {
        let just_now = Duration::from_millis(100);
        // Well past the old flat deadline, mid merge, still answering.
        assert!(!should_escalate_stop(Duration::from_secs(60), just_now));
        assert!(!should_escalate_stop(DAEMON_JOB_DRAIN, just_now));
        // Its last moments: jobs done, the hub socket no longer accepting.
        assert!(!should_escalate_stop(Duration::from_secs(60), Duration::from_secs(3)));
        // Silent for the wedged deadline, however recent the signal.
        assert!(should_escalate_stop(STOP_DEADLINE, STOP_DEADLINE));
        assert!(should_escalate_stop(Duration::from_secs(60), STOP_DEADLINE));
        // Answering but never leaving: the drain's own bound still holds.
        assert!(should_escalate_stop(DRAINING_STOP_DEADLINE, just_now));
    }

    #[test]
    fn a_stop_outwaits_the_job_drain_and_a_client_outwaits_the_stop() {
        assert!(DRAINING_STOP_DEADLINE > DAEMON_JOB_DRAIN);
        assert!(DAEMON_RESTART_WINDOW > DRAINING_STOP_DEADLINE);
    }

    #[test]
    fn stop_daemon_is_a_noop_when_nothing_is_running() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("stopnoop");
        assert_eq!(
            stop_daemon().unwrap(),
            StopOutcome::NotRunning,
            "no daemon → nothing stopped"
        );
    }

    fn pid_file() -> PathBuf {
        PathBuf::from("/tmp/sandbox/shelbi.pid")
    }

    #[test]
    fn decide_stop_signals_nothing_when_this_root_has_no_daemon() {
        // A sandbox root with a free lock and a silent socket never even looks
        // at a pid — whatever another root's daemon is doing.
        assert_eq!(decide_stop(false, None, None, &pid_file()), StopDecision::Nothing);
        assert_eq!(
            decide_stop(false, Some((4242, true)), Some(4242), &pid_file()),
            StopDecision::Nothing
        );
    }

    #[test]
    fn decide_stop_signals_only_this_roots_verified_pid() {
        assert_eq!(
            decide_stop(true, Some((4242, true)), Some(4242), &pid_file()),
            StopDecision::Signal(4242)
        );
        // An older daemon whose hello carries no pid: the verified record alone.
        assert_eq!(
            decide_stop(true, Some((4242, true)), None, &pid_file()),
            StopDecision::Signal(4242)
        );
    }

    #[test]
    fn decide_stop_refuses_when_the_socket_and_the_root_disagree() {
        // Sandbox root (its record names its own daemon) but the pane's real
        // SHELBI_HUB_SOCK still points at the live hub, which answers as a
        // different pid: signal neither.
        let d = decide_stop(true, Some((4242, true)), Some(1111), &pid_file());
        let StopDecision::Refuse(reason) = d else {
            panic!("expected a refusal, got {d:?}");
        };
        assert!(reason.contains("1111") && reason.contains("4242"), "{reason}");
        assert!(reason.contains("SHELBI_HUB_SOCK"), "{reason}");
    }

    #[test]
    fn decide_stop_refuses_a_stale_or_recycled_record() {
        let d = decide_stop(true, Some((4242, false)), None, &pid_file());
        assert!(matches!(d, StopDecision::Refuse(ref r) if r.contains("recycled")), "{d:?}");
        let d = decide_stop(true, None, Some(4242), &pid_file());
        assert!(matches!(d, StopDecision::Refuse(ref r) if r.contains("no pid")), "{d:?}");
    }

    /// A launcher running `sh -c <script> daemon` stand-in: `exe` is a script
    /// written to a temp dir.
    fn script_launcher(tag: &str, body: &str) -> (DaemonLauncher, PathBuf) {
        let dir = std::env::temp_dir().join(format!("shb-dl-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("shelbi");
        crate::test_support::write_executable(&exe, format!("#!/bin/sh\n{body}\n"));
        let log = dir.join("daemon.stderr");
        (
            DaemonLauncher {
                exe,
                env: None,
                stderr_log: Some(log.clone()),
            },
            log,
        )
    }

    #[test]
    fn a_daemon_that_dies_at_startup_fails_fast_with_its_stderr_kept() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("dies");
        let (launcher, log) = script_launcher("dies", "echo \"boom: bad config\" >&2; exit 3");
        let started = Instant::now();
        let err = ensure_daemon_running_with(&launcher, Duration::from_secs(20)).unwrap_err();
        assert!(
            matches!(&err, DaemonStartError::Exited { status } if status.contains('3')),
            "got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "must not wait out the deadline"
        );
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("boom: bad config"));
    }

    #[test]
    fn the_installed_launcher_runs_its_exe_with_the_daemon_arg() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("launch");
        let sock = hub_socket_path().unwrap();
        // The stand-in "daemon" records its argv, then binds the socket by way
        // of the test (it can't bind a Unix socket from sh); the test waits for
        // the record and binds on its behalf, while the script stays alive.
        let dir = std::env::temp_dir().join(format!("shb-dl-launch-{}", std::process::id()));
        let argv = dir.join("argv");
        let stop = dir.join("stop");
        let _ = std::fs::remove_file(&argv);
        let _ = std::fs::remove_file(&stop);
        let (launcher, _log) = script_launcher(
            "launch",
            &format!(
                "echo \"$@\" > {}; while [ ! -f {} ]; do sleep 0.05; done",
                argv.display(),
                stop.display()
            ),
        );
        set_daemon_launcher(launcher);
        let binder = std::thread::spawn(move || {
            let start = Instant::now();
            while !argv.exists() && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let recorded = std::fs::read_to_string(&argv).unwrap_or_default();
            (UnixListener::bind(&sock).unwrap(), recorded)
        });
        let result = ensure_daemon_running();
        let (_listener, recorded) = binder.join().unwrap();
        *LAUNCHER.write().unwrap() = None;
        std::fs::write(&stop, "").unwrap();
        result.unwrap();
        assert_eq!(recorded.trim(), "daemon");
    }

    #[test]
    fn a_refusing_process_never_starts_a_daemon() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("refuse");
        // A launcher installed first is replaced: its script must never run.
        let dir = std::env::temp_dir().join(format!("shb-dl-refuse-{}", std::process::id()));
        let ran = dir.join("ran");
        let _ = std::fs::remove_file(&ran);
        let (launcher, _log) = script_launcher("refuse", &format!("touch {}", ran.display()));
        set_daemon_launcher(launcher);
        refuse_daemon_starts("no daemon here");
        let refused = ensure_daemon_running();
        // A daemon already answering is still used.
        let _listener = UnixListener::bind(hub_socket_path().unwrap()).unwrap();
        let answered = ensure_daemon_running();
        *LAUNCHER.write().unwrap() = None;
        let err = refused.unwrap_err().to_string();
        assert!(err.contains("no daemon here"), "got {err}");
        answered.unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!ran.exists(), "the replaced launcher ran");
    }

    #[test]
    fn a_process_that_is_not_the_cli_never_runs_itself_as_the_daemon() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("notcli");
        *LAUNCHER.write().unwrap() = None;
        refuse_current_exe_daemon("this is the app, not the CLI");
        // No launcher installed: the fallback to `current_exe()` is refused
        // with the client's reason (not the test binary's), nothing spawned.
        let refused = ensure_daemon_running();
        // An installed launcher still runs: the declaration only removes the
        // fallback.
        let dir = std::env::temp_dir().join(format!("shb-dl-notcli-{}", std::process::id()));
        let ran = dir.join("ran");
        let _ = std::fs::remove_file(&ran);
        let (launcher, _log) = script_launcher("notcli", &format!("touch {}", ran.display()));
        set_daemon_launcher(launcher);
        let launched = ensure_daemon_running();
        *LAUNCHER.write().unwrap() = None;
        *NOT_THE_CLI.write().unwrap() = None;
        let err = refused.unwrap_err().to_string();
        assert_eq!(err, "this is the app, not the CLI");
        // The script exits without binding, so the start fails, but it ran.
        let launched = launched.unwrap_err().to_string();
        assert!(launched.contains("exited during startup"), "got {launched}");
        assert!(ran.exists(), "the installed launcher did not run");
    }

    #[test]
    fn socket_answers_reflects_a_listener() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("answers");
        assert!(!socket_answers(), "no listener yet");
        let sock = hub_socket_path().unwrap();
        let _listener = UnixListener::bind(&sock).unwrap();
        assert!(socket_answers(), "a bound listener answers the probe");
    }
}
