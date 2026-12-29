//! The control connection the shell uses once bootstrap is `Ready`, and the
//! watch that keeps it honest while the hub restarts under a running app.
//!
//! The daemon pushes `Reexec` to its subscribers on every `shelbi reload`
//! (and to a subscriber whose hello version differs from its own). A TUI
//! re-execs on it; the app can't, and most reloads don't need it to: the
//! daemon comes back on the same build and the app keeps working. So a
//! `Reexec` is not taken as proof the app is outdated. It puts the handle in
//! **reloading**: commands wait while the watch follows the daemon down and
//! back up, then verifies what it reconnected to:
//!
//! - the daemon speaks the app's control protocol (else
//!   [`RelaunchKind::Incompatible`]),
//! - the daemon runs the app's version (else [`RelaunchKind::Updated`]),
//! - the app on disk is still the build that is running
//!   ([`super::app_image`]; else [`RelaunchKind::AppReplaced`], or
//!   [`RelaunchKind::Unverified`] when the app can't tell).
//!
//! All three hold: the handle is connected again and commands go through.
//! Any one fails: the handle is "relaunch required", [`ControlHandle::connect`]
//! refuses from then on, and the shell shows the relaunch bar. A daemon
//! restarted on another version without any push (a plain `shelbi daemon
//! restart`) is caught the same way by the reconnect's hello. Session views
//! don't go through this handle (the session protocol is compatible across
//! versions) and keep streaming throughout.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_client::{ClientError, ControlClient, Notice, Subscription};
use shelbi_proto::control::{ClientInfo, ClientKind};

use super::app_image::{AppImage, ImageCheck};

/// How long a control-socket hello may take before the app gives up on it.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// The watch's pause before reconnecting after the daemon went away (it exits
/// when no project is open, and restarts on upgrade).
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

/// The pause between reconnects while a reload is under way: the daemon is
/// expected back within a second or two, and commands wait on it.
const RELOAD_RETRY: Duration = Duration::from_millis(250);

/// How long after a reload push the watch waits for the daemon to go away
/// before checking the one still there. A reload whose restart was refused
/// leaves the old daemon running, and the app must not wait on it forever.
const RELOAD_SETTLE: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(15)
};

/// How long a reload may take before the bar says it is taking long, and
/// why (the last reconnect's error).
pub const RELOAD_SLOW: Duration = Duration::from_secs(20);

/// Why the app must be relaunched before it sends another command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaunchKind {
    /// The daemon runs another version than the app (the CLI was upgraded).
    Updated,
    /// The daemon runs the app's version but answers in another control
    /// protocol (a same-version rebuild that changed the protocol).
    Incompatible,
    /// A different build of the app is on disk than the one running.
    AppReplaced,
    /// The app reloaded but couldn't read its own executable to tell whether
    /// it is still the build on disk.
    Unverified,
}

/// Why the app must be relaunched before it sends another command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaunchNotice {
    pub kind: RelaunchKind,
    pub app_version: String,
    /// The daemon's version, when the app learned it from a hello.
    pub daemon_version: Option<String>,
    /// The daemon's reason, or the app's own.
    pub reason: String,
}

/// A reload in progress: the daemon asked the app to reload and the watch is
/// waiting for it to come back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadStatus {
    /// The daemon's reason (`shelbi reload`).
    pub reason: String,
    pub since: Instant,
    /// Reconnects that failed so far.
    pub attempts: u32,
    /// The last failed reconnect's error, once one failed.
    pub last_error: Option<String>,
    /// The error the bar was last told about (announced once the reload is
    /// slow), so the same one isn't announced again.
    pub announced_error: Option<String>,
}

impl ReloadStatus {
    fn new(reason: String) -> Self {
        Self {
            reason,
            since: Instant::now(),
            attempts: 0,
            last_error: None,
            announced_error: None,
        }
    }

    /// The reload has taken longer than it should and the hub still isn't
    /// back: the bar names the error instead of "reloading".
    pub fn is_slow(&self) -> bool {
        self.last_error.is_some() && self.since.elapsed() >= RELOAD_SLOW
    }
}

/// Where the app's link to the daemon is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Connected,
    Reloading(ReloadStatus),
    RelaunchRequired(RelaunchNotice),
}

/// What the watch reports as the link changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// A reload started, or its reconnect is taking long (the status says).
    Reloading(ReloadStatus),
    /// The daemon came back compatible after a reload; commands go through.
    Reconnected,
    /// The app must be relaunched (sent once; the watch ends).
    RelaunchRequired(RelaunchNotice),
}

