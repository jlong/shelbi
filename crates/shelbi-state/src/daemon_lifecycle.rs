//! Client-side on-demand daemon lifecycle.
//!
//! The hub daemon is started on demand and exits when no project is open (the
//! launchd/systemd units are retired). This module is the client half: the
//! shared `ensure_daemon_running` that any client calls before it needs the
//! daemon, a root-scoped `stop_daemon` used by `shelbi daemon stop`/`restart`, and the
//! single-instance lock helpers shared with the daemon's own bind lock.
//!
//! On macOS this is also what puts the daemon in the login session at the
//! screen, whoever starts it: a client outside that session (over SSH) starts
//! the daemon in it through [`shelbi_core::login_session`], and a client that
//! finds a daemon stranded in a session that is gone replaces it. A stranded
//! daemon can't do either for itself, because it can't reach launchd.
//!
//! See `docs/removing-tmux/phase3-daemon.md` (Lifecycle).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::{hub_socket_path, probe_daemon_hello, DaemonProbe};
use crate::{OutsideCause, RecoveryState, SessionLostRecord};
use shelbi_core::login_session::{self, Launched, LoginLaunch, SessionManager};
use shelbi_core::platform::{self, DetachedChild, LockKind};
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
    match platform::try_lock_file(&file, LockKind::Exclusive) {
        Ok(true) => {
            // We acquired it, so no daemon holds it. Release before returning so
            // we don't block the daemon we may be about to spawn.
            let _ = platform::unlock_file(&file);
            false
        }
        // Any failure to acquire (EWOULDBLOCK and friends) means a live holder.
        Ok(false) | Err(_) => true,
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
/// 1. Return immediately if the socket already answers (unless by a daemon that
///    lost its macOS login session and that this process can replace).
/// 2. Otherwise, if the single-instance lock is free, spawn `shelbi daemon`
///    detached (through the installed [`DaemonLauncher`], if any), on macOS in
///    the login session at the screen even when this process isn't in it.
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
    ensure_daemon_running_in(launcher, deadline, MacLoginSession::if_used())
}

/// [`ensure_daemon_running_with`] over an explicit view of the login session;
/// `None` leaves login sessions out of it.
fn ensure_daemon_running_in(
    launcher: &DaemonLauncher,
    deadline: Duration,
    session: Option<&dyn LoginSession>,
) -> std::result::Result<(), DaemonStartError> {
    // Held until the replacement serves, so a second client can't stop that too.
    let _replacing = if socket_answers() {
        match session.and_then(stop_stranded_daemon) {
            Some(lock) => Some(lock),
            None => return Ok(()),
        }
    } else {
        None
    };
    // No daemon answering. If the lock is free, no daemon is starting either —
    // spawn one. If it's held, a daemon is mid-startup; just wait for it. A
    // redundant spawn is harmless (the daemon's bind lock dedups), so the lock
    // check is an optimization, not a correctness gate.
    let child = if daemon_lock_held() {
        None
    } else {
        Some(start_daemon(launcher, session).map_err(DaemonStartError::Spawn)?)
    };
    wait_for_socket(child, deadline)
}

/// The macOS login session as a daemon start sees it. A seam, so tests start
/// daemons "over SSH" on any OS and never reach launchd.
trait LoginSession {
    /// The session this process is in.
    fn manager(&self) -> SessionManager;
    /// Whether this user is logged in at the screen.
    fn user_at_screen(&self) -> bool;
    /// Start a program in the login session at the screen.
    fn launch(&self, what: &LoginLaunch) -> std::result::Result<Launched, String>;
}

struct MacLoginSession;

impl MacLoginSession {
    /// `None` off macOS, when the user opted out, and in a test binary.
    fn if_used() -> Option<&'static dyn LoginSession> {
        let used = cfg!(target_os = "macos")
            && std::env::var_os(shelbi_core::session_health::DISABLE_ENV).is_none()
            && !crate::root::in_test_binary();
        used.then_some(&MacLoginSession)
    }
}

impl LoginSession for MacLoginSession {
    fn manager(&self) -> SessionManager {
        login_session::session_manager()
    }
    fn user_at_screen(&self) -> bool {
        login_session::user_at_screen()
    }
    fn launch(&self, what: &LoginLaunch) -> std::result::Result<Launched, String> {
        login_session::launch(what)
    }
}

