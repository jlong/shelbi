//! Connecting to Shelbi on another machine: the session types, the
//! [`RemoteConnector`] seam the launch screen and the Connect to Remote
//! Session dialog call, and the dialog's words.
//!
//! The real connector, over SSH with the user's own keys and config, is
//! [`super::ssh::SshRemote`]; [`FakeRemote`] stands in for it in tests.

use serde::{Deserialize, Serialize};
use shelbi_state::tailnet::ssh::ApprovalLink;

/// The dialog's name: the command and the menu item (the TUI's heading).
pub const DIALOG_TITLE: &str = "Connect to Remote Session";
/// The heading its frames draw (Figma 2541:10275):
/// the desktop dialog's.
pub const DIALOG_HEADING: &str = "Connect to remote";
/// The line under the title on the Host screen.
pub const HOST_INTRO: &str = "Connect to Shelbi running on another machine.";
/// The host field's label.
pub const HOST_LABEL: &str = "SSH host";
/// The note under the host field.
pub const HOST_HINT: &str =
    "Use an SSH alias or user@hostname. Your existing SSH keys and configuration are used.";
/// The note there instead while a sign-in waits to be approved.
pub const APPROVAL_HINT: &str = "Shelbi connects once you approve it.";
/// The Host screen's primary button, where a project is picked next.
pub const FIND_SESSIONS_LABEL: &str = "Find Sessions";
/// Both screens' secondary button.
pub const CANCEL_LABEL: &str = "Cancel";
/// The Choose session screen's button back to the Host screen.
pub const CHANGE_HOST_LABEL: &str = "Change host";
/// The button that connects, on either screen, and each row's.
pub const CONNECT_LABEL: &str = "Connect";
/// The button beside [`RemoteError::DaemonStopped`]: the one way a client
/// starts Shelbi on another machine ([`RemoteConnector::start_daemon`]).
pub const START_DAEMON_LABEL: &str = "Start Shelbi";

/// The button a native remote window offers once the user's answer to a
/// sign-in on reconnect was no ([`super::link::sign_in_refused`]): ask again.
/// The link doesn't, on its own.
pub const SIGN_IN_LABEL: &str = "Sign In";

/// The line under the title on the Choose session screen.
pub fn choose_intro(host: &str) -> String {
    format!("Choose a session on {host}.")
}

/// The Choose session screen's line beside the check.
pub fn connected_as(user: &str) -> String {
    format!("Connected as {user}")
}

/// A Shelbi project on another machine: what a session row shows, what
/// [`RemoteConnector::connect`] opens, and what the recent remote sessions
/// remember.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSession {
    /// The host as the user gave it: an SSH alias or `user@hostname`.
    pub host: String,
    /// The user Shelbi runs as on the host.
    pub user: String,
    /// The project's id on the host.
    pub project: String,
    /// The project's display name, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The project's folder on the host, as the host reports it
    /// (`~/Workspaces/shelbi`).
    pub path: String,
}

impl RemoteSession {
    /// The row's title: the display name, else the id.
    pub fn display_label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.project)
    }

    /// The row's second line, `user@host:path`. A host given as
    /// `user@hostname` isn't doubled up.
    pub fn address(&self) -> String {
        let host = self.host.rsplit_once('@').map_or(self.host.as_str(), |(_, h)| h);
        format!("{}@{host}:{}", self.user, self.path)
    }

    /// Whether `other` is the same session: the same project of the same
    /// user's Shelbi on the same host. Its folder and name may have changed.
    pub fn same_session(&self, other: &RemoteSession) -> bool {
        self.host == other.host && self.user == other.user && self.project == other.project
    }
}

