//! Keeps the hub daemon in the macOS login session at the screen, or says why it
//! isn't there.
//!
//! Everything the daemon starts inherits its session, so a daemon outside the
//! login session starts broken or half-working agents and nothing notices. It
//! gets there in two ways ([`shelbi_state::OutsideCause`]):
//!
//! * **Logged out.** The user logged out and back in (or the window server
//!   restarted after a crash or update) and the daemon kept running as an
//!   orphan. DNS, user lookups and the SSH agent are gone for everything it
//!   starts.
//! * **Started outside.** It was started over SSH and its launcher couldn't put
//!   it in the login session (see `shelbi_state::daemon_lifecycle`, which
//!   normally does), or someone ran `shelbi daemon` there by hand. Its session
//!   is live, only not the one with the keychain and the SSH agent.
//!
//! This module runs a background monitor inside the daemon that:
//!
//! 1. **Detects** it, using the decision in [`shelbi_core::session_health`]
//!    (decisive signal: `launchctl managername` isn't `Aqua`; DNS and
//!    `SSH_AUTH_SOCK` are corroborating only, so a brief network outage is never
//!    mistaken for a session loss). A daemon that was in the login session has to
//!    read lost several times in a row. One that never was is told so by launchd
//!    and acts on the first reading.
//! 2. **Moves** by starting a successor in the login session
//!    ([`shelbi_core::login_session`], a one-shot launchd job that needs no
//!    root): `<self> daemon run --takeover`. The detached session processes
//!    survive a daemon re-exec, so running work is not killed. This daemon then
//!    stands down, holding the bind lock through its drain, and the successor
//!    waits for that lock (see `serve::run_takeover`) instead of losing to it.
//! 3. **Waits** when nobody is logged in at the screen. There is nothing to move
//!    to yet; the move happens once someone is.
//! 4. **Stops spawning** new sessions ([`shelbi_orchestrator::session_guard`])
//!    while its session is gone or it is moving, and **warns** via the marker,
//!    which the TUI and desktop banners, `shelbi status`, and `shelbi doctor` read.
//!
//! A daemon whose session is gone usually can't reach launchd either, so its own
//! move fails and it gives up. The next client that opens Shelbi from a live
//! session replaces it (`shelbi_state::ensure_daemon_running`).
//!
//! ## One owner, across daemon generations
//!
//! [`monitor::SessionLostState`] is the only writer of the marker, the spawn gate
//! and the lifecycle events, and moves them together. The marker carries the
//! lifecycle across a re-exec, so a daemon that finds one settles it instead of
//! trusting it:
//!
//! ```text
//!              declared; warn-only, or nobody at the screen
//!   healthy ───────────────────────► not-attempted ◄─────────────┐
//!      │                                  │ re-exec mode and     │ nobody at
//!      │ declared, re-exec                ▼ someone at the screen│ the screen
//!      └────────────────────────────► attempted ──────► gave-up ─┘
//!                                         launch failed, successor could not
//!                                         serve, or successor still outside
//!
//!   any marker ──► healthy, on a healthy reading (marker cleared, gate open)
//! ```
//!
//! There is one attempt per login: only the screen having been empty since earns
//! another, so a move that can't work doesn't loop.
//!
//! ## Platform gating and tests
//!
//! A lost *GUI* login session is a macOS-only concern, so the monitor only runs
//! on macOS, against the default installed root ([`imp::session_health_enabled`],
//! mirroring [`super::lifecycle`]'s `should_retire_units` gate), and never under
//! an explicit `--root`/`$SHELBI_ROOT`/`$SHELBI_HOME`. So an ordinary `cargo test`
//! or integration daemon never runs it, never shells `launchctl`, and never blocks
//! its own spawns. That gate is at run time so every OS builds the same code.
//!
//! The decision core ([`monitor`]) is unit tested with injected probe + recovery
//! fakes. The handoff itself takes real processes, so
//! `tests/session_lost_takeover.rs` sets [`imp::TEST_PROBE_FILE_ENV`], which turns
//! the monitor on under a temp root, reads the probe from a file, and launches the
//! successor directly rather than through launchd. The fixture's `real` answer
//! keeps the real probe and launchd under a temp root, for checking on a Mac.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Spawn the session-health monitor. A no-op on non-macOS, when disabled, or under
/// a non-default root (tests). `sock` is the hub socket, used to wake the accept
/// loop when recovery re-execs and this daemon must stand down.
pub(super) fn spawn_session_health_monitor(stop: Arc<AtomicBool>, sock: PathBuf) {
    imp::spawn(stop, sock);
}

/// A `--takeover` successor could not come up. Closes out the attempt that
/// launched it, since no daemon of this generation will. A marker that has moved
/// on (another daemon won the lock and already settled it) is left alone.
pub(super) fn takeover_failed(why: &str) {
    let mut state = monitor::SessionLostState::load();
    if state.recovery() == Some(shelbi_state::RecoveryState::Attempted) {
        state.apply(monitor::SessionLostEvent::RecoveryFailed {
            detail: &format!("successor could not serve: {why}"),
        });
    }
}

/// The platform-agnostic detection + recovery decision core. The OS-specific bits
/// (how we probe, how we re-exec) arrive through the [`SessionProbe`] and
/// [`SessionRecovery`] seams.
mod monitor {
    use shelbi_core::login_session::SessionManager;
    use shelbi_core::session_health::{
        classify, SessionHealthTracker, SessionProbe, SessionReading, TickVerdict,
    };
    use shelbi_orchestrator::session_guard;
    use shelbi_state::{OutsideCause, RecoveryState, SessionLostRecord};

