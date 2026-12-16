//! Install Shelbi and Update Shelbi on another machine, from the two places a
//! connection finds it missing or old: the Connect dialog (both clients) and
//! the desktop's machine screen.
//!
//! [`SetupFlow`] is the checklist: what's done, what's running, what failed
//! and what the buttons do. [`HostSetup`] runs it: it calls a
//! [`HostInstaller`] off the UI thread, folds its steps in, and tells the
//! client when to draw again. The live installer is
//! `shelbi_orchestrator::host_setup` (this crate can't depend on it), over the
//! same `ssh` connection the connect steps use ([`super::ssh`]).
//!
//! - **Consent.** Nothing here starts by itself: a client makes a
//!   [`HostSetup`] only for a press of Install Shelbi or Update Shelbi.
//! - **Only the managed copy is updated.** Update is offered when the host runs
//!   `~/.shelbi/bin/shelbi` and it's older ([`update_for`]). A `shelbi` someone
//!   installed another way is theirs to update.
//! - **Repeating is safe.** The far script puts the new binary in place with
//!   one rename after checking it runs, so a cancel or a dropped connection
//!   leaves the old one or the new one, never half of either.
//! - **The far daemon.** An update restarts it only while nothing is in progress
//!   on that machine, from any project or hub. Otherwise the update is done and
//!   the flow waits in [`Phase::Restart`], its button off until the machine is
//!   idle. It never restarts by itself then: the person presses it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::remote_window::bare_host;
use crate::settings::machine_check::StageState;

pub const INSTALL_LABEL: &str = "Install Shelbi";
pub const UPDATE_LABEL: &str = "Update Shelbi";
pub const CANCEL_LABEL: &str = "Cancel";
pub const TRY_AGAIN_LABEL: &str = "Try Again";
pub const COPY_DETAILS_LABEL: &str = "Copy Details";
pub const RESTART_LABEL: &str = "Restart Shelbi";
pub const RESTARTING_LABEL: &str = "Restarting Shelbi…";

/// How often a busy machine is asked whether it's idle yet.
pub const IDLE_POLL: Duration = Duration::from_secs(10);

/// What a press does on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupKind {
    /// There's no Shelbi there.
    Install,
    /// Shelbi's own copy there is older: `from` is its version.
    Update { from: String },
}

impl SetupKind {
    /// The button that starts it.
    pub fn label(&self) -> &'static str {
        match self {
            SetupKind::Install => INSTALL_LABEL,
            SetupKind::Update { .. } => UPDATE_LABEL,
        }
    }

    /// What a press does to `host`, said beside the button.
    pub fn note(&self, host: &str) -> String {
        let host = bare_host(host);
        match self {
            SetupKind::Install => format!("Installs Shelbi in ~/.shelbi/bin on {host}."),
            SetupKind::Update { .. } => format!(
                "Updates Shelbi in ~/.shelbi/bin on {host}. If nothing is in progress there, Shelbi restarts on {host}."
            ),
        }
    }
}

/// The update to offer for a host whose `shelbi` is `binary`, at `remote`,
/// when this build is `local`: only for the copy Shelbi manages, and only when
/// it's older (or can't say its version).
pub fn update_for(binary: &str, remote: &str, local: &str) -> Option<SetupKind> {
    fn parts(v: &str) -> Option<(u64, u64, u64)> {
        let mut p = v.trim().trim_start_matches('v').split(['-', '+']).next()?.split('.').map(str::parse);
        Some((p.next()?.ok()?, p.next()?.ok()?, p.next().unwrap_or(Ok(0)).ok()?))
    }
    let managed = binary.trim().ends_with("/.shelbi/bin/shelbi");
    let older = match (parts(remote), parts(local)) {
        (Some(remote), Some(local)) => remote < local,
        (None, _) => true,
        (_, None) => false,
    };
    (managed && older).then(|| SetupKind::Update { from: remote.to_string() })
}

/// What an update leaves to do while the old daemon runs on `host`.
pub fn restart_title(host: &str) -> String {
    format!("Restart Shelbi on {host} to finish updating")
}

