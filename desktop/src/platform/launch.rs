//! What the launch window and the Connect to Remote Session dialog run
//! (`shelbi_app::launch`): the remote connector, and the daemon start behind
//! opening a local project.
//!
//! - [`LaunchServices`] is the [`RemoteConnector`] both run and the recent
//!   remote sessions they keep, a seam a test sets. With none set the app
//!   reaches other machines over the user's own `ssh`
//!   ([`shelbi_app::launch::SshRemote`]) and keeps the list in the Shelbi
//!   home; a test gets the foundation's [`shelbi_app::launch::FakeRemote`]
//!   and no list, never a real `ssh` or the real home.
//! - [`BootstrapDaemon`] starts the daemon the way a project window does:
//!   the app's bootstrap (find the CLI, installing it when there is none,
//!   start the daemon, connect). Once a window has bootstrapped, the CLI's
//!   launcher is installed and the shared on-demand start does
//!   ([`shelbi_app::launch::SharedDaemon`]).

use std::sync::{Arc, Mutex};

use gpui::{App, Global};
use shelbi_app::launch::setup::HostInstaller;
use shelbi_app::settings::tailscale_ssh::SshActions;
use shelbi_app::launch::{DaemonStarter, RecentRemotes, RemoteConnector, TailnetPeer};
use shelbi_app::source::ProjectSource;

use super::version::APP_VERSION;
use super::{Bootstrap, BootstrapEvent, BootstrapState, Ready, SystemPlatform};

/// What the launch window and the Connect dialog run.
#[derive(Clone)]
pub struct LaunchServices {
    pub remote: Arc<dyn RemoteConnector>,
    pub recents: RecentRemotes,
}

impl Global for LaunchServices {}

/// The services set for the app, else the build's defaults.
pub fn services(cx: &App) -> LaunchServices {
    if let Some(s) = cx.try_global::<LaunchServices>() {
        return s.clone();
    }
    #[cfg(test)]
    return LaunchServices {
        remote: Arc::new(shelbi_app::launch::FakeRemote::new()),
        recents: RecentRemotes::none(),
    };
    #[cfg(not(test))]
    LaunchServices {
        remote: Arc::new(shelbi_app::launch::SshRemote::new()),
        recents: RecentRemotes::live(),
    }
}

/// What Install Shelbi and Update Shelbi run on another machine, when a test
/// sets its own.
#[derive(Clone)]
pub struct HostInstall(pub Arc<dyn HostInstaller>);

impl Global for HostInstall {}

/// The installer set for the app, else the live one over the user's own `ssh`
/// (a test's default answers nothing, and reaches no machine).
pub fn host_installer(cx: &App) -> Arc<dyn HostInstaller> {
    if let Some(install) = cx.try_global::<HostInstall>() {
        return install.0.clone();
    }
    #[cfg(test)]
    return Arc::new(shelbi_app::launch::setup::FakeInstaller::default());
    #[cfg(not(test))]
    shelbi_orchestrator::host_setup::installer()
}

/// What Settings turns Tailscale SSH on and off with, when a test or a visual
/// check sets its own.
#[derive(Clone)]
pub struct StagedSsh(pub Arc<dyn SshActions>);

impl Global for StagedSsh {}

/// The actions set for the app, else the live ones, which reach machines over
/// the user's own `ssh`. A test or a visual check never gets those: its
/// default does nothing.
pub fn ssh_actions(cx: &App) -> Arc<dyn SshActions> {
    if let Some(staged) = cx.try_global::<StagedSsh>() {
        return staged.0.clone();
    }
    #[cfg(any(test, feature = "visual-check"))]
    return Arc::new(shelbi_app::settings::tailscale_ssh::test_support::FakeSsh::default());
    #[cfg(not(any(test, feature = "visual-check")))]
    shelbi_orchestrator::tailscale_ssh::actions()
}

/// Reads the tailnet's machines a picker offers (blocking: off the UI thread).
pub type PeersFn = dyn Fn() -> Vec<TailnetPeer> + Send + Sync;