/// Why a remote step failed. Each carries the line the dialog shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoteError {
    /// The host field holds something that can't be an SSH destination.
    #[error("{0}")]
    InvalidHost(String),
    /// SSH couldn't reach the host.
    #[error("Couldn't connect to {host}: {reason}")]
    Unreachable { host: String, reason: String },
    /// The host answered but wouldn't let the user in. `asked` is whether
    /// ssh could ask for a password in a dialog (then this is a wrong
    /// password or a Cancel); without one, the message says to add a key or
    /// an agent ([`shelbi_ssh::askpass::auth_failed_message`]).
    #[error("{}", shelbi_ssh::askpass::auth_failed_message(.host, .reason, *.asked))]
    AuthFailed { host: String, reason: String, asked: bool },
    /// Tailscale holds the sign-in until someone opens `link` and approves it.
    /// The `ssh` that asked waits, so trying again after that just works.
    #[error("{}: {link}", shelbi_state::tailnet::ssh::needs_approval(crate::remote_window::bare_host(.host)))]
    NeedsApproval { host: String, link: ApprovalLink },
    /// SSH doesn't trust the host's key: it changed, or it is new and the
    /// user said No (or couldn't be asked). Shelbi never accepts a key on the
    /// user's behalf.
    #[error("{host}'s host key isn't trusted. Run `ssh {host}` in a terminal once to check and accept it.")]
    HostKey { host: String },
    /// The host answered, but has no Shelbi to connect to.
    #[error("Shelbi isn't installed on {host}.")]
    NoShelbi { host: String },
    /// The host's Shelbi can't talk to this one: from before it could list its
    /// projects, or so new that its listing is another shape. Any other
    /// version connects, and its features say how its projects open.
    #[error("Shelbi on {host} is {remote}, and this machine has {local}. Update Shelbi on {}.",
        older_side(host, local, remote))]
    VersionMismatch {
        host: String,
        local: String,
        remote: String,
        /// Whether Update Shelbi fixes it: the host's is an older copy that
        /// Shelbi manages there ([`super::setup::update_for`]).
        update: bool,
    },
    /// Shelbi is installed on the host but its daemon isn't running. A
    /// client offers [`START_DAEMON_LABEL`] rather than starting it unasked.
    #[error("Shelbi isn't running on {host}.")]
    DaemonStopped { host: String },
    /// A native window's host changed while the window was away, and no longer
    /// shares what a window needs: the window no longer talks to it, and
    /// offers [`REOPEN_LABEL`], which decides again
    /// ([`crate::remote_window::reconnect_check`]).
    #[error("{message}")]
    NoLongerNative { host: String, message: String },
    /// Anything else, already worded for the dialog.
    #[error("{0}")]
    Failed(String),
}

/// The machine to update when `host`'s `remote` version and this one's `local`
/// can't talk.
fn older_side<'a>(host: &'a str, local: &str, remote: &str) -> &'a str {
    match shelbi_remote_api::window::older(local, remote) {
        true => "this machine",
        false => host,
    }
}

impl RemoteError {
    /// The line a client shows for it: the error, after what Tailscale says about
    /// the host when that is that it's offline. It only looks at a file.
    pub fn said(&self) -> String {
        let offline = match self {
            RemoteError::Unreachable { host, .. } => {
                shelbi_state::tailnet::offline_line(host, crate::remote_window::bare_host(host))
            }
            _ => None,
        };
        offline.map_or_else(|| self.to_string(), |offline| format!("{offline} {self}"))
    }

    /// What a client offers to do about it on the host: Install Shelbi, or
    /// Update Shelbi. `None` when neither would help.
    pub fn setup(&self) -> Option<super::setup::SetupKind> {
        use super::setup::SetupKind;
        match self {
            RemoteError::NoShelbi { .. } => Some(SetupKind::Install),
            RemoteError::VersionMismatch { remote, update: true, .. } => {
                Some(SetupKind::Update { from: remote.clone() })
            }
            _ => None,
        }
    }
}

/// The button a native remote window offers once its host no longer opens
/// natively ([`RemoteError::NoLongerNative`]): open the project again, in
/// whichever window the host gets now.
pub const REOPEN_LABEL: &str = "Reopen";

/// The host field's text as an SSH destination: trimmed, and refused when
/// it is empty, holds whitespace, or starts with `-` (which `ssh` would read
/// as an option).
pub fn validate_host(host: &str) -> Result<String, RemoteError> {
    let host = host.trim();
    if host.is_empty() {
        return Err(RemoteError::InvalidHost("Enter an SSH host.".into()));
    }
    if host.starts_with('-') || host.chars().any(char::is_whitespace) {
        return Err(RemoteError::InvalidHost(format!(
            "“{host}” isn't an SSH alias or user@hostname."
        )));
    }
    Ok(host.to_string())
}