/// What that restart waits for: `running` is what's in progress there.
pub fn restart_message(host: &str, running: &[String]) -> String {
    if running.is_empty() {
        return format!("Shelbi is updated, and the old version is still running. Nothing is in progress on {host}.");
    }
    format!(
        "Shelbi is updated, and the old version keeps running until it restarts. In progress on {host}: {}. \
         You can restart when {} done.",
        running.join(", "),
        if running.len() == 1 { "it’s" } else { "they’re" }
    )
}

/// What became of the host's daemon after an update. `shelbi __finish-update`
/// prints it as JSON there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "daemon", rename_all = "snake_case")]
pub enum DaemonRefresh {
    /// None is running, or it runs the new version.
    Current,
    /// It was restarted on the new version.
    Restarted,
    /// It still runs the old one. `running` is what's in progress on the
    /// machine (`fix-login (delta)`); empty when it's idle, and a restart
    /// would go through.
    Stale { running: Vec<String> },
}

/// A step the installer got through (or started), in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStep {
    Connected,
    /// "Linux x86_64".
    Platform(String),
    /// Putting this version there.
    Installing(String),
    /// The new version is in place.
    Installed(String),
}

/// An install that finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    /// The daemon there, or why it couldn't be restarted (the new version is in
    /// place either way).
    pub daemon: Result<DaemonRefresh, String>,
}

/// Why it didn't: what failed, whether anything changed, what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFailure {
    pub message: String,
}

/// What reaches the host. Every call blocks: run it off the UI thread.
pub trait HostInstaller: Send + Sync {
    /// Put this build's Shelbi on `host`, reporting each step. Stops when
    /// `cancel` trips. An update then restarts the host's daemon if the
    /// machine is idle.
    fn install(
        &self,
        host: &str,
        kind: &SetupKind,
        cancel: &AtomicBool,
        step: &dyn Fn(SetupStep),
    ) -> Result<Installed, SetupFailure>;

    /// Whether `host` still needs its daemon restarted, and what's in progress
    /// there. Changes nothing.
    fn check_restart(&self, host: &str) -> Result<DaemonRefresh, String>;

    /// Restart `host`'s daemon if it's idle (checked again there, just before).
    fn restart(&self, host: &str) -> Result<DaemonRefresh, String>;
}

/// Where a setup stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Running,
    /// Cancel was pressed.
    Stopped,
    Failed(SetupFailure),
    /// Updated, with the old daemon still running.
    Restart {
        /// What's in progress there; the button is off until it's empty.
        running: Vec<String>,
        /// A restart the person pressed is running.
        restarting: bool,
        /// Why the last restart (or look) didn't go through.
        error: Option<String>,
    },
    /// Nothing left to do: connect.
    Done,
}

/// One line of the checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub state: StageState,
    pub text: String,
}

/// The checklist's state. See the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFlow {
    host: String,
    kind: SetupKind,
    phase: Phase,
    connected: bool,
    platform: Option<String>,
    installing: Option<String>,
    installed: Option<String>,
    restarted: bool,
}

impl SetupFlow {
    pub fn new(host: &str, kind: SetupKind) -> SetupFlow {
        SetupFlow {
            host: host.to_string(),
            kind,
            phase: Phase::Running,
            connected: false,
            platform: None,
            installing: None,
            installed: None,
            restarted: false,
        }
    }