    /// What to do when the session is declared lost.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum RecoveryMode {
        /// Re-exec the daemon into the live GUI session (the default).
        Reexec,
        /// Only warn, and leave recovery to the operator.
        WarnOnly,
    }

    /// The recovery action seam: re-exec the daemon inside the current GUI login
    /// session. Behind a trait so unit tests never invoke the real `launchctl`.
    pub(crate) trait SessionRecovery {
        /// Launch a fresh daemon inside the live GUI session. `Ok(())` means the
        /// re-exec was started (the caller then shuts this orphaned daemon down
        /// so the new one can take the socket); `Err` carries a short reason.
        fn reexec_in_gui_session(&self) -> std::result::Result<(), String>;
    }

    /// Something that moves the lost-session lifecycle.
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum SessionLostEvent<'a> {
        /// Declared outside, with no marker from before.
        Detected { reason: &'a str, cause: OutsideCause, nobody_at_screen: bool },
        /// What this daemon's own reading says about a marker that exists.
        Observed { cause: OutsideCause, nobody_at_screen: bool },
        /// About to launch a re-exec.
        RecoveryStarting,
        /// The re-exec launched.
        RecoveryLaunched,
        /// The re-exec could not be launched, or its successor could not serve.
        RecoveryFailed { detail: &'a str },
        /// A daemon that found an attempt on the marker confirmed it is still lost.
        StillLost { reason: &'a str },
        /// A healthy reading.
        Recovered,
    }

    /// The single owner of the lost-session lifecycle: the durable marker, the
    /// spawn gate and the events only change here, together.
    ///
    /// Memory is the truth for this daemon. A marker write that fails is retried
    /// by [`Self::retry_sync`], so a full disk delays the banner rather than
    /// forgetting the state.
    pub(crate) struct SessionLostState {
        record: Option<SessionLostRecord>,
        /// `record` has not reached disk yet.
        unsynced: bool,
    }

    impl SessionLostState {
        /// Adopt the marker a predecessor left, closing the gate to match it.
        pub(crate) fn load() -> Self {
            let mut record = shelbi_state::read_session_lost();
            if let Some(r) = record.as_mut() {
                session_guard::block_spawning();
                // Written by a version that could only move with root's help.
                // Its giving up says nothing about this one's chances.
                if r.cause.is_none() && r.recovery == RecoveryState::GaveUp {
                    r.recovery = RecoveryState::NotAttempted;
                }
            }
            Self {
                record,
                unsynced: false,
            }
        }

        /// Where recovery stands, or `None` when the session is healthy.
        pub(crate) fn recovery(&self) -> Option<RecoveryState> {
            self.record.as_ref().map(|r| r.recovery)
        }

        pub(crate) fn is_lost(&self) -> bool {
            self.record.is_some()
        }

        /// Apply `event`. Returns whether the marker on disk reflects the result,
        /// which a caller about to do something the marker must guard (a re-exec)
        /// has to check.
        pub(crate) fn apply(&mut self, event: SessionLostEvent<'_>) -> bool {
            match event {
                SessionLostEvent::Detected { reason, cause, nobody_at_screen } => {
                    let action = match cause {
                        OutsideCause::LoggedOut => "session-lost",
                        OutsideCause::StartedOutside => "session-outside",
                    };
                    Self::log(action, reason);
                    self.record = Some(SessionLostRecord::now(reason, RecoveryState::NotAttempted));
                    self.observed(cause, nobody_at_screen);
                    self.sync()
                }
                SessionLostEvent::Observed { cause, nobody_at_screen } => {
                    if self.observed(cause, nobody_at_screen) {
                        self.sync()
                    } else {
                        !self.unsynced
                    }
                }
                SessionLostEvent::RecoveryStarting => self.set_recovery(RecoveryState::Attempted),
                SessionLostEvent::RecoveryLaunched => {
                    Self::log("session-recovery-attempting", &self.reason());
                    !self.unsynced
                }
                SessionLostEvent::RecoveryFailed { detail } => {
                    Self::log("session-recovery-failed", detail);
                    if let Some(record) = self.record.as_mut() {
                        record.failure = Some(detail.to_string());
                    }
                    self.set_recovery(RecoveryState::GaveUp)
                }
                SessionLostEvent::StillLost { reason } => {
                    Self::log("session-recovery-gave-up", reason);
                    self.set_recovery(RecoveryState::GaveUp)
                }
                SessionLostEvent::Recovered => self.recover(),
            }
        }

        /// Clear the marker and open the gate. A clear that fails changes nothing,
        /// so the banner and the gate can't disagree: the next healthy reading
        /// tries again.
        fn recover(&mut self) -> bool {
            if shelbi_state::clear_session_lost().is_err() {
                return false;
            }
            self.record = None;
            self.unsynced = false;
            session_guard::allow_spawning();
            Self::log("session-recovered", "manager=aqua");
            true
        }

        /// Retry a marker write that failed earlier.
        pub(crate) fn retry_sync(&mut self) {
            if self.unsynced {
                self.sync();
            }
        }

        fn set_recovery(&mut self, recovery: RecoveryState) -> bool {
            if let Some(record) = self.record.as_mut() {
                record.recovery = recovery;
            }
            self.sync()
        }

        /// Fold this daemon's own reading into the record. Returns whether
        /// anything changed.
        fn observed(&mut self, cause: OutsideCause, nobody_at_screen: bool) -> bool {
            let Some(record) = self.record.as_mut() else {
                return false;
            };
            let before = record.clone();
            record.cause = Some(cause);
            record.nobody_at_screen = nobody_at_screen;
            record.daemon_pid = Some(std::process::id());
            if nobody_at_screen {
                // Whatever was tried, it was for a login that has ended.
                record.recovery = RecoveryState::NotAttempted;
                record.failure = None;
            }
            *record != before
        }

        /// Write the marker, and put the spawn gate where it says.
        fn sync(&mut self) -> bool {
            match &self.record {
                Some(r) if r.blocks_agents() => session_guard::block_spawning(),
                Some(_) => session_guard::allow_spawning(),
                None => {}
            }
            let written = self
                .record
                .as_ref()
                .is_none_or(|r| shelbi_state::write_session_lost(r).is_ok());
            self.unsynced = !written;
            written
        }

        fn reason(&self) -> String {
            self.record.as_ref().map(|r| r.reason.clone()).unwrap_or_default()
        }

        /// Best-effort: an event that can't be appended must not change the state.
        fn log(action: &str, detail: &str) {
            let _ = shelbi_state::append_daemon_event(action, detail);
        }
    }

    /// Retire a marker no monitor in this daemon will ever settle (the monitor is
    /// disabled), so its banner can't stay up forever.
    pub(crate) fn retire_unowned_marker() {
        if shelbi_state::read_session_lost().is_some()
            && shelbi_state::clear_session_lost().is_ok()
        {
            let _ = shelbi_state::append_daemon_event("session-lost-marker-retired", "no-monitor");
        }
    }

    /// The monitor's core, generic over the probe + recovery seams so tests
    /// drive [`SessionHealthMonitor::tick`] with fakes.
    pub(crate) struct SessionHealthMonitor<P: SessionProbe, R: SessionRecovery> {
        probe: P,
        recovery: R,
        tracker: SessionHealthTracker,
        state: SessionLostState,
        mode: RecoveryMode,
        /// This daemon has been in the login session, so being outside it now
        /// means it was lost.
        was_inside: bool,
        /// A successor is waiting for this daemon to go; nothing more to decide.
        handed_over: bool,
        /// Called after a re-exec is launched, to shut this orphaned daemon down
        /// so the new one can bind the socket.
        shutdown: Box<dyn Fn() + Send>,
    }

    impl<P: SessionProbe, R: SessionRecovery> SessionHealthMonitor<P, R> {
        /// Build the monitor for a daemon that is starting up. Reconciles with any
        /// marker a predecessor left: the gate stays closed until this daemon has
        /// a verdict of its own, and the first healthy reading clears the marker.
        pub(crate) fn start(
            probe: P,
            recovery: R,
            threshold: u32,
            mode: RecoveryMode,
            shutdown: Box<dyn Fn() + Send>,
        ) -> Self {
            let state = SessionLostState::load();
            let mut tracker = SessionHealthTracker::new(threshold);
            if state.is_lost() {
                tracker.seed_declared_lost();
            }
            Self {
                probe,
                recovery,
                tracker,
                state,
                mode,
                was_inside: false,
                handed_over: false,
                shutdown,
            }
        }

        /// Run one probe → classify → debounce → act cycle.
        pub(crate) fn tick(&mut self) {
            if self.handed_over {
                return;
            }
            let reading = self.probe.read();
            match classify(&reading) {
                TickVerdict::Healthy => {
                    self.was_inside = true;
                    self.tracker.observe(TickVerdict::Healthy);
                    // Keyed off the state rather than the tracker's one-shot
                    // `Recovered`, so a clear that failed is retried on the next
                    // healthy reading.
                    if self.state.is_lost() {
                        self.state.apply(SessionLostEvent::Recovered);
                    }
                }
                TickVerdict::Lost { reason } => {
                    let cause = self.cause(&reading);
                    let verdict = TickVerdict::Lost { reason: reason.clone() };
                    match cause {
                        OutsideCause::StartedOutside => self.tracker.observe_certain(verdict),
                        OutsideCause::LoggedOut => self.tracker.observe(verdict),
                    };
                    if self.tracker.is_confirmed_lost() {
                        self.on_outside(&reason, cause, !reading.user_at_screen);
                    }
                }
            }
            self.state.retry_sync();
        }

        /// Why this daemon is outside. launchd naming its session means that one
        /// is live; if it was also never in the login session, nobody took it away.
        fn cause(&self, reading: &SessionReading) -> OutsideCause {
            match reading.manager {
                SessionManager::Other(_) if !self.was_inside => OutsideCause::StartedOutside,
                _ => OutsideCause::LoggedOut,
            }
        }

        /// This daemon is outside the login session, by its own readings. Runs on
        /// every such tick: someone may have logged in since the last one.
        fn on_outside(&mut self, reason: &str, cause: OutsideCause, nobody_at_screen: bool) {
            if self.state.is_lost() {
                self.state.apply(SessionLostEvent::Observed { cause, nobody_at_screen });
            } else {
                self.state.apply(SessionLostEvent::Detected { reason, cause, nobody_at_screen });
            }
            if nobody_at_screen {
                return;
            }
            match (self.state.recovery(), self.mode) {
                (Some(RecoveryState::NotAttempted), RecoveryMode::Reexec) => {
                    self.attempt_recovery();
                }
                // The attempt already happened and we're what it produced (or it
                // never produced anything). Re-execing again would loop.
                (Some(RecoveryState::Attempted), _) => {
                    self.state.apply(SessionLostEvent::StillLost { reason });
                }
                _ => {}
            }
        }

        fn attempt_recovery(&mut self) {
            // The durable attempt is what stops a successor re-execing again, so
            // a re-exec never runs without it.
            if !self.state.apply(SessionLostEvent::RecoveryStarting) {
                self.state.apply(SessionLostEvent::RecoveryFailed {
                    detail: "marker-write-failed",
                });
                return;
            }
            match self.recovery.reexec_in_gui_session() {
                Ok(()) => {
                    self.state.apply(SessionLostEvent::RecoveryLaunched);
                    self.handed_over = true;
                    // The successor is waiting on our bind lock.
                    (self.shutdown)();
                }
                Err(detail) => {
                    self.state
                        .apply(SessionLostEvent::RecoveryFailed { detail: &detail });
                }
            }
        }
    }
}

// --------------------------------------------------------------------------
// Production spawn + env/config plumbing
// --------------------------------------------------------------------------

/// Real plumbing: env-driven config, the launchd recovery, the hermetic
/// enablement gate, and the background spawn loop. The decision logic it drives
/// lives in the [`monitor`] module.
mod imp {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use shelbi_core::login_session::{self, LoginLaunch, SessionManager};
    use shelbi_core::session_health::{
        warn_only, RealSessionProbe, SessionProbe, SessionReading, DEFAULT_LOST_THRESHOLD,
        DISABLE_ENV,
    };

    use super::monitor::{self, RecoveryMode, SessionHealthMonitor, SessionRecovery};

    /// Default interval between session-health checks.
    const CHECK_INTERVAL: Duration = Duration::from_secs(30);
    /// Env override (ms) for the check interval, so tests drive the loop fast.
    const CHECK_INTERVAL_ENV: &str = "SHELBI_SESSION_HEALTH_INTERVAL_MS";
    /// Env override for the consecutive-lost threshold.
    const THRESHOLD_ENV: &str = "SHELBI_SESSION_HEALTH_THRESHOLD";
    /// Hostname resolved for the corroborating DNS signal; overridable.
    const DNS_HOST_ENV: &str = "SHELBI_SESSION_HEALTH_DNS_HOST";
    const DEFAULT_DNS_HOST: &str = "github.com";
    /// Test fixture: a file whose contents stand in for the probe. `lost` is a
    /// session that is gone, `ssh` one started over SSH, either followed by
    /// ` nobody` for an empty screen; anything else is healthy. Setting it runs
    /// the monitor under any root and on any OS, and launches the successor
    /// without launchd, so an integration test can drive a real re-exec between
    /// real daemons. A file that says `real` when the daemon starts only lifts
    /// the root gate: the probe and launchd are the real ones.
    pub(super) const TEST_PROBE_FILE_ENV: &str = "SHELBI_SESSION_HEALTH_TEST_PROBE_FILE";
    /// How long a launched successor is watched for an early exit. It waits on
    /// our bind lock for as long as we run, so exiting inside this window can only
    /// mean it never started: bad launchctl arguments, a binary that was replaced.
    const LAUNCH_SETTLE: Duration = Duration::from_millis(500);

    /// Where the session verdict comes from.
    enum LiveProbe {
        Real(RealSessionProbe),
        Fixture(PathBuf),
    }

    impl SessionProbe for LiveProbe {
        fn read(&self) -> SessionReading {
            match self {
                Self::Real(probe) => probe.read(),
                Self::Fixture(path) => {
                    fixture_reading(&std::fs::read_to_string(path).unwrap_or_default())
                }
            }
        }
    }

    fn fixture_reading(text: &str) -> SessionReading {
        let mut words = text.split_whitespace();
        let (manager, alive) = match words.next() {
            Some("lost") => (SessionManager::Unreadable, false),
            Some("ssh") => (SessionManager::Other("Background".into()), true),
            _ => return SessionReading::healthy(),
        };
        SessionReading {
            manager,
            user_at_screen: words.next() != Some("nobody"),
            dns_ok: alive,
            ssh_auth_sock_ok: false,
        }
    }

    /// The real recovery: `<self-exe> daemon run --takeover`, started by launchd
    /// in the login session at the screen rather than in this one.
    pub(super) struct RealSessionRecovery {
        /// Launch the successor right here instead (test fixture).
        pub(super) directly: bool,
    }

    const SUCCESSOR_ARGS: [&str; 3] = ["daemon", "run", "--takeover"];

    /// The successor as launchd is to run it. It gets this daemon's environment,
    /// less what belongs to the session being left ([`login_session::portable_env`]).
    pub(super) fn successor(exe: &Path) -> LoginLaunch {
        LoginLaunch {
            exe: exe.to_path_buf(),
            args: SUCCESSOR_ARGS.map(String::from).to_vec(),
            env: std::env::vars_os().collect(),
            stderr: None,
        }
    }

    impl SessionRecovery for RealSessionRecovery {
        fn reexec_in_gui_session(&self) -> std::result::Result<(), String> {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
            if self.directly {
                let mut cmd = Command::new(exe);
                cmd.args(SUCCESSOR_ARGS);
                return launch_detached(cmd, LAUNCH_SETTLE);
            }
            let launched = login_session::launch(&successor(&exe))?;
            settle(LAUNCH_SETTLE, || {
                (!launched.is_running()).then(|| "in the login session".to_string())
            })
        }
    }

    /// Spawn `cmd` detached in its own session (it has to outlive this daemon) and
    /// watch it for `settle`. An exit in that window fails the launch.
    pub(super) fn launch_detached(
        mut cmd: Command,
        settle: Duration,
    ) -> std::result::Result<(), String> {
        // Null stdio; its own session (setsid; a detached process group on Windows).
        let how = shelbi_core::platform::Detached::new();
        let mut child = shelbi_core::platform::spawn_detached(&mut cmd, how)
            .map_err(|e| format!("spawn failed: {e}"))?;
        self::settle(settle, || child.try_wait().ok().flatten().map(|s| s.to_string()))
    }

    /// Watch a launched successor for `window`; `exited` says how it ended.
    fn settle(
        window: Duration,
        mut exited: impl FnMut() -> Option<String>,
    ) -> std::result::Result<(), String> {
        let deadline = Instant::now() + window;
        while Instant::now() < deadline {
            if let Some(how) = exited() {
                return Err(format!("successor exited at launch: {how}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn duration_from_env_ms(key: &str, default: Duration) -> Duration {
        match std::env::var(key).ok().and_then(|v| v.parse::<u64>().ok()) {
            Some(ms) if ms > 0 => Duration::from_millis(ms),
            _ => default,
        }
    }

    fn threshold_from_env() -> u32 {
        std::env::var(THRESHOLD_ENV)
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_LOST_THRESHOLD)
    }

    fn recovery_mode_from_env() -> RecoveryMode {
        if warn_only() {
            RecoveryMode::WarnOnly
        } else {
            RecoveryMode::Reexec
        }
    }

    fn dns_host() -> String {
        std::env::var(DNS_HOST_ENV)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_DNS_HOST.to_string())
    }

    fn ssh_auth_sock() -> Option<PathBuf> {
        std::env::var_os("SSH_AUTH_SOCK")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    fn test_probe_file() -> Option<PathBuf> {
        std::env::var_os(TEST_PROBE_FILE_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// Whether the daemon may run the session-health monitor (and, on loss,
    /// shell `launchctl`). True only on macOS when the opt-out env is unset AND
    /// the daemon is running against the *default* installed root — so a
    /// `--root`/`$SHELBI_ROOT`/`$SHELBI_HOME` daemon (every test) is a hermetic
    /// no-op, exactly as `super::lifecycle::should_retire_units` gates the
    /// launchd-retire step. [`TEST_PROBE_FILE_ENV`] opts a test daemon back in.
    pub(super) fn session_health_enabled() -> bool {
        if std::env::var_os(DISABLE_ENV).is_some() {
            return false;
        }
        if test_probe_file().is_some() {
            return true;
        }
        cfg!(target_os = "macos")
            && matches!(
                shelbi_state::resolve_root(),
                Ok((
                    _,
                    shelbi_state::RootSource::CompileTime | shelbi_state::RootSource::HomeFallback
                ))
            )
    }

    /// Spawn the monitor loop. See [`super::spawn_session_health_monitor`].
    pub(super) fn spawn(stop: Arc<AtomicBool>, sock: PathBuf) {
        if !session_health_enabled() {
            monitor::retire_unowned_marker();
            return;
        }
        let interval = duration_from_env_ms(CHECK_INTERVAL_ENV, CHECK_INTERVAL);
        let fixture = test_probe_file()
            .filter(|path| std::fs::read_to_string(path).map_or(true, |t| t.trim() != "real"));
        let recovery = RealSessionRecovery {
            directly: fixture.is_some(),
        };
        let probe = match fixture {
            Some(path) => LiveProbe::Fixture(path),
            None => LiveProbe::Real(RealSessionProbe::new(dns_host(), ssh_auth_sock())),
        };
        let shutdown: Box<dyn Fn() + Send> = {
            let stop = stop.clone();
            Box::new(move || {
                stop.store(true, Ordering::SeqCst);
                let _ = shelbi_core::platform::ipc::UnixStream::connect(&sock);
            })
        };
        // Synchronous, so a predecessor's marker has closed the spawn gate before
        // the daemon's pollers start.
        let mut monitor = SessionHealthMonitor::start(
            probe,
            recovery,
            threshold_from_env(),
            recovery_mode_from_env(),
            shutdown,
        );

        std::thread::Builder::new()
            .name("shelbi-session-health".into())
            .spawn(move || {
                // Straight away: a predecessor's marker keeps the spawn gate
                // closed until it gets a verdict, and a daemon started outside
                // the login session should move before it starts anything.
                monitor.tick();
                // Recovery may have flipped the stop flag.
                while sleep_unless_stopped(&stop, interval) {
                    monitor.tick();
                }
            })
            .ok();
    }

    /// Sleep `total` in short slices, returning `false` early if `stop` is set.
    fn sleep_unless_stopped(stop: &Arc<AtomicBool>, total: Duration) -> bool {
        let slice = Duration::from_millis(250)
            .min(total)
            .max(Duration::from_millis(10));
        let mut waited = Duration::ZERO;
        while waited < total {
            if stop.load(Ordering::SeqCst) {
                return false;
            }
            std::thread::sleep(slice);
            waited += slice;
        }
        !stop.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::imp::{launch_detached, successor};
    use super::monitor::{
        retire_unowned_marker, RecoveryMode, SessionHealthMonitor, SessionRecovery,
    };
    use crate::commands::test_support::{EnvGuard, ENV_LOCK};
    use shelbi_core::login_session::SessionManager;
    use shelbi_core::session_health::{classify, SessionProbe, SessionReading, TickVerdict};
    use shelbi_orchestrator::session_guard;
    use shelbi_state::{OutsideCause, RecoveryState, SessionLostRecord};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// A probe returning a scripted sequence of readings (last one repeats).
    struct ScriptProbe {
        readings: Vec<SessionReading>,
        idx: std::cell::Cell<usize>,
    }
    impl ScriptProbe {
        fn new(readings: Vec<SessionReading>) -> Self {
            Self {
                readings,
                idx: std::cell::Cell::new(0),
            }
        }
    }
    impl SessionProbe for ScriptProbe {
        fn read(&self) -> SessionReading {
            let i = self.idx.get().min(self.readings.len() - 1);
            self.idx.set(self.idx.get() + 1);
            self.readings[i].clone()
        }
    }

    /// Records whether recovery was invoked and what to return.
    struct FakeRecovery {
        calls: Arc<AtomicUsize>,
        result: std::result::Result<(), String>,
    }
    impl SessionRecovery for FakeRecovery {
        fn reexec_in_gui_session(&self) -> std::result::Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    /// Isolate `SHELBI_HOME` so marker IO stays in a throwaway dir, holding the
    /// shared env lock. Also resets the process-global spawn gate on the way in
    /// and out so these tests don't leak into (or inherit from) others.
    struct MonitorHome {
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
        home: PathBuf,
    }
    impl MonitorHome {
        fn new(tag: &str) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let guard = EnvGuard::new(&["SHELBI_HOME"]);
            let home = std::env::temp_dir().join(format!(
                "shelbi-session-health-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&home).unwrap();
            guard.set("SHELBI_HOME", &home);
            session_guard::allow_spawning();
            Self {
                _guard: guard,
                _lock: lock,
                home,
            }
        }

        /// A marker path nothing can write to, replace, or remove.
        fn wedge_marker(&self) -> PathBuf {
            let path = shelbi_state::session_lost_path().unwrap();
            std::fs::create_dir_all(path.join("wedged")).unwrap();
            path
        }

        fn events(&self, action: &str) -> usize {
            let log = std::fs::read_to_string(self.home.join("events.log")).unwrap_or_default();
            log.lines()
                .filter(|l| l.contains(&format!(" daemon {action} ")))
                .count()
        }
    }
    impl Drop for MonitorHome {
        fn drop(&mut self) {
            session_guard::allow_spawning();
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// The session is gone; someone is logged in at the screen (again).
    fn lost() -> SessionReading {
        SessionReading {
            manager: SessionManager::Unreadable,
            user_at_screen: true,
            dns_ok: false,
            ssh_auth_sock_ok: false,
        }
    }

    /// Started over SSH: a live session, not the one at the screen.
    fn over_ssh() -> SessionReading {
        SessionReading {
            manager: SessionManager::Other("Background".into()),
            dns_ok: true,
            ..lost()
        }
    }

    fn nobody_there(reading: SessionReading) -> SessionReading {
        SessionReading { user_at_screen: false, ..reading }
    }

    fn marker(recovery: RecoveryState) {
        shelbi_state::write_session_lost(&SessionLostRecord {
            cause: Some(OutsideCause::LoggedOut),
            ..SessionLostRecord::now("launchctl-managername-not-aqua", recovery)
        })
        .unwrap();
    }

    fn on_disk() -> SessionLostRecord {
        shelbi_state::read_session_lost().expect("a marker")
    }

    fn recovery_on_disk() -> Option<RecoveryState> {
        shelbi_state::read_session_lost().map(|r| r.recovery)
    }

    /// A monitor over scripted readings, as a daemon starting now would build it.
    /// Returns it with its re-exec and shutdown counters.
    fn start_monitor(
        readings: Vec<SessionReading>,
        threshold: u32,
        mode: RecoveryMode,
        result: std::result::Result<(), String>,
    ) -> (
        SessionHealthMonitor<ScriptProbe, FakeRecovery>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let shut = Arc::new(AtomicUsize::new(0));
        let shut2 = shut.clone();
        let monitor = SessionHealthMonitor::start(
            ScriptProbe::new(readings),
            FakeRecovery {
                calls: calls.clone(),
                result,
            },
            threshold,
            mode,
            Box::new(move || {
                shut2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (monitor, calls, shut)
    }

    #[test]
    fn healthy_session_writes_no_marker_and_never_recovers() {
        let _home = MonitorHome::new("healthy");
        let (mut monitor, calls, _) =
            start_monitor(vec![SessionReading::healthy()], 2, RecoveryMode::Reexec, Ok(()));
        for _ in 0..5 {
            monitor.tick();
        }
        assert!(!shelbi_state::session_lost_active(), "no marker on a healthy session");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "recovery never invoked");
        assert!(!session_guard::spawning_blocked());
    }

    #[test]
    fn declared_loss_blocks_spawning_attempts_recovery_and_shuts_down() {
        let home = MonitorHome::new("reexec");
        let (mut monitor, calls, shut) =
            start_monitor(vec![lost()], 2, RecoveryMode::Reexec, Ok(()));
        // Below threshold: nothing yet.
        monitor.tick();
        assert!(!shelbi_state::session_lost_active());
        // Crosses threshold: marker + gate + recovery + shutdown.
        monitor.tick();
        assert!(session_guard::spawning_blocked());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "recovery invoked once");
        assert_eq!(shut.load(Ordering::SeqCst), 1, "shutdown invoked after re-exec");
        assert_eq!(recovery_on_disk(), Some(RecoveryState::Attempted));
        assert_eq!(home.events("session-lost"), 1);
        assert_eq!(home.events("session-recovery-attempting"), 1);
    }

    #[test]
    fn warn_only_mode_never_re_execs() {
        let _home = MonitorHome::new("warn");
        let (mut monitor, calls, _) =
            start_monitor(vec![lost()], 1, RecoveryMode::WarnOnly, Ok(()));
        monitor.tick();
        assert!(session_guard::spawning_blocked());
        assert_eq!(calls.load(Ordering::SeqCst), 0, "warn-only never re-execs");
        assert_eq!(recovery_on_disk(), Some(RecoveryState::NotAttempted));
    }

    #[test]
    fn failed_recovery_records_gave_up_and_keeps_warning() {
        let home = MonitorHome::new("failed");
        let (mut monitor, calls, shut) = start_monitor(
            vec![lost()],
            1,
            RecoveryMode::Reexec,
            Err("launchctl bootstrap: Bootstrap failed: 141: Reentrancy avoided".into()),
        );
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(shut.load(Ordering::SeqCst), 0, "this daemon keeps serving");
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp), "failed re-exec → gave up");
        assert_eq!(home.events("session-recovery-failed"), 1);
        assert!(session_guard::spawning_blocked());
        let why = "launchctl bootstrap: Bootstrap failed: 141: Reentrancy avoided";
        assert_eq!(on_disk().failure.as_deref(), Some(why), "launchctl's own words");
        let log = std::fs::read_to_string(home.home.join("events.log")).unwrap();
        assert!(log.contains(&why.replace(' ', "_")), "{log}");
    }

    #[test]
    fn started_over_ssh_moves_on_the_first_reading() {
        let home = MonitorHome::new("viassh");
        let (mut monitor, calls, shut) =
            start_monitor(vec![over_ssh()], 3, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "nothing to debounce");
        assert_eq!(shut.load(Ordering::SeqCst), 1);
        assert_eq!(on_disk().cause, Some(OutsideCause::StartedOutside));
        assert_eq!(recovery_on_disk(), Some(RecoveryState::Attempted));
        assert!(session_guard::spawning_blocked(), "agents wait out the move");
        assert_eq!(home.events("session-outside"), 1);
        assert_eq!(home.events("session-lost"), 0, "nobody logged out");
        // Its last moments, draining: the successor's business now.
        monitor.tick();
        assert_eq!(recovery_on_disk(), Some(RecoveryState::Attempted));
    }

    #[test]
    fn started_over_ssh_and_unable_to_move_still_runs_agents() {
        let _home = MonitorHome::new("sshstays");
        let (mut monitor, calls, shut) =
            start_monitor(vec![over_ssh()], 3, RecoveryMode::Reexec, Err("refused".into()));
        monitor.tick();
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one attempt");
        assert_eq!(shut.load(Ordering::SeqCst), 0);
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp));
        assert!(!session_guard::spawning_blocked(), "its session is live");
        assert!(!on_disk().banner().contains("logged out"));
        assert_eq!(on_disk().daemon_pid, Some(std::process::id()));
    }

    #[test]
    fn with_nobody_at_the_screen_it_works_and_waits_for_a_login() {
        let _home = MonitorHome::new("nobody");
        let away = nobody_there(over_ssh());
        let (mut monitor, calls, _) = start_monitor(
            vec![away.clone(), away, over_ssh()],
            3,
            RecoveryMode::Reexec,
            Ok(()),
        );
        monitor.tick();
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 0, "nowhere to move to");
        assert!(on_disk().nobody_at_screen);
        assert!(!session_guard::spawning_blocked(), "agents work as far as SSH goes");
        // Someone logs in.
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!on_disk().nobody_at_screen);
    }

    #[test]
    fn a_logout_waits_for_the_login_and_earns_a_fresh_attempt_then() {
        let _home = MonitorHome::new("relogin");
        let (mut monitor, calls, _) = start_monitor(
            vec![SessionReading::healthy(), nobody_there(lost()), nobody_there(lost()), lost()],
            2,
            RecoveryMode::Reexec,
            Ok(()),
        );
        for _ in 0..3 {
            monitor.tick();
        }
        assert_eq!(on_disk().cause, Some(OutsideCause::LoggedOut));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "logged out, not back in yet");
        assert!(session_guard::spawning_blocked(), "its session is gone");
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "logged back in");
    }

    #[test]
    fn having_been_inside_makes_any_other_session_a_logout() {
        let _home = MonitorHome::new("wasinside");
        let (mut monitor, calls, _) = start_monitor(
            vec![SessionReading::healthy(), over_ssh()],
            2,
            RecoveryMode::Reexec,
            Ok(()),
        );
        monitor.tick();
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 0, "still debounced");
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(on_disk().cause, Some(OutsideCause::LoggedOut));
    }

    #[test]
    fn a_daemon_restarted_over_ssh_after_a_logout_reports_its_own_cause() {
        let _home = MonitorHome::new("restarted");
        marker(RecoveryState::GaveUp);
        let (mut monitor, _, _) =
            start_monitor(vec![nobody_there(over_ssh())], 3, RecoveryMode::Reexec, Ok(()));
        assert!(session_guard::spawning_blocked(), "closed until a verdict");
        monitor.tick();
        assert_eq!(on_disk().cause, Some(OutsideCause::StartedOutside));
        assert!(!session_guard::spawning_blocked(), "this one's session is live");
    }

    #[test]
    fn a_marker_an_older_version_gave_up_on_gets_a_try_this_way() {
        let _home = MonitorHome::new("older");
        shelbi_state::write_session_lost(&SessionLostRecord::now("old", RecoveryState::GaveUp))
            .unwrap();
        let (mut monitor, calls, _) =
            start_monitor(vec![over_ssh()], 3, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_successor_still_lost_escalates_the_attempt_to_gave_up() {
        let home = MonitorHome::new("escalate");
        // What the predecessor left behind on its way out.
        marker(RecoveryState::Attempted);
        let detected_at = shelbi_state::read_session_lost().unwrap().detected_at;

        let (mut monitor, calls, shut) =
            start_monitor(vec![lost()], 2, RecoveryMode::Reexec, Ok(()));
        assert!(session_guard::spawning_blocked(), "gate closed from the start");

        monitor.tick();
        assert_eq!(recovery_on_disk(), Some(RecoveryState::Attempted), "still debouncing");
        monitor.tick();
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp));
        monitor.tick();

        assert_eq!(calls.load(Ordering::SeqCst), 0, "must not re-exec again");
        assert_eq!(shut.load(Ordering::SeqCst), 0, "keeps serving, warn-only");
        assert_eq!(home.events("session-recovery-gave-up"), 1, "escalates once");
        assert_eq!(home.events("session-lost"), 0, "not a new loss");
        assert!(session_guard::spawning_blocked());
        assert_eq!(
            shelbi_state::read_session_lost().unwrap().detected_at,
            detected_at,
            "still the same loss"
        );
    }

    #[test]
    fn a_gave_up_marker_stays_gave_up_and_never_re_execs() {
        let home = MonitorHome::new("gaveup");
        marker(RecoveryState::GaveUp);
        let (mut monitor, calls, _) = start_monitor(vec![lost()], 1, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp));
        assert_eq!(home.events("session-recovery-gave-up"), 0, "nothing new to report");
        assert!(session_guard::spawning_blocked());
    }

    #[test]
    fn a_warn_only_marker_still_gets_its_recovery_attempt_in_reexec_mode() {
        let _home = MonitorHome::new("upgrade");
        marker(RecoveryState::NotAttempted);
        let (mut monitor, calls, shut) =
            start_monitor(vec![lost()], 1, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "nothing tried yet, so try");
        assert_eq!(shut.load(Ordering::SeqCst), 1);
        assert_eq!(recovery_on_disk(), Some(RecoveryState::Attempted));
    }

    #[test]
    fn a_warn_only_marker_stays_put_in_warn_only_mode() {
        let _home = MonitorHome::new("stayswarn");
        marker(RecoveryState::NotAttempted);
        let (mut monitor, calls, _) =
            start_monitor(vec![lost()], 1, RecoveryMode::WarnOnly, Ok(()));
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(recovery_on_disk(), Some(RecoveryState::NotAttempted));
    }

    #[test]
    fn every_marker_is_cleared_by_a_healthy_first_reading() {
        for recovery in [
            RecoveryState::NotAttempted,
            RecoveryState::Attempted,
            RecoveryState::GaveUp,
        ] {
            let home = MonitorHome::new("recovered");
            marker(recovery);
            let (mut monitor, calls, _) = start_monitor(
                vec![SessionReading::healthy()],
                2,
                RecoveryMode::Reexec,
                Ok(()),
            );
            assert!(session_guard::spawning_blocked(), "closed until a verdict");
            monitor.tick();
            assert!(!shelbi_state::session_lost_active(), "marker cleared on recovery");
            assert!(!session_guard::spawning_blocked(), "gate reopened");
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(home.events("session-recovered"), 1);
        }
    }

    #[test]
    fn an_attempt_it_cannot_record_is_never_launched() {
        let home = MonitorHome::new("unrecorded");
        let wedged = home.wedge_marker();
        let (mut monitor, calls, shut) =
            start_monitor(vec![lost()], 1, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        assert_eq!(calls.load(Ordering::SeqCst), 0, "a successor could loop without the marker");
        assert_eq!(shut.load(Ordering::SeqCst), 0);
        assert!(session_guard::spawning_blocked(), "the gate doesn't depend on the disk");
        assert_eq!(home.events("session-recovery-failed"), 1);

        // Once the disk is back the warning lands, without another attempt.
        std::fs::remove_dir_all(&wedged).unwrap();
        monitor.tick();
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_clear_that_fails_keeps_marker_and_gate_in_step_until_it_lands() {
        let home = MonitorHome::new("clearfail");
        marker(RecoveryState::Attempted);
        let (mut monitor, _, _) = start_monitor(
            vec![SessionReading::healthy()],
            2,
            RecoveryMode::Reexec,
            Ok(()),
        );
        std::fs::remove_file(shelbi_state::session_lost_path().unwrap()).unwrap();
        let wedged = home.wedge_marker();

        monitor.tick();
        assert!(session_guard::spawning_blocked(), "still reports lost, so still gated");
        assert_eq!(home.events("session-recovered"), 0);

        std::fs::remove_dir_all(&wedged).unwrap();
        monitor.tick();
        assert!(!session_guard::spawning_blocked());
        assert_eq!(home.events("session-recovered"), 1);
    }

    #[test]
    fn a_failed_takeover_gives_up_an_attempt_and_leaves_anything_else() {
        let home = MonitorHome::new("takeover");
        marker(RecoveryState::Attempted);
        super::takeover_failed("lock is held");
        assert_eq!(recovery_on_disk(), Some(RecoveryState::GaveUp));
        assert!(on_disk().failure.unwrap().contains("lock is held"));
        assert_eq!(home.events("session-recovery-failed"), 1);

        // Another daemon got there first and settled it: nothing to resurrect.
        shelbi_state::clear_session_lost().unwrap();
        super::takeover_failed("lock is held");
        assert_eq!(recovery_on_disk(), None);
    }

    #[test]
    fn a_marker_no_monitor_will_settle_is_retired() {
        let home = MonitorHome::new("retire");
        marker(RecoveryState::NotAttempted);
        retire_unowned_marker();
        assert_eq!(recovery_on_disk(), None);
        assert_eq!(home.events("session-lost-marker-retired"), 1);
        // Nothing left to retire, nothing to report.
        retire_unowned_marker();
        assert_eq!(home.events("session-lost-marker-retired"), 1);
    }

    #[test]
    fn the_successor_is_this_binary_as_a_takeover() {
        let what = successor(Path::new("/x/shelbi"));
        assert_eq!(what.exe, Path::new("/x/shelbi"));
        assert_eq!(what.args, ["daemon", "run", "--takeover"]);
    }

    #[test]
    fn a_successor_that_dies_at_launch_fails_the_launch() {
        let dies = shelbi_core::platform::sh_command("exit 3");
        let err = launch_detached(dies, Duration::from_secs(10)).unwrap_err();
        assert!(err.contains("exited at launch"), "{err}");

        let waits = shelbi_core::platform::sh_command("sleep 1");
        launch_detached(waits, Duration::from_millis(100)).expect("still running is a launch");

        let err = launch_detached(Command::new("/nonexistent/shelbi"), Duration::ZERO).unwrap_err();
        assert!(err.contains("spawn failed"), "{err}");
    }

    #[test]
    fn classify_is_healthy_when_only_dns_is_down() {
        // A sanity cross-check that a network blip (dns down, still Aqua) never
        // drives the monitor to declare loss.
        let _home = MonitorHome::new("blip");
        let reading = SessionReading {
            manager: SessionManager::Aqua,
            user_at_screen: true,
            dns_ok: false,
            ssh_auth_sock_ok: true,
        };
        assert_eq!(classify(&reading), TickVerdict::Healthy);
        let (mut monitor, _, _) = start_monitor(vec![reading], 1, RecoveryMode::Reexec, Ok(()));
        monitor.tick();
        assert!(!shelbi_state::session_lost_active());
    }
}