/// The machines every picker offers, when a test or a visual check sets them.
/// By default those offer none. The live read isn't harmless there: it
/// refreshes `tailnet.json` in whichever home is mounted, and that can be the
/// one another test, running beside this one, just wrote its own into.
#[cfg(any(test, feature = "visual-check"))]
pub struct StagedPeers(pub Arc<PeersFn>);

#[cfg(any(test, feature = "visual-check"))]
impl Global for StagedPeers {}

/// What the Connect dialog and the New tab offer: the machines this one's
/// tailnet has, since they connect from here.
pub fn tailnet_peers(cx: &App) -> Arc<PeersFn> {
    staged_peers(cx).unwrap_or_else(|| Arc::new(|| shelbi_app::launch::tailnet_peers(None)))
}

/// What Add machine offers: the machines `project`'s own machine sees, since
/// that is the one that will connect.
pub fn project_peers(project: Arc<dyn ProjectSource>, cx: &App) -> Arc<PeersFn> {
    staged_peers(cx).unwrap_or_else(|| Arc::new(move || project.tailnet_peers()))
}

#[cfg(any(test, feature = "visual-check"))]
fn staged_peers(cx: &App) -> Option<Arc<PeersFn>> {
    let staged = cx.try_global::<StagedPeers>().map(|staged| staged.0.clone());
    Some(staged.unwrap_or_else(|| Arc::new(Vec::new)))
}

#[cfg(not(any(test, feature = "visual-check")))]
fn staged_peers(_: &App) -> Option<Arc<PeersFn>> {
    None
}

/// What finds out more about a connection to a host that failed with a reason.
/// The flag is that the user just asked to try again. Blocking.
pub type Explain = dyn Fn(&str, &str, bool) -> Option<String> + Send + Sync;

/// What a machine's failure is explained with, when a test sets its own.
#[derive(Clone)]
pub struct ExplainFailure(pub Arc<Explain>);

impl Global for ExplainFailure {}

/// The explainer set for the app, else the live one, which may run one plain
/// `ssh` and one `tailscale ping` (a test's default runs nothing).
pub fn explainer(cx: &App) -> Arc<Explain> {
    if let Some(explain) = cx.try_global::<ExplainFailure>() {
        return explain.0.clone();
    }
    #[cfg(test)]
    return Arc::new(|_, _, _| None);
    #[cfg(not(test))]
    Arc::new(|host, reason, again| {
        let failure = shelbi_ssh::failure::classify_failure(None, reason);
        let name = shelbi_app::remote_window::bare_host(host);
        shelbi_orchestrator::diagnosis::explain(host, name, &failure, again)
    })
}

/// A finished bootstrap: its result, and its events (the daemon's relaunch
/// and detach pushes still arrive on them).
pub type Booted = (Ready, async_channel::Receiver<BootstrapEvent>);

/// The daemon start for a project opened from the launch window: a
/// bootstrap run, blocking until it is ready or fails. The run is kept for
/// the window to share ([`BootstrapDaemon::take`]).
pub struct BootstrapDaemon {
    client_id: String,
    booted: Mutex<Option<Booted>>,
}

impl BootstrapDaemon {
    pub fn new(client_id: String) -> Self {
        BootstrapDaemon {
            client_id,
            booted: Mutex::new(None),
        }
    }

    /// The finished run, once [`DaemonStarter::ensure_running`] succeeded.
    pub fn take(&self) -> Option<Booted> {
        self.booted.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

impl DaemonStarter for BootstrapDaemon {
    fn ensure_running(&self) -> Result<(), String> {
        let events = Bootstrap::spawn_as(SystemPlatform::default(), APP_VERSION.to_string(), self.client_id.clone());
        while let Ok(event) = events.recv_blocking() {
            match event {
                BootstrapEvent::State(BootstrapState::Ready(ready)) => {
                    *self.booted.lock().unwrap_or_else(|p| p.into_inner()) = Some((ready, events));
                    return Ok(());
                }
                BootstrapEvent::State(BootstrapState::Failed(failure)) => {
                    return Err(crate::views::bootstrap::failure_screen(&failure).title);
                }
                _ => {}
            }
        }
        Err("Shelbi stopped starting up.".into())
    }
}