    /// The host as it was given.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn kind(&self) -> &SetupKind {
        &self.kind
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Restart { restarting: true, .. })
    }

    fn updates(&self) -> bool {
        matches!(self.kind, SetupKind::Update { .. })
    }

    pub fn title(&self) -> String {
        let host = bare_host(&self.host);
        if self.updates() {
            format!("Update Shelbi on {host}")
        } else {
            format!("Install Shelbi on {host}")
        }
    }

    pub fn step(&mut self, step: SetupStep) {
        if self.phase != Phase::Running {
            return;
        }
        match step {
            SetupStep::Connected => self.connected = true,
            SetupStep::Platform(p) => self.platform = Some(p),
            SetupStep::Installing(v) => self.installing = Some(v),
            SetupStep::Installed(v) => self.installed = Some(v),
        }
    }

    pub fn finished(&mut self, result: Result<Installed, SetupFailure>) {
        if self.phase != Phase::Running {
            return;
        }
        match result {
            Ok(done) => {
                self.connected = true;
                self.installed = Some(done.version);
                self.refreshed(done.daemon);
            }
            Err(failure) => self.phase = Phase::Failed(failure),
        }
    }

    /// Cancel: stop waiting.
    pub fn stop(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Stopped;
        }
    }

    /// The host said how its daemon stands.
    fn refreshed(&mut self, result: Result<DaemonRefresh, String>) {
        let was = match &self.phase {
            Phase::Restart { running, .. } => running.clone(),
            _ => Vec::new(),
        };
        self.phase = match result {
            Ok(DaemonRefresh::Current) => Phase::Done,
            Ok(DaemonRefresh::Restarted) => {
                self.restarted = true;
                Phase::Done
            }
            Ok(DaemonRefresh::Stale { running }) => Phase::Restart { running, restarting: false, error: None },
            Err(error) => Phase::Restart { running: was, restarting: false, error: Some(error) },
        };
    }

    /// Whether Restart Shelbi can be pressed: nothing is in progress there.
    pub fn can_restart(&self) -> bool {
        matches!(&self.phase, Phase::Restart { running, restarting: false, .. } if running.is_empty())
    }

    fn begin_restart(&mut self) -> bool {
        if !self.can_restart() {
            return false;
        }
        self.phase = Phase::Restart { running: Vec::new(), restarting: true, error: None };
        true
    }

    /// The checklist, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let host = bare_host(&self.host);
        // Done, else (for the first that isn't) what the phase makes of it.
        let mut open = true;
        let mut row = |done: Option<String>, running: String, waiting: String, failed: String| {
            if let Some(text) = done {
                return Row { state: StageState::Passed, text };
            }
            let (state, text) = match (std::mem::replace(&mut open, false), &self.phase) {
                (true, Phase::Running) => (StageState::Running, running),
                (true, Phase::Failed(_)) => (StageState::Failed, failed),
                _ => (StageState::Waiting, waiting),
            };
            Row { state, text }
        };
        let version = self.installing.clone().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        let (doing, didnt) = if self.updates() {
            (format!("Updating to Shelbi {version}…"), "Shelbi didn’t update")
        } else {
            (format!("Installing Shelbi {version}…"), "Shelbi didn’t install")
        };
        let mut rows = vec![
            row(
                self.connected.then(|| format!("Connected to {host}")),
                format!("Connecting to {host}…"),
                format!("Connect to {host}"),
                format!("Couldn’t connect to {host}"),
            ),
            row(
                self.platform.clone().or_else(|| self.installed.as_ref().map(|_| "System checked".into())),
                "Checking the system…".into(),
                "Check the system".into(),
                didnt.into(),
            ),
            row(self.installed.as_ref().map(|v| format!("Shelbi {v}")), doing, format!("Shelbi {version}"), didnt.into()),
        ];
        if self.updates() {
            rows.push(match &self.phase {
                Phase::Done => Row {
                    state: StageState::Passed,
                    text: if self.restarted { "Shelbi restarted" } else { "No restart needed" }.into(),
                },
                Phase::Restart { restarting: true, .. } => {
                    Row { state: StageState::Running, text: RESTARTING_LABEL.into() }
                }
                Phase::Restart { .. } => Row {
                    state: StageState::Attention,
                    text: restart_title(host),
                },
                Phase::Running if self.installed.is_some() => {
                    Row { state: StageState::Running, text: "Checking whether Shelbi can restart…".into() }
                }
                _ => Row { state: StageState::Waiting, text: RESTART_LABEL.into() },
            });
        }
        rows
    }

    /// What's said under the checklist: a failure, what a cancel left, or what
    /// a restart waits for.
    pub fn message(&self) -> Option<String> {
        let host = bare_host(&self.host);
        match &self.phase {
            Phase::Running | Phase::Done => None,
            Phase::Failed(f) => Some(f.message.clone()),
            Phase::Stopped if self.installed.is_some() => Some(format!("Stopped. Shelbi is updated on {host}.")),
            Phase::Stopped if self.installing.is_some() => {
                Some(format!("Stopped. {host} may still finish on its own. It’s safe to try again."))
            }
            Phase::Stopped => Some(format!("Stopped. Nothing on {host} was changed.")),
            Phase::Restart { error: Some(error), .. } => Some(error.clone()),
            Phase::Restart { restarting: true, .. } => None,
            Phase::Restart { running, .. } => Some(restart_message(host, running)),
        }
    }

    /// Whether [`Self::message`] is bad news.
    pub fn failed(&self) -> bool {
        matches!(self.phase, Phase::Failed(_) | Phase::Restart { error: Some(_), .. })
    }

    /// Whether Try Again runs it again.
    pub fn can_retry(&self) -> bool {
        matches!(self.phase, Phase::Failed(_) | Phase::Stopped)
    }

    /// Copy Details: the checklist and the message as text. Offered for a
    /// failure.
    pub fn details(&self) -> Option<String> {
        if !self.failed() {
            return None;
        }
        let mut out = vec![self.title()];
        out.extend(self.rows().iter().map(|r| format!("{} {}", mark(r.state), r.text)));
        out.extend(self.message());
        Some(out.join("\n"))
    }
}