/// How a client reaches Shelbi on another machine. Both calls block (they
/// run `ssh`), so a client makes them off its UI thread.
pub trait RemoteConnector: Send + Sync {
    /// Log in to `host` and list its Shelbi sessions: the user Shelbi runs as
    /// there, and its projects.
    fn find_sessions(&self, host: &str) -> Result<(String, Vec<RemoteSession>), RemoteError>;

    /// Check that `session` can be opened right now: the host answers, its
    /// Shelbi still has the project, and its daemon is running
    /// ([`RemoteError::DaemonStopped`] otherwise; never started here). A
    /// session with an empty project is the machine itself (a switcher pick
    /// on a host that may have no projects): only the daemon is checked. The
    /// client then opens the session's terminal
    /// ([`super::ssh::terminal_command`]).
    fn connect(&self, session: &RemoteSession) -> Result<(), RemoteError>;

    /// Start Shelbi's daemon on `host`, the way a client there would. Only
    /// ever on the user's say-so ([`START_DAEMON_LABEL`]).
    fn start_daemon(&self, host: &str) -> Result<(), RemoteError>;

    /// Log in to `host` and read its whole listing (`shelbi remote list
    /// --json`): its version and the protocols it speaks, which decide
    /// whether a project there opens in a native window
    /// ([`super::RemoteListing::window_decision`]), and its projects (a
    /// native window's project switcher). Starts nothing. A connector that
    /// can't read one answers [`RemoteError::Failed`], and the project opens
    /// in the terminal view.
    fn listing(&self, host: &str) -> Result<super::RemoteListing, RemoteError> {
        Err(RemoteError::Failed(format!("Shelbi couldn't read {host}'s listing.")))
    }
}

/// A host's Shelbi version and the window features it lists.
type FarVersion = (String, Option<Vec<super::window::WindowFeature>>);

/// A scripted [`RemoteConnector`] for tests: hosts answer what they were
/// given, and every search and connection is recorded.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct FakeRemote {
    hosts: std::sync::Mutex<std::collections::HashMap<String, FakeHost>>,
    connect_error: std::sync::Mutex<Option<RemoteError>>,
    stopped: std::sync::Mutex<std::collections::HashSet<String>>,
    searched: std::sync::Mutex<Vec<String>>,
    /// The hosts asked for their listing, in order.
    listed: std::sync::Mutex<Vec<String>>,
    connected: std::sync::Mutex<Vec<RemoteSession>>,
    started: std::sync::Mutex<Vec<String>>,
    /// Hosts whose listing names another version or other features.
    versions: std::sync::Mutex<std::collections::HashMap<String, FarVersion>>,
    /// `(host, project)` pairs whose listing marks the project open.
    open: std::sync::Mutex<std::collections::HashSet<(String, String)>>,
    /// The hosts that say how their own app's tabs are ordered.
    tab_orders: std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
    /// The project selected in each host's own app, where it says.
    selected_tabs: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// The tabs of each host's own app with its shells, where it says.
    open_tabs: std::sync::Mutex<std::collections::HashMap<String, FakeTabs>>,
    /// Hosts whose `shelbi` is the copy Shelbi manages there.
    managed: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// What [`FakeRemote::set_far_tabs`] was given: the shells, the order and the
/// selected tab.
#[cfg(any(test, feature = "test-support"))]
type FakeTabs = (Vec<super::RemoteShell>, Vec<super::RemoteTab>, Option<super::RemoteTab>);

#[cfg(any(test, feature = "test-support"))]
type FakeHost = Result<(String, Vec<RemoteSession>), RemoteError>;

#[cfg(any(test, feature = "test-support"))]
impl FakeRemote {
    pub fn new() -> FakeRemote {
        FakeRemote::default()
    }

    /// `host` logs in as `user` and lists `projects` (id, folder).
    pub fn with_host(self, host: &str, user: &str, projects: &[(&str, &str)]) -> FakeRemote {
        let sessions = projects
            .iter()
            .map(|(project, path)| RemoteSession {
                host: host.to_string(),
                user: user.to_string(),
                project: project.to_string(),
                label: None,
                path: path.to_string(),
            })
            .collect();
        self.lock_hosts().insert(host.to_string(), Ok((user.to_string(), sessions)));
        self
    }

    /// Searching `host` fails with `error`.
    pub fn with_failing_host(self, host: &str, error: RemoteError) -> FakeRemote {
        self.lock_hosts().insert(host.to_string(), Err(error));
        self
    }