/// A command could not be sent.
#[allow(dead_code)] // returned to the shell's commands (dt-shell-sidebar on)
#[derive(Debug)]
pub enum ControlError {
    /// The app is out of date; nothing is sent until it is relaunched.
    RelaunchRequired(RelaunchNotice),
    /// A reload is under way; try again once the hub is back.
    Reloading(ReloadStatus),
    /// The control socket refused or failed.
    Client(ClientError),
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlError::RelaunchRequired(notice) => f.write_str(paused_message(notice)),
            ControlError::Reloading(_) => f.write_str(RELOADING_PAUSED),
            ControlError::Client(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ControlError {}

/// What a refused command says while a reload is under way.
pub const RELOADING_PAUSED: &str = "Shelbi is reloading: try again once the hub reconnects.";

/// What a refused command says while a relaunch is required.
pub fn paused_message(notice: &RelaunchNotice) -> &'static str {
    match notice.kind {
        RelaunchKind::Updated => "Shelbi was updated: relaunch before making changes.",
        RelaunchKind::Incompatible => {
            "The Shelbi hub can't talk to this app: relaunch before making changes."
        }
        RelaunchKind::AppReplaced => {
            "A new build of the app is installed: relaunch before making changes."
        }
        RelaunchKind::Unverified => "Shelbi reloaded: relaunch before making changes.",
    }
}

/// The daemon's control socket, reached and version-checked by bootstrap.
/// Cheap to clone; every clone shares the link state.
#[derive(Debug, Clone)]
pub struct ControlHandle {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    socket: PathBuf,
    app_version: String,
    daemon_version: String,
    /// The running build, which a reload checks the app on disk against.
    image: Mutex<AppImage>,
    link: Mutex<LinkState>,
}

/// What a hello found.
enum Verdict {
    /// Compatible: commands may go through.
    Compatible(ControlClient),
    /// The app must be relaunched.
    Relaunch(RelaunchNotice),
    /// No answer (no daemon right now, or it is restarting).
    Unreachable(ClientError),
}

/// The subscription's reader thread's reports.
enum Pushed {
    Notice(Notice),
    Closed,
}

// `socket`, `app_version`, and `connect` are the shell's API; the
// foundation's commands are still stubs.
#[allow(dead_code)]
impl ControlHandle {
    pub fn new(socket: PathBuf, app_version: String, daemon_version: String) -> Self {
        Self {
            inner: Arc::new(Inner {
                socket,
                app_version,
                daemon_version,
                image: Mutex::new(AppImage::running().clone()),
                link: Mutex::new(LinkState::Connected),
            }),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.inner.socket
    }

    pub fn app_version(&self) -> &str {
        &self.inner.app_version
    }

    /// The daemon version at bootstrap's hello.
    pub fn daemon_version(&self) -> &str {
        &self.inner.daemon_version
    }

    /// Where the link is now.
    pub fn link(&self) -> LinkState {
        self.lock().clone()
    }

    /// Set once the app must be relaunched; never cleared.
    pub fn relaunch_required(&self) -> Option<RelaunchNotice> {
        match &*self.lock() {
            LinkState::RelaunchRequired(notice) => Some(notice.clone()),
            LinkState::Connected | LinkState::Reloading(_) => None,
        }
    }

    /// Set while a reload is under way.
    pub fn reloading(&self) -> Option<ReloadStatus> {
        match &*self.lock() {
            LinkState::Reloading(status) => Some(status.clone()),
            LinkState::Connected | LinkState::RelaunchRequired(_) => None,
        }
    }

    /// Record that the app must be relaunched. Returns `true` the first time
    /// (the caller announces it), `false` when it was already required.
    pub fn require_relaunch(&self, notice: RelaunchNotice) -> bool {
        let mut slot = self.lock();
        if matches!(*slot, LinkState::RelaunchRequired(_)) {
            return false;
        }
        tracing::warn!(kind = ?notice.kind, reason = %notice.reason, "relaunch required");
        *slot = LinkState::RelaunchRequired(notice);
        true
    }

    /// Compare the app on disk against `image` instead of this process's own
    /// executable (the tests' stand-in app).
    #[cfg(test)]
    pub fn set_app_image(&self, image: AppImage) {
        *self.inner.image.lock().unwrap_or_else(|p| p.into_inner()) = image;
    }

    /// Open a control connection for a command. Refused once a relaunch is
    /// required, and while a reload is under way; a hello that reports
    /// another daemon version or control protocol makes a relaunch required
    /// (the CLI changed and the daemon restarted on it).
    pub fn connect(&self) -> Result<ControlClient, ControlError> {
        match self.link() {
            LinkState::RelaunchRequired(notice) => return Err(ControlError::RelaunchRequired(notice)),
            LinkState::Reloading(status) => return Err(ControlError::Reloading(status)),
            LinkState::Connected => {}
        }
        match self.verify(false) {
            Verdict::Compatible(client) => Ok(client),
            Verdict::Relaunch(notice) => {
                self.require_relaunch(notice.clone());
                Err(ControlError::RelaunchRequired(notice))
            }
            Verdict::Unreachable(e) => Err(ControlError::Client(e)),
        }
    }

    /// Watch the link on a background thread: subscribe as an attached
    /// desktop client, follow a reload (a `Reexec` push) through the daemon's
    /// restart and verify what comes back, and call `on_link` as the link
    /// changes. The thread ends once a relaunch is required.
    pub fn watch(&self, on_link: impl Fn(LinkEvent) + Send + 'static) {
        self.watch_as(shelbi_client::fresh_client_id(), on_link, |reason| {
            tracing::info!(%reason, "daemon asked this client to detach");
        });
    }

    /// [`watch`](Self::watch), registered as attached client `client_id` (so
    /// "Detach Other Clients" can name this app), and calling `on_detach`
    /// with the reason when the daemon tells this client to detach.
    pub fn watch_as(
        &self,
        client_id: String,
        on_link: impl Fn(LinkEvent) + Send + 'static,
        on_detach: impl Fn(String) + Send + 'static,
    ) {
        let handle = self.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-desktop-control-watch".into())
            .spawn(move || handle.watch_loop(client_id, on_link, on_detach));
        if let Err(e) = spawned {
            tracing::error!("could not start the control watch: {e}");
        }
    }

    fn watch_loop(
        &self,
        client_id: String,
        on_link: impl Fn(LinkEvent),
        on_detach: impl Fn(String),
    ) {
        let info = ClientInfo {
            client_id,
            kind: ClientKind::Desktop,
            host: shelbi_client::hostname(),
            pid: Some(std::process::id()),
            project: None,
        };
        let relaunch = |notice: RelaunchNotice| {
            if self.require_relaunch(notice.clone()) {
                on_link(LinkEvent::RelaunchRequired(notice));
            }
        };
        loop {
            if self.relaunch_required().is_some() {
                return;
            }
            let reloading = self.reloading().is_some();
            let pause = if reloading { RELOAD_RETRY } else { RECONNECT_PAUSE };
            let client = match self.verify(reloading) {
                Verdict::Compatible(client) => client,
                Verdict::Relaunch(notice) => return relaunch(notice),
                Verdict::Unreachable(e) => {
                    // No daemon right now (idle exit, or mid-restart).
                    if let Some(status) = self.reload_attempt_failed(&e) {
                        on_link(LinkEvent::Reloading(status));
                    }
                    std::thread::sleep(pause);
                    continue;
                }
            };
            let sub = match client.subscribe_as(info.clone()) {
                Ok(sub) => sub,
                Err(e) => {
                    if let Some(status) = self.reload_attempt_failed(&e) {
                        on_link(LinkEvent::Reloading(status));
                    }
                    std::thread::sleep(pause);
                    continue;
                }
            };
            if self.finish_reload() {
                tracing::info!("the hub is back after a reload; the app keeps running");
                on_link(LinkEvent::Reconnected);
            }
            let pushes = read_pushes(sub);
            loop {
                let pushed = if self.reloading().is_some() {
                    match pushes.recv_timeout(RELOAD_SETTLE) {
                        Ok(pushed) => pushed,
                        // The daemon that pushed the reload is still here
                        // (its restart was refused, or is slow): check it as
                        // the one to keep working with.
                        Err(RecvTimeoutError::Timeout) => match self.verify(true) {
                            Verdict::Compatible(_) => {
                                if self.finish_reload() {
                                    tracing::info!("the hub stayed up through the reload");
                                    on_link(LinkEvent::Reconnected);
                                }
                                continue;
                            }
                            Verdict::Relaunch(notice) => return relaunch(notice),
                            Verdict::Unreachable(e) => {
                                if let Some(status) = self.reload_attempt_failed(&e) {
                                    on_link(LinkEvent::Reloading(status));
                                }
                                continue;
                            }
                        },
                        Err(RecvTimeoutError::Disconnected) => Pushed::Closed,
                    }
                } else {
                    pushes.recv().unwrap_or(Pushed::Closed)
                };
                match pushed {
                    Pushed::Notice(Notice::Reexec { reason }) => {
                        // A reload: the app is checked again once the daemon
                        // is back. A new build already on disk needs no wait.
                        if let Some(notice) = self.image_notice() {
                            return relaunch(notice);
                        }
                        if let Some(status) = self.begin_reload(reason) {
                            tracing::info!(reason = %status.reason, "the hub is reloading");
                            on_link(LinkEvent::Reloading(status));
                        }
                    }
                    Pushed::Notice(Notice::Detach { reason }) => on_detach(reason),
                    Pushed::Notice(Notice::Changed(_)) => {}
                    Pushed::Closed => break,
                }
            }
            let pause = if self.reloading().is_some() {
                RELOAD_RETRY
            } else {
                RECONNECT_PAUSE
            };
            std::thread::sleep(pause);
        }
    }

    /// Hello the daemon and judge it: its protocol and version, and when
    /// `check_image` (after a reload), whether the app on disk is still this
    /// build.
    fn verify(&self, check_image: bool) -> Verdict {
        let client = match hello(&self.inner.socket, &self.inner.app_version) {
            Ok(client) => client,
            Err(ClientError::ControlProtocolMismatch { daemon, client }) => {
                return Verdict::Relaunch(self.notice(
                    RelaunchKind::Incompatible,
                    None,
                    format!("the hub speaks control protocol {daemon}; this app speaks {client}"),
                ))
            }
            Err(e) => return Verdict::Unreachable(e),
        };
        if client.is_out_of_date(&self.inner.app_version) {
            let daemon = client.daemon_version.clone();
            return Verdict::Relaunch(self.notice(
                RelaunchKind::Updated,
                Some(daemon.clone()),
                format!("the daemon is now {daemon}"),
            ));
        }
        if check_image {
            if let Some(notice) = self.image_notice() {
                return Verdict::Relaunch(notice);
            }
        }
        Verdict::Compatible(client)
    }

    /// The relaunch a new (or unreadable) app on disk calls for, if any.
    fn image_notice(&self) -> Option<RelaunchNotice> {
        let check = self
            .inner
            .image
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .check();
        match check {
            ImageCheck::Same => None,
            ImageCheck::Replaced { detail } => {
                Some(self.notice(RelaunchKind::AppReplaced, None, detail))
            }
            ImageCheck::Unknown { detail } => {
                Some(self.notice(RelaunchKind::Unverified, None, detail))
            }
        }
    }

    /// Enter "reloading". `Some` (to announce) unless a reload was already
    /// under way or a relaunch is required.
    fn begin_reload(&self, reason: String) -> Option<ReloadStatus> {
        let mut slot = self.lock();
        match &*slot {
            LinkState::Connected => {
                let status = ReloadStatus::new(reason);
                *slot = LinkState::Reloading(status.clone());
                Some(status)
            }
            LinkState::Reloading(_) | LinkState::RelaunchRequired(_) => None,
        }
    }

    /// Note a failed reconnect during a reload. `Some` (to announce) when
    /// what the bar shows changes: the reload turning slow, or a new error
    /// once it is.
    fn reload_attempt_failed(&self, error: &ClientError) -> Option<ReloadStatus> {
        let mut slot = self.lock();
        let LinkState::Reloading(status) = &mut *slot else {
            return None;
        };
        status.attempts += 1;
        status.last_error = Some(error.to_string());
        if !status.is_slow() || status.announced_error == status.last_error {
            return None;
        }
        status.announced_error = status.last_error.clone();
        Some(status.clone())
    }

    /// Leave "reloading" for "connected". `true` when a reload ended.
    fn finish_reload(&self) -> bool {
        let mut slot = self.lock();
        if matches!(*slot, LinkState::Reloading(_)) {
            *slot = LinkState::Connected;
            return true;
        }
        false
    }

    fn notice(
        &self,
        kind: RelaunchKind,
        daemon_version: Option<String>,
        reason: String,
    ) -> RelaunchNotice {
        RelaunchNotice {
            kind,
            app_version: self.inner.app_version.clone(),
            daemon_version,
            reason,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.inner.link.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Read `sub` on its own thread, so the watch can wait on it with a deadline
/// (a subscription's read has none). The thread ends with the connection.
fn read_pushes(mut sub: Subscription) -> mpsc::Receiver<Pushed> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("shelbi-desktop-control-pushes".into())
        .spawn(move || loop {
            let pushed = match sub.recv() {
                Ok(Some(notice)) => Pushed::Notice(notice),
                Ok(None) | Err(_) => Pushed::Closed,
            };
            let closed = matches!(pushed, Pushed::Closed);
            if tx.send(pushed).is_err() || closed {
                return;
            }
        });
    if let Err(e) = spawned {
        tracing::error!("could not read the control subscription: {e}");
    }
    rx
}

/// Connect and complete the hello, giving up after [`HELLO_TIMEOUT`] (the
/// client's hello read has no deadline of its own, and a wedged daemon must
/// not wedge bootstrap). A timed-out attempt's thread is left to finish on
/// its own.
pub fn hello(socket: &Path, app_version: &str) -> Result<ControlClient, ClientError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let socket = socket.to_path_buf();
    let app_version = app_version.to_string();
    std::thread::Builder::new()
        .name("shelbi-desktop-hello".into())
        .spawn(move || {
            let _ = tx.send(ControlClient::connect(&socket, &app_version));
        })
        .map_err(ClientError::Io)?;
    rx.recv_timeout(HELLO_TIMEOUT)
        .unwrap_or(Err(ClientError::HandshakeTimeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle() -> ControlHandle {
        ControlHandle::new("/nonexistent/control.sock".into(), "1.0.0".into(), "1.0.0".into())
    }

    fn refused() -> ClientError {
        ClientError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))
    }

    #[test]
    fn a_reload_holds_commands_as_reloading_and_ends_connected() {
        let h = handle();
        assert!(h.begin_reload("shelbi reload".into()).is_some());
        // Announced once.
        assert!(h.begin_reload("shelbi reload".into()).is_none());
        assert!(matches!(h.connect(), Err(ControlError::Reloading(_))));
        assert!(h.relaunch_required().is_none());
        assert!(h.finish_reload());
        assert_eq!(h.link(), LinkState::Connected);
        assert!(!h.finish_reload(), "only a reload ends");
    }

    #[test]
    fn a_relaunch_is_final_and_no_reload_replaces_it() {
        let h = handle();
        let notice = h.notice(RelaunchKind::AppReplaced, None, "new build".into());
        assert!(h.require_relaunch(notice.clone()));
        assert!(!h.require_relaunch(notice));
        assert!(h.begin_reload("shelbi reload".into()).is_none());
        assert!(!h.finish_reload());
        assert!(matches!(h.connect(), Err(ControlError::RelaunchRequired(_))));
    }

    #[test]
    fn a_slow_reconnect_is_announced_with_its_error_once() {
        let h = handle();
        h.begin_reload("shelbi reload".into());
        // Early failures are expected (the daemon is restarting): not news.
        assert!(h.reload_attempt_failed(&refused()).is_none());
        assert!(h.reload_attempt_failed(&refused()).is_none());
        // Once the reload is slow, the bar learns why.
        if let LinkState::Reloading(status) = &mut *h.lock() {
            status.since = Instant::now() - RELOAD_SLOW - Duration::from_secs(1);
        }
        let status = h.reload_attempt_failed(&refused()).expect("announced");
        assert!(status.is_slow());
        assert_eq!(status.attempts, 3);
        // The same error again changes nothing the bar shows.
        assert!(h.reload_attempt_failed(&refused()).is_none());
        // A different one does.
        assert!(h.reload_attempt_failed(&ClientError::HandshakeTimeout).is_some());
    }

    #[test]
    fn refused_commands_say_why() {
        let h = handle();
        for kind in [
            RelaunchKind::Updated,
            RelaunchKind::Incompatible,
            RelaunchKind::AppReplaced,
            RelaunchKind::Unverified,
        ] {
            let message = paused_message(&h.notice(kind, None, String::new()));
            assert!(message.contains("relaunch"), "{message}");
        }
        assert!(!paused_message(&h.notice(RelaunchKind::AppReplaced, None, String::new()))
            .contains("updated"));
        assert!(RELOADING_PAUSED.contains("reloading"));
    }
}