/// A button beside the checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetupPress {
    Cancel,
    CopyDetails,
    TryAgain,
    Restart,
}

/// One of [`SetupFlow::buttons`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupButton {
    pub press: SetupPress,
    pub label: &'static str,
    pub enabled: bool,
}

impl SetupFlow {
    /// The buttons now, the main one last. The client adds its own way out of
    /// the checklist beside them, once nothing is running.
    pub fn buttons(&self) -> Vec<SetupButton> {
        let on = |press, label| SetupButton { press, label, enabled: true };
        let copy = self.failed().then(|| on(SetupPress::CopyDetails, COPY_DETAILS_LABEL));
        let main = match &self.phase {
            Phase::Running => Some(on(SetupPress::Cancel, CANCEL_LABEL)),
            Phase::Stopped | Phase::Failed(_) => Some(on(SetupPress::TryAgain, TRY_AGAIN_LABEL)),
            Phase::Restart { restarting, .. } => Some(SetupButton {
                press: SetupPress::Restart,
                label: if *restarting { RESTARTING_LABEL } else { RESTART_LABEL },
                enabled: self.can_restart(),
            }),
            Phase::Done => None,
        };
        copy.into_iter().chain(main).collect()
    }
}

/// A checklist row's mark.
pub fn mark(state: StageState) -> char {
    match state {
        StageState::Passed => '✓',
        StageState::Running => '◐',
        StageState::Attention => '!',
        StageState::Failed => '✗',
        StageState::Waiting | StageState::Skipped => '○',
    }
}

/// Runs a blocking job off the UI thread (a thread, or a client's executor).
pub type Spawn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;
/// Called after every change, from whichever thread made it.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// [`Spawn`] on a thread of its own.
pub fn spawn_thread() -> Spawn {
    Arc::new(|job| {
        if let Err(error) = std::thread::Builder::new().name("shelbi-host-setup".into()).spawn(job) {
            tracing::warn!(%error, "couldn't start a setup thread");
        }
    })
}

/// A setup being run: the flow, and what drives it. Cheap to clone (every
/// clone is the same setup).
#[derive(Clone)]
pub struct HostSetup {
    state: Arc<Mutex<State>>,
    installer: Arc<dyn HostInstaller>,
    spawn: Spawn,
    changed: Changed,
}

struct State {
    flow: SetupFlow,
    /// The run whose answers count; a cancelled one's are dropped.
    run: u64,
    cancel: Arc<AtomicBool>,
    /// Bumped on every change (a client that polls compares it).
    revision: u64,
    /// When the host was last asked whether it's idle, and whether a look is
    /// in the air.
    looked: Instant,
    looking: bool,
}

impl std::fmt::Debug for HostSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSetup").field("flow", &self.lock().flow).finish()
    }
}