    /// [`Self::with_failing_host`] on a fake already in use: `host` stops
    /// answering (its listing and search fail with `error`) until
    /// [`Self::add_host`] gives it projects again.
    pub fn set_failing(&self, host: &str, error: RemoteError) {
        self.lock_hosts().insert(host.to_string(), Err(error));
    }

    /// `host`'s daemon isn't running: connecting there fails with
    /// [`RemoteError::DaemonStopped`] until [`RemoteConnector::start_daemon`].
    pub fn with_stopped_daemon(self, host: &str) -> FakeRemote {
        self.stopped
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.to_string());
        self
    }

    /// [`Self::with_host`] on a fake already in use (a second far host).
    pub fn add_host(&self, host: &str, user: &str, projects: &[(&str, &str)]) {
        let sessions = projects
            .iter()
            .map(|(project, path)| RemoteSession {
                host: host.to_string(),
                user: user.to_string(),
                project: project.to_string(),
                label: None,
                path: path.to_string(),
            })
            .collect();
        self.lock_hosts().insert(host.to_string(), Ok((user.to_string(), sessions)));
    }

    /// [`Self::with_failing_host`] on a fake already in use: reaching `host`
    /// (its listing, a search) fails with `error` until [`Self::add_host`]
    /// lists it again.
    pub fn fail_host(&self, host: &str, error: RemoteError) {
        self.lock_hosts().insert(host.to_string(), Err(error));
    }

    /// [`Self::with_stopped_daemon`] on a fake already in use: `host`'s
    /// daemon stopped (`true`) or runs again (`false`) while a window had it
    /// open.
    pub fn set_stopped(&self, host: &str, stopped: bool) {
        let mut set = self.stopped.lock().unwrap_or_else(|p| p.into_inner());
        if stopped {
            set.insert(host.to_string());
        } else {
            set.remove(host);
        }
    }

    /// Every connect fails with `error`.
    pub fn failing_connect(self, error: RemoteError) -> FakeRemote {
        *self.connect_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(error);
        self
    }

    /// `host` runs Shelbi `version`, listing `features` (`None`: a Shelbi
    /// from before the lists). Unset, a host runs exactly this
    /// build.
    pub fn with_far_version(self, host: &str, version: &str, features: Option<Vec<super::window::WindowFeature>>) -> FakeRemote {
        self.versions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.to_string(), (version.to_string(), features));
        self
    }

    /// [`Self::with_far_version`] on a fake already in use: `host` was
    /// upgraded (or downgraded) while a window had it open.
    pub fn set_far_version(&self, host: &str, version: &str, features: Option<Vec<super::window::WindowFeature>>) {
        self.versions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.to_string(), (version.to_string(), features));
    }

    /// `host` runs the `shelbi` that Shelbi manages there, so an older one can
    /// be updated ([`super::RemoteListing::setup`]). Unset, it's someone's own.
    pub fn set_managed(&self, host: &str) {
        self.managed.lock().unwrap_or_else(|p| p.into_inner()).insert(host.to_string());
    }

    /// `host`'s listing marks `project` open (`true`) or closed, as its
    /// `shelbi remote list --json` would ([`super::ssh::RemoteProject::open`]).
    pub fn set_far_open(&self, host: &str, project: &str, open: bool) {
        let key = (host.to_string(), project.to_string());
        let mut set = self.open.lock().unwrap_or_else(|p| p.into_inner());
        if open {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }

    /// `host`'s listing says its own app has its tabs in the order `names`
    /// ([`super::RemoteListing::tab_order`]). Unset, it says nothing, as an
    /// older Shelbi.
    pub fn set_far_tab_order(&self, host: &str, names: &[&str]) {
        self.tab_orders
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.to_string(), names.iter().map(|n| n.to_string()).collect());
    }

    /// `host`'s listing says `name` is the project selected in its own app
    /// ([`super::RemoteListing::selected_tab`]).
    pub fn set_far_selected(&self, host: &str, name: &str) {
        self.selected_tabs.lock().unwrap_or_else(|p| p.into_inner()).insert(host.to_string(), name.to_string());
    }

    /// `host`'s listing says its own app has these `tabs`, shells too, with
    /// `selected` selected ([`super::RemoteListing::open_tabs`]), and marks
    /// exactly their projects open. Unset, it says nothing of shells, as an
    /// older Shelbi.
    pub fn set_far_tabs(
        &self,
        host: &str,
        shells: &[super::RemoteShell],
        tabs: &[super::RemoteTab],
        selected: Option<super::RemoteTab>,
    ) {
        {
            let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
            open.retain(|(h, _)| h != host);
            open.extend(tabs.iter().filter_map(|tab| match tab {
                super::RemoteTab::Project(name) => Some((host.to_string(), name.clone())),
                super::RemoteTab::Shell(_) => None,
            }));
        }
        let theirs = (shells.to_vec(), tabs.to_vec(), selected);
        self.open_tabs.lock().unwrap_or_else(|p| p.into_inner()).insert(host.to_string(), theirs);
    }

    /// How many times `host` was asked for its listing.
    pub fn listings(&self, host: &str) -> usize {
        self.listed.lock().unwrap_or_else(|p| p.into_inner()).iter().filter(|h| *h == host).count()
    }

    /// The hosts searched, in order.
    pub fn searched(&self) -> Vec<String> {
        self.searched.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The sessions connected to, in order.
    pub fn connected(&self) -> Vec<RemoteSession> {
        self.connected.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The hosts whose daemon was started, in order.
    pub fn started(&self) -> Vec<String> {
        self.started.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn lock_hosts(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, FakeHost>> {
        self.hosts.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl RemoteConnector for FakeRemote {
    fn find_sessions(&self, host: &str) -> Result<(String, Vec<RemoteSession>), RemoteError> {
        let host = validate_host(host)?;
        self.searched
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(host.clone());
        self.lock_hosts().get(&host).cloned().unwrap_or_else(|| {
            Err(RemoteError::Unreachable {
                host: host.clone(),
                reason: "Could not resolve hostname".into(),
            })
        })
    }

    fn connect(&self, session: &RemoteSession) -> Result<(), RemoteError> {
        if let Some(error) = self.connect_error.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            return Err(error);
        }
        // As [`super::SshRemote`]: a listed host must still have the project
        // (an empty one is the machine itself).
        if let Some(Ok((_, sessions))) = self.lock_hosts().get(&session.host) {
            if !session.project.is_empty() && !sessions.iter().any(|s| s.project == session.project) {
                return Err(RemoteError::Failed(format!(
                    "{} has no Shelbi project named {}.",
                    session.host, session.project
                )));
            }
        }
        if self.stopped.lock().unwrap_or_else(|p| p.into_inner()).contains(&session.host) {
            return Err(RemoteError::DaemonStopped {
                host: session.host.clone(),
            });
        }
        self.connected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(session.clone());
        Ok(())
    }

    fn start_daemon(&self, host: &str) -> Result<(), RemoteError> {
        let host = validate_host(host)?;
        if let Some(Err(error)) = self.lock_hosts().get(&host) {
            return Err(error.clone());
        }
        self.stopped.lock().unwrap_or_else(|p| p.into_inner()).remove(&host);
        self.started.lock().unwrap_or_else(|p| p.into_inner()).push(host);
        Ok(())
    }

    fn listing(&self, host: &str) -> Result<super::RemoteListing, RemoteError> {
        let host = validate_host(host)?;
        self.listed.lock().unwrap_or_else(|p| p.into_inner()).push(host.clone());
        let (user, sessions) = self.lock_hosts().get(&host).cloned().unwrap_or_else(|| {
            Err(RemoteError::Unreachable {
                host: host.clone(),
                reason: "Could not resolve hostname".into(),
            })
        })?;
        let (version, features) = self
            .versions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&host)
            .cloned()
            .unwrap_or_else(|| (env!("CARGO_PKG_VERSION").to_string(), Some(super::window::current())));
        let open = self.open.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let tabs = self.open_tabs.lock().unwrap_or_else(|p| p.into_inner()).get(&host).cloned();
        let (shells, open_tabs, open_selected) = match tabs {
            Some((shells, tabs, selected)) => (shells, Some(tabs), selected),
            None => (Vec::new(), None, None),
        };
        Ok(super::RemoteListing {
            protocol: super::ssh::REMOTE_PROTOCOL,
            version,
            user,
            daemon_running: !self.stopped.lock().unwrap_or_else(|p| p.into_inner()).contains(&host),
            projects: sessions
                .into_iter()
                .map(|s| super::ssh::RemoteProject {
                    open: open.contains(&(host.clone(), s.project.clone())),
                    name: s.project,
                    label: s.label,
                    path: s.path,
                })
                .collect(),
            tab_order: self.tab_orders.lock().unwrap_or_else(|p| p.into_inner()).get(&host).cloned(),
            selected_tab: self.selected_tabs.lock().unwrap_or_else(|p| p.into_inner()).get(&host).cloned(),
            shells,
            open_tabs,
            open_selected,
            native: features.is_some().then(super::NativeCapability::current),
            features,
            binary: self
                .managed
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&host)
                .then(|| "/home/me/.shelbi/bin/shelbi".to_string()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fake_in_use_takes_a_second_host_and_stops_and_starts_its_daemon() {
        let fake = FakeRemote::new().with_host("devbox", "jlong", &[("far", "~/far")]);
        fake.add_host("mac2", "jlong", &[("api", "~/api")]);
        assert_eq!(fake.find_sessions("mac2").unwrap().1[0].project, "api");
        assert_eq!(fake.listing("mac2").unwrap().projects[0].name, "api");

        let devbox = session("devbox", "jlong", "far");
        fake.fail_host("mac2", RemoteError::NoShelbi { host: "mac2".into() });
        assert!(matches!(fake.listing("mac2"), Err(RemoteError::NoShelbi { .. })));
        fake.add_host("mac2", "jlong", &[("api", "~/api")]);
        assert!(fake.listing("mac2").is_ok(), "listed again");

        fake.set_stopped("devbox", true);
        assert!(matches!(fake.connect(&devbox), Err(RemoteError::DaemonStopped { .. })));
        fake.set_stopped("devbox", false);
        assert!(fake.connect(&devbox).is_ok());
        fake.set_stopped("devbox", true);
        fake.start_daemon("devbox").unwrap();
        assert!(fake.connect(&devbox).is_ok(), "started");

        // It stops answering, then answers again with its projects.
        let down = RemoteError::Unreachable { host: "mac2".into(), reason: "timed out".into() };
        fake.set_failing("mac2", down.clone());
        assert_eq!(fake.listing("mac2").unwrap_err(), down);
        fake.add_host("mac2", "jlong", &[("web", "~/web")]);
        assert_eq!(fake.listing("mac2").unwrap().projects[0].name, "web");
    }

    fn session(host: &str, user: &str, project: &str) -> RemoteSession {
        RemoteSession {
            host: host.into(),
            user: user.into(),
            project: project.into(),
            label: None,
            path: format!("~/Workspaces/{project}"),
        }
    }

    #[test]
    fn a_row_reads_user_at_host_colon_path() {
        let mut s = session("devbox", "jlong", "shelbi");
        assert_eq!(s.address(), "jlong@devbox:~/Workspaces/shelbi");
        assert_eq!(s.display_label(), "shelbi");
        s.label = Some("Shelbi".into());
        assert_eq!(s.display_label(), "Shelbi");
        // A host typed as user@hostname keeps one user in the address.
        let s = session("jlong@build-server", "jlong", "web");
        assert_eq!(s.address(), "jlong@build-server:~/Workspaces/web");
    }

    #[test]
    fn same_session_ignores_folder_and_name() {
        let a = session("devbox", "jlong", "shelbi");
        let mut moved = a.clone();
        moved.path = "/srv/shelbi".into();
        moved.label = Some("Shelbi".into());
        assert!(a.same_session(&moved));
        assert!(!a.same_session(&session("devbox", "root", "shelbi")));
        assert!(!a.same_session(&session("build", "jlong", "shelbi")));
        assert!(!a.same_session(&session("devbox", "jlong", "web")));
    }

    #[test]
    fn hosts_that_could_be_ssh_options_are_refused() {
        assert_eq!(validate_host("  devbox \n").unwrap(), "devbox");
        assert_eq!(validate_host("jlong@10.0.0.4").unwrap(), "jlong@10.0.0.4");
        assert!(matches!(validate_host("   "), Err(RemoteError::InvalidHost(_))));
        assert!(matches!(validate_host("-oProxyCommand=x"), Err(RemoteError::InvalidHost(_))));
        assert!(matches!(validate_host("dev box"), Err(RemoteError::InvalidHost(_))));
    }

    #[test]
    fn the_fake_answers_scripted_hosts_and_records_calls() {
        let fake = FakeRemote::new()
            .with_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")])
            .with_failing_host("down", RemoteError::NoShelbi { host: "down".into() });

        let (user, sessions) = fake.find_sessions(" devbox ").unwrap();
        assert_eq!(user, "jlong");
        assert_eq!(sessions, vec![session("devbox", "jlong", "shelbi")]);
        assert_eq!(
            fake.find_sessions("down").unwrap_err().to_string(),
            "Shelbi isn't installed on down."
        );
        assert!(matches!(
            fake.find_sessions("nowhere"),
            Err(RemoteError::Unreachable { .. })
        ));
        assert_eq!(fake.searched(), vec!["devbox", "down", "nowhere"]);

        fake.connect(&sessions[0]).unwrap();
        assert_eq!(fake.connected(), sessions);

        let refusing = FakeRemote::new().failing_connect(RemoteError::Failed("no".into()));
        assert!(refusing.connect(&sessions[0]).is_err());
        assert!(refusing.connected().is_empty());
    }

    #[test]
    fn the_fake_refuses_a_stopped_daemon_until_asked_to_start_it() {
        let fake = FakeRemote::new()
            .with_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")])
            .with_stopped_daemon("devbox");
        let (_, sessions) = fake.find_sessions("devbox").unwrap();
        assert_eq!(
            fake.connect(&sessions[0]),
            Err(RemoteError::DaemonStopped { host: "devbox".into() })
        );
        assert!(fake.started().is_empty(), "connecting never starts a daemon");
        fake.start_daemon("devbox").unwrap();
        assert_eq!(fake.started(), vec!["devbox"]);
        fake.connect(&sessions[0]).unwrap();
        assert_eq!(fake.connected(), sessions);
    }

    #[test]
    fn every_error_reads_as_a_sentence_naming_the_host() {
        let cases = [
            (
                RemoteError::AuthFailed { host: "devbox".into(), reason: "Permission denied (publickey)".into(), asked: true },
                "Couldn't sign in to devbox: Permission denied (publickey).",
            ),
            (
                RemoteError::AuthFailed { host: "devbox".into(), reason: "Permission denied (publickey,password).".into(), asked: false },
                "Couldn't sign in to devbox: Permission denied (publickey,password). If it wants a password or a key passphrase, Shelbi can't ask for one here: add an SSH key for it (`ssh-copy-id devbox`), or load yours into the agent with `ssh-add`.",
            ),
            (
                RemoteError::HostKey { host: "devbox".into() },
                "devbox's host key isn't trusted. Run `ssh devbox` in a terminal once to check and accept it.",
            ),
            (
                RemoteError::VersionMismatch { host: "devbox".into(), local: "0.42.0".into(), remote: "0.39.1".into(), update: false },
                "Shelbi on devbox is 0.39.1, and this machine has 0.42.0. Update Shelbi on devbox.",
            ),
            (RemoteError::DaemonStopped { host: "devbox".into() }, "Shelbi isn't running on devbox."),
        ];
        for (error, line) in cases {
            assert_eq!(error.to_string(), line);
        }
    }

    #[test]
    fn the_dialog_lines_name_the_host_and_user() {
        assert_eq!(choose_intro("build-server"), "Choose a session on build-server.");
        assert_eq!(connected_as("jlong"), "Connected as jlong");
    }

    #[test]
    fn the_fake_listing_marks_the_projects_set_open() {
        let fake = FakeRemote::new()
            .with_host("devbox", "jlong", &[("api", "~/api"), ("web", "~/web")])
            .with_host("other", "jlong", &[("api", "~/api")]);
        let open = |host: &str| -> Vec<(String, bool)> {
            let listing = fake.listing(host).unwrap();
            listing.projects.into_iter().map(|p| (p.name, p.open)).collect()
        };
        assert_eq!(open("devbox"), [("api".into(), false), ("web".into(), false)]);
        fake.set_far_open("devbox", "api", true);
        assert_eq!(open("devbox"), [("api".into(), true), ("web".into(), false)]);
        // Per host: the same project elsewhere stays closed.
        assert_eq!(open("other"), [("api".into(), false)]);
        fake.set_far_open("devbox", "api", false);
        assert_eq!(open("devbox"), [("api".into(), false), ("web".into(), false)]);
    }
}