/// Whether a client in session `manager` should replace the daemon answering as
/// `answering`, given its marker. Only a daemon that has settled that it is
/// outside (`daemon_pid`) and isn't moving itself, and only for something
/// better than it has: the login session, or, when its own session is gone, any
/// live one.
fn is_stranded(
    marker: &SessionLostRecord,
    answering: Option<u32>,
    manager: &SessionManager,
) -> bool {
    if answering.is_none() || marker.daemon_pid != answering {
        return false;
    }
    let dead = marker.cause == Some(OutsideCause::LoggedOut);
    match (manager, marker.recovery) {
        (SessionManager::Unreadable, _) | (_, RecoveryState::Attempted) => false,
        (SessionManager::Aqua, RecoveryState::GaveUp) => true,
        _ => dead,
    }
}

/// Stop a daemon that is stranded outside the login session, for the caller to
/// start its replacement. Returns the lock that keeps other clients from doing
/// the same meanwhile, or `None` when the daemon should be left alone. Its
/// sessions outlive it and the replacement finds them.
fn stop_stranded_daemon(session: &dyn LoginSession) -> Option<std::fs::File> {
    let stranded = || {
        let marker = crate::read_session_lost()?;
        let DaemonProbe::Hello(hello) = probe_daemon_hello() else {
            return None;
        };
        is_stranded(&marker, hello.pid, &session.manager()).then_some(())
    };
    // The marker is absent on nearly every call, which ends it here.
    stranded()?;
    if shelbi_core::session_health::warn_only() {
        return None;
    }
    let mut path = hub_socket_path().ok()?.into_os_string();
    path.push(".replace.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(path))
        .ok()?;
    if !platform::try_lock_file(&lock, LockKind::Exclusive).unwrap_or(false) {
        return None;
    }
    // Another client may have finished doing this just before the lock was ours.
    stranded()?;
    let _ = crate::append_daemon_event("session-lost-daemon-replaced", "opened-from-a-live-session");
    matches!(stop_daemon(), Ok(StopOutcome::Stopped { .. })).then_some(lock)
}

/// A daemon this process started.
enum Started {
    Child(DetachedChild),
    /// Through launchd, so not a child.
    InLoginSession(Launched),
}

impl Started {
    /// How it ended, once it has.
    fn exited(&mut self) -> Option<String> {
        match self {
            Started::Child(child) => child.try_wait().ok().flatten().map(|s| s.to_string()),
            Started::InLoginSession(launched) => {
                (!launched.is_running()).then(|| "started in the login session".to_string())
            }
        }
    }
}

/// Start the daemon, in the login session at the screen if this process isn't
/// in it. When that can't be done the daemon is started right here: it works as
/// far as anything does over SSH, and its own monitor says what is missing.
fn start_daemon(
    launcher: &DaemonLauncher,
    session: Option<&dyn LoginSession>,
) -> std::io::Result<Started> {
    if let Some(session) = session {
        if session.manager() != SessionManager::Aqua && session.user_at_screen() {
            match session.launch(&login_launch(launcher)?) {
                Ok(launched) => return Ok(Started::InLoginSession(launched)),
                Err(why) => {
                    let _ = crate::append_daemon_event("login-session-start-failed", &why);
                }
            }
        }
    }
    spawn_daemon_detached(launcher).map(Started::Child)
}

/// What [`spawn_daemon_detached`] runs, for launchd to run instead.
fn login_launch(launcher: &DaemonLauncher) -> std::io::Result<LoginLaunch> {
    if let Some(dir) = launcher.stderr_log.as_ref().and_then(|p| p.parent()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut env: BTreeMap<OsString, OsString> = match &launcher.env {
        Some(env) => env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
        None => std::env::vars_os().collect(),
    };
    env.retain(|key, _| !shelbi_core::PROJECT_SCOPED_VARS.iter().any(|v| key == v));
    Ok(LoginLaunch {
        exe: launcher.exe.clone(),
        args: vec!["daemon".into()],
        env,
        stderr: launcher.stderr_log.clone(),
    })
}

/// Launch `<exe> daemon` as a detached background process in its own session,
/// so it outlives the launching client and a launching `ssh`/terminal does not
/// hang on its stdio.
fn spawn_daemon_detached(launcher: &DaemonLauncher) -> std::io::Result<DetachedChild> {
    let mut cmd = shelbi_core::platform::command(&launcher.exe);
    cmd.arg("daemon");
    // stdin and stdout are null; stderr goes to the launcher's log, if any.
    let mut how = platform::Detached::new();
    if let Some(path) = &launcher.stderr_log {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        how = how.stderr(std::fs::File::create(path)?);
    }
    if let Some(env) = &launcher.env {
        how = how.env(env.clone());
    }
    // The daemon serves every project: never hand it the launching pane's
    // project identity (it drops any it still finds at start, too).
    for key in shelbi_core::PROJECT_SCOPED_VARS {
        cmd.env_remove(key);
    }
    // Detach into a new session so a quitting client's process-group kill (and
    // the controlling terminal going away) never reaches the daemon (and, on
    // Windows, out of the launcher's job object where the job allows it, and
    // out of a Shelbi session's job when an agent's command starts it).
    platform::spawn_detached(&mut cmd, how)
}

/// Block until the hub socket answers or `deadline` elapses. `child` is the
/// daemon this call spawned, if any: its early exit ends the wait (see
/// [`ensure_daemon_running_with`]), and it is reaped either way so a
/// long-lived client never collects zombies.
fn wait_for_socket(
    mut child: Option<Started>,
    deadline: Duration,
) -> std::result::Result<(), DaemonStartError> {
    let start = Instant::now();
    let result = loop {
        if socket_answers() {
            break Ok(());
        }
        if let Some(c) = child.as_mut() {
            if let Some(status) = c.exited() {
                child = None;
                if !daemon_lock_held() && !socket_answers() {
                    break Err(DaemonStartError::Exited { status });
                }
            }
        }
        if start.elapsed() >= deadline {
            break Err(DaemonStartError::Timeout { after: deadline });
        }
        std::thread::sleep(POLL_SLICE);
    };
    if let Some(Started::Child(mut c)) = child {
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
    Stopped { pid: i32 },
    /// A daemon appears to be up, but this root's `shelbi.pid` doesn't identify
    /// a process that is safe to signal. Nothing was signalled; `reason` says
    /// why and what to fix.
    Refused { reason: String },
}

/// The pure decision [`stop_daemon`] makes before it sends any signal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StopDecision {
    Nothing,
    Signal(i32),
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
    record: Option<(i32, bool)>,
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
        if i32::try_from(answering).ok() != Some(pid) {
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

    // The pid this root recorded, verified above to still be that process.
    // (On Windows a "signal" terminates it outright; there is no drain.)
    let target = u32::try_from(pid).unwrap_or(0);
    let _ = platform::send_signal(target, platform::signal::SIGTERM);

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
                let _ = platform::send_signal(target, platform::signal::SIGKILL);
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
    use crate::test_lock::{SockGuard, LOCK};
    use shelbi_core::platform::ipc::UnixListener;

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
        assert!(
            platform::try_lock_file(&file, LockKind::Exclusive).unwrap(),
            "test must acquire the lock"
        );
        assert!(daemon_lock_held(), "a held lock must read as held");

        // Releasing it flips the answer back.
        platform::unlock_file(&file).unwrap();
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

    #[cfg(unix)] // spawns a `#!/bin/sh` stub as the daemon exe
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

    #[cfg(unix)] // spawns a `#!/bin/sh` stub as the daemon exe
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

    /// A client's view of the login session, launching like the real one does:
    /// not as this process's child.
    #[cfg(unix)]
    struct FakeSession {
        manager: SessionManager,
        user_at_screen: bool,
        refuses: bool,
        launched: std::cell::RefCell<Vec<LoginLaunch>>,
    }

    #[cfg(unix)]
    impl FakeSession {
        fn new(manager: SessionManager, user_at_screen: bool) -> Self {
            Self { manager, user_at_screen, refuses: false, launched: Default::default() }
        }
        fn over_ssh(user_at_screen: bool) -> Self {
            Self::new(SessionManager::Other("Background".into()), user_at_screen)
        }
        fn launches(&self) -> usize {
            self.launched.borrow().len()
        }
    }

    #[cfg(unix)]
    impl LoginSession for FakeSession {
        fn manager(&self) -> SessionManager {
            self.manager.clone()
        }
        fn user_at_screen(&self) -> bool {
            self.user_at_screen
        }
        fn launch(&self, what: &LoginLaunch) -> std::result::Result<Launched, String> {
            self.launched.borrow_mut().push(what.clone());
            if self.refuses {
                return Err("launchctl bootstrap: Bootstrap failed: 5: Input/output error".into());
            }
            let mut child = std::process::Command::new(&what.exe)
                .args(&what.args)
                .stderr(std::fs::File::create(what.stderr.as_ref().unwrap()).unwrap())
                .spawn()
                .map_err(|e| e.to_string())?;
            let launched = Launched { pid: child.id() };
            let _ = child.wait();
            Ok(launched)
        }
    }

    /// Runs a "daemon" that exits at once from `session`; whether it was
    /// launched in the login session, and the start's error.
    #[cfg(unix)]
    fn start_from(tag: &str, session: &FakeSession) -> (usize, String, String) {
        let (launcher, log) = script_launcher(tag, "echo ran >&2; exit 3");
        let _ = std::fs::remove_file(&log);
        let err =
            ensure_daemon_running_in(&launcher, Duration::from_secs(20), Some(session)).unwrap_err();
        assert!(matches!(err, DaemonStartError::Exited { .. }), "fails fast: {err:?}");
        let ran = std::fs::read_to_string(&log).unwrap_or_default();
        (session.launches(), err.to_string(), ran.trim().to_string())
    }

    #[cfg(unix)] // spawns a `#!/bin/sh` stub as the daemon exe
    #[test]
    fn a_daemon_started_over_ssh_goes_to_the_login_session() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("viassh");
        let ssh = FakeSession::over_ssh(true);
        let (launches, err, ran) = start_from("viassh", &ssh);
        assert_eq!((launches, ran.as_str()), (1, "ran"));
        assert!(err.contains("login session"), "{err}");
        let what = &ssh.launched.borrow()[0];
        assert_eq!(what.args, ["daemon"]);
        for key in shelbi_core::PROJECT_SCOPED_VARS {
            assert!(!what.env.contains_key(std::ffi::OsStr::new(key)), "{key}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_daemon_starts_in_place_at_the_screen_and_when_nobody_is_there() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("inplace");
        for session in [FakeSession::new(SessionManager::Aqua, true), FakeSession::over_ssh(false)] {
            let (launches, err, ran) = start_from("inplace", &session);
            assert_eq!((launches, ran.as_str()), (0, "ran"), "a child of this process");
            assert!(err.contains('3'), "with a status to report: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_login_session_start_falls_back_and_records_why() {
        let _l = LOCK.lock().unwrap();
        let _g = SockGuard::new("refused");
        let _home = HomeVar::set("refused");
        let mut ssh = FakeSession::over_ssh(true);
        ssh.refuses = true;
        let (launches, _, ran) = start_from("refused", &ssh);
        assert_eq!((launches, ran.as_str()), (1, "ran"), "then started here");
        let log = std::fs::read_to_string(crate::root().unwrap().join("events.log")).unwrap();
        assert!(
            log.contains("login-session-start-failed") && log.contains("Input/output_error"),
            "{log}"
        );
    }

    /// `SHELBI_HOME` in a temp directory, for a test that writes events.
    #[cfg(unix)]
    struct HomeVar(Option<OsString>, PathBuf);
    #[cfg(unix)]
    impl HomeVar {
        fn set(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("shb-dl-home-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let prev = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &dir);
            Self(prev, dir)
        }
    }
    #[cfg(unix)]
    impl Drop for HomeVar {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn a_client_replaces_only_a_stranded_daemon_it_can_improve_on() {
        use OutsideCause::*;
        use RecoveryState::*;
        let ssh = SessionManager::Other("Background".into());
        let marker = |cause, recovery| SessionLostRecord {
            cause: Some(cause),
            daemon_pid: Some(7),
            ..SessionLostRecord::now("r", recovery)
        };
        let is = |cause, recovery, manager: &SessionManager| {
            is_stranded(&marker(cause, recovery), Some(7), manager)
        };
        // The user logged back in and opened Shelbi, at the screen or over SSH.
        assert!(is(LoggedOut, GaveUp, &SessionManager::Aqua));
        assert!(is(LoggedOut, NotAttempted, &SessionManager::Aqua));
        assert!(is(LoggedOut, GaveUp, &ssh));
        // Started over SSH and couldn't move: only the login session is better.
        assert!(is(StartedOutside, GaveUp, &SessionManager::Aqua));
        assert!(!is(StartedOutside, GaveUp, &ssh));
        // Moving, or about to.
        assert!(!is(LoggedOut, Attempted, &SessionManager::Aqua));
        assert!(!is(StartedOutside, NotAttempted, &SessionManager::Aqua));
        // From a session that is gone itself there is nothing to offer.
        assert!(!is(LoggedOut, GaveUp, &SessionManager::Unreadable));
        // The marker is about another daemon, or names none (an older one wrote it).
        let stranded = marker(LoggedOut, GaveUp);
        assert!(!is_stranded(&stranded, Some(8), &SessionManager::Aqua));
        assert!(!is_stranded(&stranded, None, &SessionManager::Aqua));
        let unnamed = SessionLostRecord { daemon_pid: None, ..stranded };
        assert!(!is_stranded(&unnamed, Some(7), &SessionManager::Aqua));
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

    #[cfg(unix)] // spawns a `#!/bin/sh` stub as the daemon exe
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