impl HostSetup {
    /// Start `kind` on `host`: the person pressed its button.
    pub fn start(installer: Arc<dyn HostInstaller>, host: &str, kind: SetupKind, spawn: Spawn, changed: Changed) -> Self {
        let setup = HostSetup {
            state: Arc::new(Mutex::new(State {
                flow: SetupFlow::new(host, kind),
                run: 0,
                cancel: Arc::default(),
                revision: 0,
                looked: Instant::now(),
                looking: false,
            })),
            installer,
            spawn,
            changed,
        };
        setup.run();
        setup
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The checklist as it stands.
    pub fn flow(&self) -> SetupFlow {
        self.lock().flow.clone()
    }

    /// Changes with the flow.
    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// Change the flow for `run` (dropped when it isn't the current one).
    fn change(&self, run: u64, change: impl FnOnce(&mut State)) {
        {
            let mut state = self.lock();
            if state.run != run {
                return;
            }
            change(&mut state);
            state.revision += 1;
        }
        (self.changed)();
    }

    fn run(&self) {
        let (run, host, kind, cancel) = {
            let mut state = self.lock();
            state.run += 1;
            state.revision += 1;
            state.cancel = Arc::default();
            state.flow = SetupFlow::new(&state.flow.host, state.flow.kind.clone());
            (state.run, state.flow.host.clone(), state.flow.kind.clone(), state.cancel.clone())
        };
        let this = self.clone();
        (self.spawn)(Box::new(move || {
            let step = |step| this.change(run, |s| s.flow.step(step));
            let result = this.installer.install(&host, &kind, &cancel, &step);
            this.change(run, |s| {
                s.flow.finished(result);
                s.looked = Instant::now();
            });
        }));
    }

    /// Cancel: stop the run. Its late answers are dropped.
    pub fn cancel(&self) {
        let mut state = self.lock();
        if state.flow.phase != Phase::Running {
            return;
        }
        state.cancel.store(true, Ordering::Release);
        state.flow.stop();
        state.run += 1;
        state.revision += 1;
        drop(state);
        (self.changed)();
    }

    /// Try Again, after a failure or a cancel.
    pub fn retry(&self) {
        if self.lock().flow.can_retry() {
            self.run();
            (self.changed)();
        }
    }

    /// Restart Shelbi: only while the button is on. The host looks again
    /// itself, so one that got busy meanwhile isn't restarted.
    pub fn restart(&self) {
        let (run, host) = {
            let mut state = self.lock();
            if !state.flow.begin_restart() {
                return;
            }
            // A look in the air answers for before the press.
            state.run += 1;
            state.looking = false;
            state.revision += 1;
            (state.run, state.flow.host.clone())
        };
        (self.changed)();
        let this = self.clone();
        (self.spawn)(Box::new(move || {
            let result = this.installer.restart(&host);
            this.change(run, |s| {
                s.flow.refreshed(result);
                s.looked = Instant::now();
            });
        }));
    }

    /// Press `press`. Returns the text Copy Details puts on the clipboard.
    pub fn press(&self, press: SetupPress) -> Option<String> {
        match press {
            SetupPress::Cancel => self.cancel(),
            SetupPress::TryAgain => self.retry(),
            SetupPress::Restart => self.restart(),
            SetupPress::CopyDetails => return self.flow().details(),
        }
        None
    }

    /// Look whether the host is idle yet, when a restart waits and the last
    /// look is [`IDLE_POLL`] old. Call it from the client's clock; it only
    /// reads.
    pub fn tick(&self, now: Instant) {
        let (run, host) = {
            let mut state = self.lock();
            let waiting = matches!(state.flow.phase, Phase::Restart { restarting: false, .. });
            if !waiting || state.looking || now.saturating_duration_since(state.looked) < IDLE_POLL {
                return;
            }
            state.looking = true;
            state.looked = now;
            (state.run, state.flow.host.clone())
        };
        let this = self.clone();
        (self.spawn)(Box::new(move || {
            let result = this.installer.check_restart(&host);
            this.change(run, |s| {
                s.looking = false;
                // Nobody asked for this look: one that fails changes nothing,
                // and the next one asks again.
                if let Ok(refresh) = result {
                    s.flow.refreshed(Ok(refresh));
                }
            });
        }));
    }
}

/// A scripted [`HostInstaller`] for tests: each call takes its next answer and
/// is recorded.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct FakeInstaller {
    #[allow(clippy::type_complexity)]
    installs: Mutex<std::collections::VecDeque<(Vec<SetupStep>, Result<Installed, SetupFailure>)>>,
    restarts: Mutex<std::collections::VecDeque<Result<DaemonRefresh, String>>>,
    calls: Mutex<Vec<String>>,
    /// Run with each call's name as it starts (a test changes its fake host).
    #[allow(clippy::type_complexity)]
    on_call: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeInstaller {
    /// The next install reports `steps`, then ends with `result`.
    pub fn install_answers(self, steps: &[SetupStep], result: Result<Installed, SetupFailure>) -> Self {
        self.installs.lock().unwrap().push_back((steps.to_vec(), result));
        self
    }

    /// The next install goes through, with the daemon left as `daemon`.
    pub fn installs(self, daemon: DaemonRefresh) -> Self {
        let version = env!("CARGO_PKG_VERSION").to_string();
        self.install_answers(
            &[
                SetupStep::Connected,
                SetupStep::Platform("Linux x86_64".into()),
                SetupStep::Installing(version.clone()),
                SetupStep::Installed(version.clone()),
            ],
            Ok(Installed { version, daemon: Ok(daemon) }),
        )
    }

    /// The next install gets as far as installing, then fails with `message`.
    pub fn fails(self, message: &str) -> Self {
        self.install_answers(
            &[
                SetupStep::Connected,
                SetupStep::Platform("Linux x86_64".into()),
                SetupStep::Installing(env!("CARGO_PKG_VERSION").into()),
            ],
            Err(SetupFailure { message: message.into() }),
        )
    }

    /// The next look or restart answers `result`.
    pub fn daemon(self, result: Result<DaemonRefresh, String>) -> Self {
        self.restarts.lock().unwrap().push_back(result);
        self
    }

    pub fn on_call(self, f: impl Fn(&str) + Send + Sync + 'static) -> Self {
        *self.on_call.lock().unwrap() = Some(Box::new(f));
        self
    }

    /// What was asked of the host, in order: `install devbox`, `update devbox`,
    /// `check devbox`, `restart devbox`.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn called(&self, what: &str, host: &str) {
        let call = format!("{what} {host}");
        self.calls.lock().unwrap().push(call.clone());
        if let Some(f) = &*self.on_call.lock().unwrap() {
            f(&call);
        }
    }

    fn next_daemon(&self) -> Result<DaemonRefresh, String> {
        self.restarts.lock().unwrap().pop_front().unwrap_or_else(|| Err("unscripted".into()))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl HostInstaller for FakeInstaller {
    fn install(
        &self,
        host: &str,
        kind: &SetupKind,
        _: &AtomicBool,
        step: &dyn Fn(SetupStep),
    ) -> Result<Installed, SetupFailure> {
        self.called(if *kind == SetupKind::Install { "install" } else { "update" }, host);
        let next = self.installs.lock().unwrap().pop_front();
        let (steps, result) =
            next.unwrap_or_else(|| (Vec::new(), Err(SetupFailure { message: "unscripted".into() })));
        steps.into_iter().for_each(step);
        result
    }

    fn check_restart(&self, host: &str) -> Result<DaemonRefresh, String> {
        self.called("check", host);
        self.next_daemon()
    }

    fn restart(&self, host: &str) -> Result<DaemonRefresh, String> {
        self.called("restart", host);
        self.next_daemon()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Jobs = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

    /// Jobs wait until [`run_jobs`], so a test acts between them.
    fn held() -> (Spawn, Jobs) {
        let jobs: Jobs = Arc::default();
        let j = jobs.clone();
        (Arc::new(move |job| j.lock().unwrap().push(job)), jobs)
    }

    fn run_jobs(jobs: &Jobs) {
        let due: Vec<_> = std::mem::take(&mut *jobs.lock().unwrap());
        due.into_iter().for_each(|job| job());
    }

    fn start(fake: FakeInstaller, kind: SetupKind) -> (HostSetup, Arc<FakeInstaller>, Jobs) {
        let fake = Arc::new(fake);
        let (spawn, jobs) = held();
        (HostSetup::start(fake.clone(), "jlong@devbox", kind, spawn, Arc::new(|| {})), fake, jobs)
    }

    fn update() -> SetupKind {
        SetupKind::Update { from: "0.16.0".into() }
    }

    fn states(flow: &SetupFlow) -> Vec<StageState> {
        flow.rows().iter().map(|r| r.state).collect()
    }

    fn busy(what: &[&str]) -> DaemonRefresh {
        DaemonRefresh::Stale { running: what.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn only_an_older_managed_copy_is_offered_an_update() {
        let managed = "/home/me/.shelbi/bin/shelbi";
        assert_eq!(update_for(managed, "0.16.4", "0.17.0"), Some(SetupKind::Update { from: "0.16.4".into() }));
        assert!(update_for(managed, "0.17.0", "0.17.1").is_some(), "the full window needs the exact version");
        assert!(update_for(managed, "an unknown version", "0.17.0").is_some());
        assert_eq!(update_for(managed, "0.17.0", "0.17.0"), None);
        assert_eq!(update_for(managed, "0.18.0", "0.17.0"), None, "never a downgrade");
        assert_eq!(update_for("/usr/local/bin/shelbi", "0.16.4", "0.17.0"), None, "not Shelbi's to update");
    }

    #[test]
    fn the_checklist_follows_the_install() {
        use StageState::*;
        let mut flow = SetupFlow::new("jlong@devbox", SetupKind::Install);
        assert_eq!(flow.title(), "Install Shelbi on devbox");
        assert_eq!(states(&flow), [Running, Waiting, Waiting]);
        flow.step(SetupStep::Connected);
        flow.step(SetupStep::Platform("Linux x86_64".into()));
        flow.step(SetupStep::Installing("0.17.0".into()));
        assert_eq!(states(&flow), [Passed, Passed, Running]);
        assert_eq!(flow.rows()[2].text, "Installing Shelbi 0.17.0…");
        let mut failed = flow.clone();
        failed.finished(Err(SetupFailure { message: "Nothing on devbox was changed.".into() }));
        assert_eq!(states(&failed), [Passed, Passed, Failed]);
        assert_eq!(failed.rows()[2].text, "Shelbi didn’t install");
        let details = failed.details().unwrap();
        assert!(details.contains("✗ Shelbi didn’t install") && details.ends_with("was changed."), "{details}");
        flow.finished(Ok(Installed { version: "0.17.0".into(), daemon: Ok(DaemonRefresh::Current) }));
        assert_eq!(flow.phase(), &Phase::Done);
        assert_eq!(states(&flow), [Passed; 3]);
        assert_eq!(flow.details(), None);
    }

    #[test]
    fn cancel_drops_the_late_answer_and_try_again_runs_again() {
        let (setup, fake, jobs) =
            start(FakeInstaller::default().installs(DaemonRefresh::Current).installs(DaemonRefresh::Current), SetupKind::Install);
        setup.cancel();
        assert_eq!(setup.flow().phase(), &Phase::Stopped);
        assert_eq!(setup.flow().message().unwrap(), "Stopped. Nothing on devbox was changed.");
        assert!(setup.lock().cancel.load(Ordering::Acquire), "the run was told to stop");
        run_jobs(&jobs);
        assert_eq!(setup.flow().phase(), &Phase::Stopped, "its answer came too late");
        setup.retry();
        run_jobs(&jobs);
        assert_eq!(setup.flow().phase(), &Phase::Done);
        assert_eq!(fake.calls().len(), 2);
        setup.retry();
        assert!(jobs.lock().unwrap().is_empty(), "nothing to try again");
    }

    #[test]
    fn a_cancel_during_the_install_doesnt_promise_nothing_changed() {
        let mut flow = SetupFlow::new("devbox", SetupKind::Install);
        flow.step(SetupStep::Connected);
        flow.step(SetupStep::Installing("0.17.0".into()));
        flow.stop();
        assert!(flow.message().unwrap().contains("may still finish on its own"));
    }

    #[test]
    fn a_dropped_connection_is_tried_again() {
        let dropped = "The connection dropped. Try again, it’s safe to repeat.";
        let (setup, _, jobs) =
            start(FakeInstaller::default().fails(dropped).installs(DaemonRefresh::Current), SetupKind::Install);
        run_jobs(&jobs);
        assert_eq!(setup.flow().message().as_deref(), Some(dropped));
        setup.retry();
        assert!(setup.flow().running());
        run_jobs(&jobs);
        assert_eq!(setup.flow().phase(), &Phase::Done);
    }

    #[test]
    fn an_update_on_an_idle_machine_restarts_and_is_done() {
        let (setup, fake, jobs) = start(FakeInstaller::default().installs(DaemonRefresh::Restarted), update());
        run_jobs(&jobs);
        let flow = setup.flow();
        assert_eq!(flow.phase(), &Phase::Done);
        assert_eq!(flow.rows().last().unwrap().text, "Shelbi restarted");
        assert_eq!(fake.calls(), ["update jlong@devbox"]);
    }

    /// John's rule (q-001): a busy machine finishes the update without a
    /// restart, and only a press restarts it, once it's idle.
    #[test]
    fn a_busy_machine_waits_for_a_press_and_never_restarts_by_itself() {
        let fake = FakeInstaller::default()
            .installs(busy(&["fix-login (delta)"]))
            .daemon(Ok(busy(&["fix-login (delta)"])))
            .daemon(Ok(busy(&[])))
            .daemon(Ok(DaemonRefresh::Restarted));
        let (setup, fake, jobs) = start(fake, update());
        run_jobs(&jobs);
        let flow = setup.flow();
        assert_eq!(flow.rows().last().unwrap().text, "Restart Shelbi on devbox to finish updating");
        assert!(flow.message().unwrap().contains("fix-login (delta)"));
        assert!(!flow.can_restart());
        setup.restart();
        assert!(jobs.lock().unwrap().is_empty(), "the button is off");

        let mut now = Instant::now();
        setup.tick(now);
        assert!(jobs.lock().unwrap().is_empty(), "not due yet");
        for idle in [false, true] {
            now += IDLE_POLL * 2;
            setup.tick(now);
            setup.tick(now + IDLE_POLL * 2);
            assert_eq!(jobs.lock().unwrap().len(), 1, "one look at a time");
            run_jobs(&jobs);
            assert_eq!(setup.flow().can_restart(), idle);
        }
        assert!(!fake.calls().iter().any(|c| c.starts_with("restart")), "idle doesn't restart it");
        setup.restart();
        assert!(setup.flow().running());
        run_jobs(&jobs);
        assert_eq!(setup.flow().phase(), &Phase::Done);
        assert_eq!(fake.calls().last().unwrap(), "restart jlong@devbox");
    }

    #[test]
    fn a_restart_that_finds_the_machine_busy_again_waits_again() {
        let fake = FakeInstaller::default()
            .installs(busy(&[]))
            .daemon(Ok(busy(&["new-work (echo)"])))
            .daemon(Err("couldn't reach devbox".into()));
        let (setup, _, jobs) = start(fake, update());
        run_jobs(&jobs);
        setup.restart();
        run_jobs(&jobs);
        assert!(!setup.flow().can_restart());
        assert!(setup.flow().message().unwrap().contains("new-work (echo)"));
        // A look that fails says nothing new.
        setup.tick(Instant::now() + IDLE_POLL * 2);
        run_jobs(&jobs);
        assert!(setup.flow().message().unwrap().contains("new-work (echo)"));
    }

    #[test]
    fn the_hosts_answer_reads_back() {
        for (answer, json) in [
            (DaemonRefresh::Current, r#"{"daemon":"current"}"#),
            (busy(&["a (b)"]), r#"{"daemon":"stale","running":["a (b)"]}"#),
        ] {
            assert_eq!(serde_json::to_string(&answer).unwrap(), json);
            assert_eq!(serde_json::from_str::<DaemonRefresh>(json).unwrap(), answer);
        }
    }
}
