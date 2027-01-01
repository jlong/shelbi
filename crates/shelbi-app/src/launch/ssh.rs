//! The real [`RemoteConnector`]: Shelbi on another machine, over the user's
//! own `ssh`.
//!
//! Every step is one `ssh <host>` running a short `sh` script on the far
//! side. The script finds the host's `shelbi` the way `shelbi machine setup`
//! does (the interactive login shell's PATH, then `~/.shelbi/bin/shelbi`) and
//! asks it `shelbi remote list --json` ([`RemoteListing`]): the user it runs
//! as, its version, whether its daemon is running, and its projects.
//!
//! - **Credentials.** `ssh` signs in with the user's keys, agent and
//!   `~/.ssh/config`. When it needs more (a password, a key passphrase, a
//!   one-time code, a new host key to accept) and a system dialog can be
//!   shown ([`SshAuth::detect`]: macOS in a GUI login session), it asks
//!   through OpenSSH's askpass mechanism ([`shelbi_ssh::askpass`]): ssh's own
//!   prompt in a native dialog with a hidden field, the answer handed
//!   straight to ssh, never logged or stored. Cancel fails the step with
//!   [`RemoteError::AuthFailed`]. Where no dialog is possible ssh runs with
//!   `BatchMode=yes` and never prompts; a host that wants a password fails
//!   with [`RemoteError::AuthFailed`] saying to add a key or an agent. Time
//!   a dialog is open doesn't count against a step's deadline. Shelbi stores
//!   nothing but the host as typed (in the recent remote sessions).
//! - **One sign-in.** Every step shares a ControlMaster
//!   ([`remote_control_path`], kept for [`CONTROL_PERSIST`] after the last
//!   use), so the user is asked once: the later steps, the session's terminal
//!   and a native window's relay link ride the connection the first one
//!   opened.
//! - **No hub forward.** Unlike the hub's own machine connections
//!   (`shelbi_ssh`), these never carry the `-R` forward of this machine's hub
//!   socket: the far side has its own Shelbi, and its `hub.sock` must stay its
//!   own. The shared connection isn't the hub's (its own path, `r-%C`), and
//!   the steps and the relay clear any forward in the user's `~/.ssh/config`
//!   ([`NO_FORWARDS`]), so a connection they open carries none.
//! - **The daemon.** Finding and connecting only read; the far daemon is
//!   started only by [`RemoteConnector::start_daemon`], which a client calls
//!   when the user asks ([`super::remote::START_DAEMON_LABEL`]).
//! - **Opening a session** runs the host's own TUI for the project in a
//!   terminal ([`terminal_command`]); the far side keeps every session
//!   running when the connection drops, so a client reconnects by running it
//!   again ([`exit_meaning`]).
//!
//! The transport is a seam ([`SshTransport`]): tests drive [`SshRemote`]
//! through a scripted fake and never reach a real host.

use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use shelbi_remote_api::window::{self, Refusal, Side, Update, WindowAgreement, WindowFeature};
use shelbi_remote_api::Missing;
use shelbi_ssh::failure::tailscale_line;
use shelbi_ssh::{approval_of, connection_opts, has_tailscale_server, AT_INFO};
use shelbi_state::tailnet::ssh::{in_force, wrong_tailnet_key};

use super::remote::{validate_host, RemoteConnector, RemoteError, RemoteSession};
use super::setup::SetupKind;
use crate::panes::{PaneId, SavedLayout};

/// The `remote list --json` shape this Shelbi reads. A host speaking another
/// is refused as a version mismatch.
pub const REMOTE_PROTOCOL: u32 = 1;

/// How long one `ssh` step may take before it is abandoned as unreachable.
/// Generous, since the far side starts an interactive login shell.
pub const STEP_DEADLINE: Duration = Duration::from_secs(25);

/// How long starting the far daemon may take (it waits for the socket).
pub const START_DEADLINE: Duration = Duration::from_secs(45);

/// What `ssh` exits with when the connection itself failed (or dropped).
pub const SSH_CONNECTION_LOST: i32 = 255;

/// The options every remote-session `ssh` runs with, however it signs in.
/// The keepalives turn a dead link into exit [`SSH_CONNECTION_LOST`] within
/// about a minute instead of a hang. The user's `~/.ssh/config` supplies
/// everything else.
const COMMON_OPTIONS: &[&str] = &[
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=4",
    "-o",
    "LogLevel=ERROR",
];

/// How long the shared connection outlives its last step, terminal or relay
/// link. OpenSSH only counts this down while nothing rides the connection, so
/// it never ends a link that is up.
pub const CONTROL_PERSIST: &str = "600";

/// Set up none of the forwards in the user's `~/.ssh/config`. The steps and
/// the relay need none, and the relay keeps the shared connection alive for
/// as long as its window is open, so one a step opened must not carry them.
const NO_FORWARDS: [&str; 2] = ["-o", "ClearAllForwardings=yes"];

/// How a remote-session `ssh` signs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshAuth {
    /// Keys, agent and config only: `BatchMode=yes` turns any password or
    /// passphrase prompt into a failure.
    Batch,
    /// ssh may ask the user, through this askpass dialog.
    Ask(shelbi_ssh::askpass::Askpass),
}

impl SshAuth {
    /// [`SshAuth::Ask`] where a system dialog can be shown, else
    /// [`SshAuth::Batch`].
    pub fn detect() -> SshAuth {
        shelbi_ssh::askpass::Askpass::available().map_or(SshAuth::Batch, SshAuth::Ask)
    }

    /// This sign-in for `host` (as the user typed it), which the dialog
    /// names.
    pub fn for_host(self, host: &str) -> SshAuth {
        match self {
            SshAuth::Batch => SshAuth::Batch,
            SshAuth::Ask(askpass) => SshAuth::Ask(askpass.with_host(host)),
        }
    }

    /// The askpass setup, when ssh may ask.
    pub fn askpass(&self) -> Option<&shelbi_ssh::askpass::Askpass> {
        match self {
            SshAuth::Batch => None,
            SshAuth::Ask(askpass) => Some(askpass),
        }
    }
}

/// The `-o` options a remote-session `ssh` to `host` runs with: how Shelbi
/// signs in to it now ([`connection_opts`], nothing with the user's keys),
/// `BatchMode=yes` for [`SshAuth::Batch`] (an explicit `BatchMode=no` when it may ask), the
/// [`COMMON_OPTIONS`], and the shared connection on `control_path` when
/// there is one.
pub fn ssh_options(host: &str, auth: &SshAuth, control_path: Option<&str>) -> Vec<String> {
    let batch = match auth {
        SshAuth::Batch => "BatchMode=yes",
        SshAuth::Ask(_) => "BatchMode=no",
    };
    let mut options = connection_opts(host);
    options.extend(["-o".into(), batch.into()]);
    options.extend(COMMON_OPTIONS.iter().map(|o| o.to_string()));
    if let Some(path) = control_path {
        options.extend([
            "-o".to_string(),
            "ControlMaster=auto".to_string(),
            "-o".to_string(),
            format!("ControlPersist={CONTROL_PERSIST}"),
            "-o".to_string(),
            format!("ControlPath={path}"),
        ]);
    }
    options
}

/// Where the remote-session connections are shared: Shelbi's ssh directory,
/// as `r-%C` (OpenSSH's connection hash, so the path stays short). Apart from
/// the hub's own machine connections (`%C` in the same directory), which
/// carry a forward of this machine's hub that a remote session must not.
/// `None` when the directory can't be made (each step then signs in alone).
pub fn remote_control_path() -> Option<String> {
    shelbi_state::ensure_ssh_control_dir().ok()?;
    let dir = shelbi_state::ssh_control_dir().ok()?;
    Some(remote_control_path_in(&dir))
}

fn remote_control_path_in(dir: &std::path::Path) -> String {
    format!("{}/r-%C", dir.display())
}

/// One project in a [`RemoteListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProject {
    /// The project's id.
    pub name: String,
    /// Its display name, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Its folder, with the host's home shown as `~`.
    pub path: String,
    /// Whether the project is open on its machine (recorded open: running
    /// in some window or terminal there), read from the same open set the
    /// desktop's tabs follow ([`shelbi_state::list_open_projects`]). A
    /// window switched to the machine for the first time starts on these.
    /// Always written; `false` in a listing from a host that predates it.
    /// Additive, so [`REMOTE_PROTOCOL`] is unchanged.
    #[serde(default)]
    pub open: bool,
}

/// The protocols a host's Shelbi speaks for a native remote window (one that
/// reads, commands and streams the far project over a [`relay_command`]
/// link instead of running the far TUI in a terminal). Advertised in the
/// [`RemoteListing`] for clients up to 0.18, which open natively only on an
/// exact match. Since then [`RemoteListing::features`] decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeCapability {
    /// The relay channel protocol (`shelbi_proto::RELAY_PROTOCOL_VERSION`).
    pub relay: u16,
    /// The daemon control protocol (`shelbi_proto::control::CONTROL_PROTOCOL_VERSION`).
    pub control: u32,
    /// The relay `query` messages ([`crate::source::wire::QUERY_PROTOCOL_VERSION`]).
    pub query: u32,
}

impl NativeCapability {
    /// What this build speaks.
    pub fn current() -> NativeCapability {
        NativeCapability {
            relay: shelbi_proto::RELAY_PROTOCOL_VERSION,
            control: shelbi_proto::control::CONTROL_PROTOCOL_VERSION,
            query: crate::source::wire::QUERY_PROTOCOL_VERSION,
        }
    }
}

/// What `shelbi remote list --json` prints: this machine's Shelbi, as another
/// machine's Connect to Remote Session dialog sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteListing {
    /// The listing's shape ([`REMOTE_PROTOCOL`]).
    pub protocol: u32,
    /// The `shelbi` version.
    pub version: String,
    /// The user Shelbi runs as.
    pub user: String,
    /// Whether the hub daemon is running (read without starting it).
    pub daemon_running: bool,
    /// The registered projects, most recently opened first.
    pub projects: Vec<RemoteProject>,
    /// The names of the projects with a tab in this machine's own desktop
    /// app, in its tabs' order ([`super::desktop_windows::own_tabs`]): a
    /// window on another machine puts its tabs here in it. `None` from a host
    /// with no desktop app, or that predates this. Additive, so
    /// [`REMOTE_PROTOCOL`] is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_order: Option<Vec<String>>,
    /// The project selected in that app, which a window coming here lands on.
    /// `None` as for [`Self::tab_order`]. Additive too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_tab: Option<String>,
    /// The shell tabs open in that app whose sessions still run, which a
    /// window coming here attaches to. Empty from a host that predates them.
    /// Additive too, as the two below.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "readable")]
    pub shells: Vec<RemoteShell>,
    /// That app's tabs in order, the shells in their places between the
    /// projects: [`Self::tab_order`] with [`Self::shells`]. `None` as for
    /// that one, and from a host that predates shells here.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "readable_tabs")]
    pub open_tabs: Option<Vec<RemoteTab>>,
    /// The tab selected there, a shell's too. `None` as for
    /// [`Self::open_tabs`].
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "readable_tab")]
    pub open_selected: Option<RemoteTab>,
    /// The protocols this Shelbi speaks for a native remote window, which a
    /// client up to 0.18 compares with its own. Nothing reads it since:
    /// [`Self::features`] says it. Additive, as is that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeCapability>,
    /// What this Shelbi has for a remote window, each with whether its own
    /// windows need it ([`shelbi_remote_api::window`]): both machines' lists
    /// decide whether a project here opens in full there
    /// ([`Self::window_decision`]). `None` from a host that predates it, which
    /// opens in the terminal view.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "readable_features")]
    pub features: Option<Vec<WindowFeature>>,
    /// Where the far `shelbi` is, as the probe that read this listing found
    /// it (never in the listing itself): whether Shelbi may update it
    /// ([`Self::setup`]).
    #[serde(skip)]
    pub binary: Option<String>,
}

/// A tab of a machine's own desktop app, in its [`RemoteListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTab {
    /// A project's, by name.
    Project(String),
    /// A shell's, by its [`RemoteShell::session`].
    Shell(PaneId),
}

/// A shell tab open in a machine's own desktop app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteShell {
    /// The first of its layout's sessions, which names the tab. Each session
    /// in the layout is `/pane/<id>` on that machine.
    pub session: PaneId,
    /// What its tab says.
    #[serde(default)]
    pub label: String,
    /// Whether the user gave it that label, where its file says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<bool>,
    /// Its panes.
    pub layout: SavedLayout,
}

/// The entries of a list that read as `T`: one from a newer Shelbi costs only
/// itself, not the connection.
fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Vec<T>, D::Error> {
    let entries = Vec::<serde_json::Value>::deserialize(from)?;
    Ok(entries.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect())
}

fn readable_tabs<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Vec<RemoteTab>>, D::Error> {
    readable(from).map(Some)
}

fn readable_features<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Vec<WindowFeature>>, D::Error> {
    readable(from).map(Some)
}

fn readable_tab<'de, D: Deserializer<'de>>(from: D) -> Result<Option<RemoteTab>, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(from)?).ok())
}

impl RemoteListing {
    /// This machine's listing, read from the Shelbi home. Starts nothing.
    pub fn local() -> shelbi_core::Result<RemoteListing> {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        // The open set fails soft, as the clients' own read of it does
        // (`ProjectLiveness::read`): an unreadable one lists every project
        // closed rather than refusing the listing.
        let open: std::collections::HashSet<String> = shelbi_state::list_open_projects()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let projects: Vec<RemoteProject> = shelbi_state::list_projects()?
            .into_iter()
            .map(|p| RemoteProject {
                path: super::display_path(&p.repo_path, home.as_deref()),
                label: p.display_name,
                open: open.contains(&p.name),
                name: p.name,
            })
            .collect();
        let tabs = super::desktop_windows::own_tabs();
        let is_listed = |name: &String| projects.iter().any(|p| p.name == *name);
        let tab_order = tabs.order.map(|mut names| {
            names.retain(is_listed);
            names
        });
        let selected_tab = tabs.selected.filter(is_listed);
        let shells = running_shells(tabs.shells);
        let is_open = |tab: &RemoteTab| match tab {
            RemoteTab::Project(name) => is_listed(name),
            RemoteTab::Shell(session) => shells.iter().any(|s| s.session == *session),
        };
        let open_tabs = tabs.tabs.map(|mut tabs| {
            tabs.retain(is_open);
            tabs
        });
        let open_selected = tabs.shown.filter(is_open);
        Ok(RemoteListing {
            protocol: REMOTE_PROTOCOL,
            version: env!("CARGO_PKG_VERSION").to_string(),
            user: local_user(),
            daemon_running: super::route::daemon_state() == super::DaemonState::Running,
            projects,
            tab_order,
            selected_tab,
            open_tabs,
            open_selected,
            shells,
            native: Some(NativeCapability::current()),
            features: Some(window::current()),
            binary: None,
        })
    }

    /// What Update Shelbi would do for this host: `Some` when its Shelbi is
    /// the copy Shelbi manages there and older than this build's, so that
    /// replacing it is what the full window needs.
    pub fn setup(&self) -> Option<SetupKind> {
        super::setup::update_for(self.binary.as_deref()?, &self.version, env!("CARGO_PKG_VERSION"))
    }

    /// The listing's projects as sessions on `host`.
    pub fn sessions(&self, host: &str) -> Vec<RemoteSession> {
        self.projects
            .iter()
            .map(|p| RemoteSession {
                host: host.to_string(),
                user: self.user.clone(),
                project: p.name.clone(),
                label: p.label.clone(),
                path: p.path.clone(),
            })
            .collect()
    }
}

/// Those of `shells` with a session still running here. The app may have quit
/// since it wrote them down, or the machine restarted.
fn running_shells(mut shells: Vec<RemoteShell>) -> Vec<RemoteShell> {
    if shells.is_empty() {
        return shells;
    }
    let sessions = shelbi_state::sessions_dir().ok().and_then(|root| shelbi_client::list(&root).ok()).unwrap_or_default();
    let runs = |id: &PaneId| shelbi_client::choose_session(&sessions, &crate::session::pane_session_name("", id)).is_some();
    shells.retain(|shell| shell.layout.sessions().any(runs));
    shells
}

/// Whether a project on a remote host opens in a native window (sidebar,
/// board and views read over the relay link) or in the terminal view (the far
/// TUI over `ssh -t`). [`RemoteListing::window_decision`] makes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowDecision {
    /// Both sides have what a window can't do without. What else the window
    /// may use, and what it opens without, is the agreement's to say.
    Native(Box<WindowAgreement>),
    /// Open the terminal view, saying why.
    Fallback {
        /// This build's version.
        local: String,
        /// The far Shelbi's version, from its listing.
        remote: String,
        why: Refusal,
    },
}

/// What this machine is called in a sentence.
pub fn this_machine() -> &'static str {
    if cfg!(target_os = "macos") {
        "this Mac"
    } else {
        "this computer"
    }
}

/// Which machine to update for the full window.
fn update_line(why: &Refusal, host: &str) -> String {
    match why.update() {
        Update::Here => format!("Update Shelbi on {} to get the full window.", this_machine()),
        Update::There => format!("Update Shelbi on {host} to get the full window."),
    }
}

impl WindowDecision {
    pub fn is_native(&self) -> bool {
        matches!(self, WindowDecision::Native(_))
    }

    /// What the two sides agreed on, for a native window.
    pub fn agreement(self) -> Option<WindowAgreement> {
        match self {
            WindowDecision::Native(agreement) => Some(*agreement),
            WindowDecision::Fallback { .. } => None,
        }
    }

    /// The machine to update for the full window, when that would help.
    pub fn update(&self) -> Option<Update> {
        match self {
            WindowDecision::Native(_)
            | WindowDecision::Fallback { why: Refusal::Needs { reason: Missing::TurnedOff | Missing::NotAllowed | Missing::Unsettled | Missing::Other, .. }, .. } => None,
            WindowDecision::Fallback { why, .. } => Some(why.update()),
        }
    }

    /// The one line a fallback window shows about why, naming both versions
    /// and the side to update; `None` for a native window.
    pub fn notice(&self, host: &str) -> Option<String> {
        let WindowDecision::Fallback { local, remote, why } = self else {
            return None;
        };
        let here = this_machine();
        let versions = if local == remote {
            format!("Shelbi on {host} and {here} are both {local}")
        } else {
            format!("Shelbi on {host} is {remote} and {here} has {local}")
        };
        Some(match why {
            Refusal::TooOld => {
                format!("{versions}, so it opens in its terminal view. {}", update_line(why, host))
            }
            Refusal::Needs { feature, reason: Missing::Unsupported, .. } => format!(
                "{versions}, and they don't agree on {}, so it opens in its terminal view. {}",
                feature.title,
                update_line(why, host)
            ),
            // Not a matter of versions: nothing to update.
            Refusal::Needs { feature, .. } => format!(
                "Shelbi on {host} isn't offering {}, so it opens in its terminal view.",
                feature.title
            ),
        })
    }
}

impl RemoteListing {
    /// Whether this listing's host opens natively for this build. `host` as
    /// sentences call it.
    pub fn window_decision(&self, host: &str) -> WindowDecision {
        self.window_decision_for(host, env!("CARGO_PKG_VERSION"), window::current())
    }

    /// [`window_decision`](Self::window_decision) for a build of
    /// `local_version` that has `features`. The two lists decide and the
    /// versions never do ([`window::agree`]): native when each side has what
    /// the other can't do without.
    pub fn window_decision_for(&self, host: &str, local_version: &str, features: Vec<WindowFeature>) -> WindowDecision {
        let here = Side {
            machine: this_machine().to_string(),
            shelbi_version: local_version.to_string(),
            features: Some(features),
        };
        let there = Side {
            machine: crate::remote_window::bare_host(host).to_string(),
            shelbi_version: self.version.clone(),
            features: self.features.clone(),
        };
        match window::agree(&here, &there) {
            Ok(agreement) => WindowDecision::Native(Box::new(agreement)),
            Err(why) => WindowDecision::Fallback {
                local: local_version.to_string(),
                remote: self.version.clone(),
                why,
            },
        }
    }
}

/// The user this process runs as ([`local_user`]), for a pairing code.
pub fn local_user_name() -> String {
    local_user()
}

/// The user this process runs as: `$USER`, else `$LOGNAME`, else `id -un`
/// (Windows: else `%USERNAME%`, which is always set there).
fn local_user() -> String {
    let vars: &[&str] = if cfg!(windows) { &["USER", "LOGNAME", "USERNAME"] } else { &["USER", "LOGNAME"] };
    vars.iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|u| u.trim().to_string())
        .find(|u| !u.is_empty())
        .or_else(|| {
            let out = shelbi_core::platform::command("id").arg("-un").output().ok()?;
            let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!user.is_empty()).then_some(user)
        })
        .unwrap_or_default()
}

/// What one `ssh` step returned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshOutput {
    /// The exit code; `None` when `ssh` died on a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Whether `ssh` could ask the user ([`SshAuth::Ask`]). A sign-in that
    /// failed after asking was refused (or cancelled); one that couldn't ask
    /// may only have wanted a password.
    pub asked: bool,
}

/// Running a script on a host. The seam [`SshRemote`] drives, so tests can
/// answer for a host without one.
pub trait SshTransport: Send + Sync {
    /// Run the `sh` script `script` on `host`, giving up after `deadline`.
    /// `Err` only when `ssh` couldn't be run or timed out.
    fn run(&self, host: &str, script: &str, deadline: Duration) -> std::io::Result<SshOutput>;

    /// [`Self::run`] with `stdin` fed to the script, stopped when `cancel`
    /// trips (`ErrorKind::Interrupted`). What Install Shelbi and Update run on
    /// ([`super::setup`]). A transport that can't says so.
    fn run_fed(
        &self,
        host: &str,
        script: &str,
        stdin: Option<&[u8]>,
        deadline: Duration,
        cancel: &AtomicBool,
    ) -> std::io::Result<SshOutput> {
        let _ = (host, script, stdin, deadline, cancel);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The host's `ssh` with [`ssh_options`]: asking through the dialog where it
/// can ([`SshAuth::detect`]), on the shared connection
/// ([`remote_control_path`]). The deadline doesn't count time a dialog is
/// open.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenSsh;

impl SshTransport for OpenSsh {
    fn run(&self, host: &str, script: &str, deadline: Duration) -> std::io::Result<SshOutput> {
        self.run_fed(host, script, None, deadline, &AtomicBool::new(false))
    }

    fn run_fed(
        &self,
        host: &str,
        script: &str,
        stdin: Option<&[u8]>,
        deadline: Duration,
        cancel: &AtomicBool,
    ) -> std::io::Result<SshOutput> {
        // Unsupported on a Windows hub; [`transport_error`] shows it as is.
        shelbi_ssh::ssh_supported()?;
        let auth = SshAuth::detect().for_host(host);
        let started = Instant::now();
        if let Some(refused) = not_ready(host, &auth, deadline)? {
            return Ok(refused);
        }
        let deadline = deadline.saturating_sub(started.elapsed());
        let argv = step_command(host, script, &auth, remote_control_path().as_deref());
        let mut cmd = shelbi_core::platform::command(&argv[0]);
        cmd.args(&argv[1..]);
        let out = shelbi_ssh::askpass::run_until_fed(&mut cmd, auth.askpass(), deadline, stdin, Some(cancel))?;
        Ok(SshOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            asked: auth.askpass().is_some(),
        })
    }
}

/// Before anything on the shared connection to `host`: with Tailscale's SSH
/// server there, make sure the connection is up
/// ([`shelbi_ssh::open_shared`] says why). `Some` is `ssh`'s failure to open it.
/// One that waits for an approval is an error ([`transport_error`] reads it).
/// Every other host's connection is opened by the first step.
pub(super) fn not_ready(host: &str, auth: &SshAuth, deadline: Duration) -> std::io::Result<Option<SshOutput>> {
    let control_path = remote_control_path().filter(|_| has_tailscale_server(host));
    let Some(control_path) = control_path else { return Ok(None) };
    let is_up = || control(host, &connection_opts(host), &control_path, "check").is_ok_and(|status| status.success());
    if is_up() {
        return Ok(None);
    }
    let _lock = shelbi_state::lock_ssh_master(&format!("r-{host}"));
    if is_up() {
        return Ok(None);
    }
    let argv = step_command(host, "true", auth, Some(&control_path));
    let mut open = shelbi_core::platform::command(&argv[0]);
    open.args(AT_INFO).args(&argv[1..]);
    let out = shelbi_ssh::open_shared(host, open, auth.askpass(), deadline.min(STEP_DEADLINE), &is_up)?;
    Ok((out.status.code() == Some(SSH_CONNECTION_LOST)).then(|| SshOutput {
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        asked: auth.askpass().is_some(),
        ..SshOutput::default()
    }))
}

/// Close the shared connection to `host` that was signed in with `opts`
/// ([`connection_opts`] before a change), and every terminal and link on it.
pub fn close_shared(host: &str, opts: &[String]) {
    if let Some(control_path) = remote_control_path() {
        let _ = control(host, opts, &control_path, "exit");
    }
}

/// `ssh -O <what>` for the connection to `host` on `control_path`.
fn control(host: &str, opts: &[String], control_path: &str, what: &str) -> std::io::Result<std::process::ExitStatus> {
    let mut cmd = shelbi_core::platform::command("ssh");
    cmd.args(opts).args(["-o", &format!("ControlPath={control_path}"), "-O", what, host]);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()
}

/// The `ssh` that runs one step: `script` on `host`, on the shared connection.
pub fn step_command(host: &str, script: &str, auth: &SshAuth, control_path: Option<&str>) -> Vec<String> {
    let mut argv = vec!["ssh".to_string()];
    argv.extend(ssh_options(host, auth, control_path));
    argv.extend(NO_FORWARDS.map(String::from));
    argv.extend([host.to_string(), "--".to_string(), remote_sh(script)]);
    argv
}

/// `script` as the one remote command word `ssh` hands the far login shell:
/// `sh -c '<script>'`, so the far side runs it under `sh` whatever the
/// user's shell is.
fn remote_sh(script: &str) -> String {
    format!("sh -c {}", shelbi_core::shell_escape(script))
}

// The script's answers are framed in markers, so login-shell noise around
// them is ignored.
const M_MISSING: &str = "@@shelbi-missing@@";
const M_BIN: (&str, &str) = ("@@shelbi-bin@@", "@@end-bin@@");
const M_VERSION: (&str, &str) = ("@@shelbi-version@@", "@@end-version@@");
const M_LISTING: (&str, &str) = ("@@shelbi-listing@@", "@@end-listing@@");
const M_STATUS: (&str, &str) = ("@@shelbi-status@@", "@@end-status@@");

/// The `sh` that sets `P` to the host's `shelbi`: what its interactive login
/// shell finds on PATH (a plain `ssh` command doesn't load the user's PATH),
/// else the managed `~/.shelbi/bin/shelbi`, else empty.
const FIND_SHELBI: &str = r#"SH=${SHELL:-/bin/sh}
P=$("$SH" -l -i -c 'command -v shelbi' 2>/dev/null </dev/null | tail -n 1)
case "$P" in /*) ;; *) P= ;; esac
if [ -z "$P" ] && [ -x "$HOME/.shelbi/bin/shelbi" ]; then P="$HOME/.shelbi/bin/shelbi"; fi
"#;

/// The script [`SshRemote::probe`] runs: find `shelbi`, then print its
/// version and its `remote list --json`, each framed in markers.
pub fn probe_script() -> String {
    format!(
        "{FIND_SHELBI}if [ -z \"$P\" ]; then printf '\\n{M_MISSING}\\n'; exit 0; fi
printf '\\n{}%s{}\\n' \"$P\"
printf '{}%s{}\\n' \"$(\"$P\" --version 2>/dev/null)\"
printf '{}\\n'
\"$P\" remote list --json 2>&1
S=$?
printf '\\n{}\\n{}%s{}\\n' \"$S\"
",
        M_BIN.0, M_BIN.1, M_VERSION.0, M_VERSION.1, M_LISTING.0, M_LISTING.1, M_STATUS.0, M_STATUS.1,
    )
}

/// The script [`RemoteConnector::start_daemon`] runs: find `shelbi` and start
/// its daemon the way its own clients do (`shelbi __ensure-daemon`, which
/// returns once the daemon answers).
pub fn start_script() -> String {
    format!(
        "{FIND_SHELBI}if [ -z \"$P\" ]; then printf '\\n{M_MISSING}\\n'; exit 0; fi
exec \"$P\" __ensure-daemon
"
    )
}

/// The command a client runs, in a terminal, to open `session`: the host's
/// own TUI for the project, over `ssh -t`. The far TUI attaches to the
/// project's running sessions, so running this again after a drop picks up
/// where the user left off. It rides the connection the connect steps
/// opened, so it normally signs in with nothing to ask.
pub fn terminal_command(session: &RemoteSession) -> Vec<String> {
    if cfg!(test) {
        // This crate's tests drive the reconnect loop through this: keep them
        // off the real Shelbi home and independent of the machine's GUI.
        return terminal_command_with(session, &SshAuth::Batch, None);
    }
    terminal_command_with(session, &SshAuth::detect(), remote_control_path().as_deref())
}

/// [`terminal_command`] for a given sign-in and shared connection. When ssh
/// may ask, the command starts with `env` setting the askpass variables (it
/// runs in a terminal session that only takes an argv); they name the
/// helper and say to use it, and carry nothing secret.
pub fn terminal_command_with(session: &RemoteSession, auth: &SshAuth, control_path: Option<&str>) -> Vec<String> {
    let script = format!(
        "{FIND_SHELBI}if [ -z \"$P\" ]; then echo 'Shelbi isn'\\''t installed on this machine.' >&2; exit {NO_SHELBI_EXIT}; fi
exec \"$P\" --project {}
",
        shelbi_core::shell_escape(&session.project)
    );
    let mut argv = Vec::new();
    let auth = auth.clone().for_host(&session.host);
    if let Some(askpass) = auth.askpass() {
        argv.push("env".to_string());
        argv.extend(
            askpass
                .env()
                .into_iter()
                .map(|(key, value)| format!("{key}={}", value.to_string_lossy())),
        );
    }
    argv.extend(["ssh".to_string(), "-t".to_string()]);
    argv.extend(ssh_options(&session.host, &auth, control_path));
    argv.push(session.host.clone());
    argv.push("--".to_string());
    argv.push(remote_sh(&script));
    argv
}

/// The command that opens a [`super::link::RemoteLink`] to `host`: the host's
/// own `shelbi relay` over one `ssh`, its stdio the relay channel.
///
/// It finds the far binary the way the probe does, signs in as `auth` says
/// (with the usual keepalives), and allocates no terminal.
///
/// It rides the remote-session connection on `control_path`
/// ([`remote_control_path`]), which the connect steps signed in just before,
/// so a host that only takes a password doesn't ask again. If that connection
/// is gone it opens it, and if the host refuses it another session (sshd's
/// `MaxSessions`), ssh signs in on its own; `auth` is what may ask then, once.
/// A link depends on the connection while it is up: [`CONTROL_PERSIST`] doesn't
/// run while the link rides it, and if it closes, `ssh` exits at once, so the
/// link reads as down and reconnects ([`super::link::HostLink`]).
///
/// It sets up no forward of any kind: no `-R` (this machine's `hub.sock` is
/// never exposed to the far host, and the hub's own connection, which forwards
/// it, has another path), no `-L`, and [`NO_FORWARDS`] so a forward in the
/// user's `~/.ssh/config` isn't set up either, by this `ssh` or by a connection
/// it or a connect step opens. And it never starts the far daemon: `shelbi
/// relay` only reads, and connects to the daemon's sockets when a service asks.
///
/// [`SshAuth::askpass`]'s environment isn't in the argv: run it with
/// [`super::link::RemoteLink::spawn_asking`].
pub fn relay_command(host: &str, auth: &SshAuth, control_path: Option<&str>) -> Vec<String> {
    let script = format!(
        "{FIND_SHELBI}if [ -z \"$P\" ]; then echo 'Shelbi isn'\\''t installed on this machine.' >&2; exit {NO_SHELBI_EXIT}; fi
exec \"$P\" relay
"
    );
    let mut argv = vec!["ssh".to_string(), "-T".to_string()];
    argv.extend(ssh_options(host, auth, control_path));
    argv.extend(NO_FORWARDS.map(String::from));
    argv.push(host.to_string());
    argv.push("--".to_string());
    argv.push(remote_sh(&script));
    argv
}

/// What a remote session's terminal ending means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalExit {
    /// The user quit the far TUI: close the session.
    Closed,
    /// The connection dropped (or never came up): reconnect, on the shared
    /// [`crate::session::ReconnectController`] backoff.
    ConnectionLost,
    /// The far side ran and failed: show its last line and stop.
    Failed,
}

/// How a client reads the exit code of [`terminal_command`].
pub fn exit_meaning(code: Option<i32>) -> TerminalExit {
    match code {
        Some(0) => TerminalExit::Closed,
        // A signal (ssh killed under us) is a lost link, like 255.
        Some(SSH_CONNECTION_LOST) | None => TerminalExit::ConnectionLost,
        Some(_) => TerminalExit::Failed,
    }
}

/// What a host said about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteHost {
    /// The host as given.
    pub host: String,
    /// The far `shelbi`'s path.
    pub binary: String,
    pub listing: RemoteListing,
}

impl RemoteHost {
    pub fn sessions(&self) -> Vec<RemoteSession> {
        self.listing.sessions(&self.host)
    }
}

/// The real [`RemoteConnector`]. See the module docs.
pub struct SshRemote {
    transport: Box<dyn SshTransport>,
    /// This machine's Shelbi version, which the host's must share
    /// `major.minor` with.
    local_version: String,
}

impl Default for SshRemote {
    fn default() -> Self {
        SshRemote::new()
    }
}

impl SshRemote {
    /// Over the host's `ssh`, as this build's version.
    pub fn new() -> SshRemote {
        SshRemote::with_transport(Box::new(OpenSsh), env!("CARGO_PKG_VERSION"))
    }

    pub fn with_transport(transport: Box<dyn SshTransport>, local_version: &str) -> SshRemote {
        SshRemote {
            transport,
            local_version: local_version.to_string(),
        }
    }

    /// Sign in to `host` and read its Shelbi. Every failure is one of the
    /// dialog's errors.
    pub fn probe(&self, host: &str) -> Result<RemoteHost, RemoteError> {
        let host = validate_host(host)?;
        let out = self
            .transport
            .run(&host, &probe_script(), STEP_DEADLINE)
            .map_err(|e| transport_error(&host, &e))?;
        parse_probe(&host, &out, &self.local_version)
    }
}

impl RemoteConnector for SshRemote {
    fn find_sessions(&self, host: &str) -> Result<(String, Vec<RemoteSession>), RemoteError> {
        let found = self.probe(host)?;
        Ok((found.listing.user.clone(), found.sessions()))
    }

    fn connect(&self, session: &RemoteSession) -> Result<(), RemoteError> {
        let found = self.probe(&session.host)?;
        // An empty project is the machine itself (a switcher pick on a host
        // with no projects yet): only its daemon is checked.
        if !session.project.is_empty() && !found.listing.projects.iter().any(|p| p.name == session.project) {
            return Err(RemoteError::Failed(format!(
                "{} has no Shelbi project named {}.",
                found.host, session.project
            )));
        }
        if !found.listing.daemon_running {
            return Err(RemoteError::DaemonStopped { host: found.host });
        }
        Ok(())
    }

    fn start_daemon(&self, host: &str) -> Result<(), RemoteError> {
        let host = validate_host(host)?;
        let out = self
            .transport
            .run(&host, &start_script(), START_DEADLINE)
            .map_err(|e| transport_error(&host, &e))?;
        if let Some(error) = classify_ssh_failure(&host, &out) {
            return Err(error);
        }
        if out.stdout.contains(M_MISSING) {
            return Err(RemoteError::NoShelbi { host });
        }
        if out.code != Some(0) {
            return Err(RemoteError::Failed(format!(
                "Shelbi couldn't start on {host}: {}",
                last_line(&out.stderr).unwrap_or("it exited without saying why")
            )));
        }
        Ok(())
    }

    fn listing(&self, host: &str) -> Result<RemoteListing, RemoteError> {
        self.probe(host).map(|found| found.listing)
    }
}

/// Read the probe script's answer from `host`.
pub fn parse_probe(host: &str, out: &SshOutput, local_version: &str) -> Result<RemoteHost, RemoteError> {
    if let Some(error) = classify_ssh_failure(host, out) {
        return Err(error);
    }
    let no_shelbi = || RemoteError::NoShelbi {
        host: host.to_string(),
    };
    if out.stdout.contains(M_MISSING) {
        return Err(no_shelbi());
    }
    let Some(binary) = between(&out.stdout, M_BIN).map(str::trim).filter(|b| !b.is_empty()) else {
        // The script never got as far as finding `shelbi` (a remote shell
        // that isn't `sh`-compatible, a failed exec): say what it said.
        return Err(RemoteError::Failed(format!(
            "{host} didn't answer as expected: {}",
            last_line(&out.stderr).unwrap_or("no output")
        )));
    };
    let remote_version = between(&out.stdout, M_VERSION)
        .and_then(version_of)
        .unwrap_or_else(|| "an unknown version".to_string());
    let mismatch = || RemoteError::VersionMismatch {
        host: host.to_string(),
        local: local_version.to_string(),
        remote: remote_version.clone(),
        update: super::setup::update_for(binary, &remote_version, local_version).is_some(),
    };
    let listing = between(&out.stdout, M_LISTING).unwrap_or("");
    let status = between(&out.stdout, M_STATUS).map(str::trim);
    if status != Some("0") {
        // A Shelbi from before `remote list` rejects the subcommand: too old
        // to connect to.
        if listing.contains("unrecognized subcommand") || listing.contains("unexpected argument") {
            return Err(mismatch());
        }
        return Err(RemoteError::Failed(format!(
            "Shelbi on {host} couldn't list its projects: {}",
            last_line(listing).unwrap_or("it exited without saying why")
        )));
    }
    let Some(mut listing) = json_object(listing).and_then(|j| serde_json::from_str::<RemoteListing>(j).ok())
    else {
        return Err(mismatch());
    };
    // Any version's listing is good for something: the full window when the
    // features agree, else the terminal view, which runs the far Shelbi.
    if listing.protocol != REMOTE_PROTOCOL {
        return Err(RemoteError::VersionMismatch {
            host: host.to_string(),
            local: local_version.to_string(),
            update: super::setup::update_for(binary, &listing.version, local_version).is_some(),
            remote: listing.version,
        });
    }
    listing.binary = Some(binary.to_string());
    Ok(RemoteHost {
        host: host.to_string(),
        binary: binary.to_string(),
        listing,
    })
}

/// The exit status of the scripts that look for `shelbi` on a host
/// ([`relay_command`], [`terminal_command_with`]) when they find none: the
/// shell's own "command not found".
pub const NO_SHELBI_EXIT: i32 = 127;

/// The line those scripts print on stderr before [`NO_SHELBI_EXIT`].
const NO_SHELBI_LINE: &str = "shelbi isn't installed on this machine";

/// Why a [`super::link::RemoteLink`]'s `ssh … shelbi relay` ended before the
/// relay said hello: a host with no Shelbi ([`NO_SHELBI_EXIT`], or the
/// script's line when the exit status was lost to a signal) is
/// [`RemoteError::NoShelbi`], whatever else ssh said; otherwise `ssh`'s own
/// failures ([`classify_ssh_failure`]). `None` when neither explains it.
pub fn classify_relay_failure(host: &str, out: &SshOutput) -> Option<RemoteError> {
    let no_shelbi = || RemoteError::NoShelbi { host: host.to_string() };
    // ssh exits 255 on its own failures, so 127 is the far shell's.
    if out.code == Some(NO_SHELBI_EXIT) {
        return Some(no_shelbi());
    }
    if let Some(error) = classify_ssh_failure(host, out) {
        return Some(error);
    }
    if out.stderr.to_ascii_lowercase().contains(NO_SHELBI_LINE) {
        return Some(no_shelbi());
    }
    None
}

/// `ssh`'s own failures: the connection, the sign-in, or the host key. `None`
/// when the script ran.
pub fn classify_ssh_failure(host: &str, out: &SshOutput) -> Option<RemoteError> {
    if out.code == Some(0) {
        return None;
    }
    let text = out.stderr.to_ascii_lowercase();
    let reason = || last_line(&out.stderr).unwrap_or("ssh exited without saying why").to_string();
    let host_s = host.to_string();
    if let Some(refusal) = tailscale_line(&out.stderr).filter(|_| out.code == Some(SSH_CONNECTION_LOST)) {
        return Some(RemoteError::Failed(format!("Couldn't sign in to {host}: {refusal}.")));
    }
    if HOST_KEY_MARKERS.iter().any(|m| text.contains(m)) {
        // Nothing to accept in a terminal: these keys come from Tailscale.
        if in_force(host).is_tailscale() {
            return Some(RemoteError::Failed(wrong_tailnet_key(host)));
        }
        return Some(RemoteError::HostKey { host: host_s });
    }
    if AUTH_MARKERS.iter().any(|m| text.contains(m)) {
        return Some(RemoteError::AuthFailed {
            host: host_s,
            reason: reason(),
            asked: out.asked,
        });
    }
    if out.code == Some(SSH_CONNECTION_LOST) || UNREACHABLE_MARKERS.iter().any(|m| text.contains(m)) {
        return Some(unreachable(host, &reason()));
    }
    None
}

/// A transport that got no answer: the host is unreachable, unless its sign-in
/// waits for an approval, or ssh isn't supported here at all (a Windows hub),
/// which no retry fixes.
pub(super) fn transport_error(host: &str, e: &std::io::Error) -> RemoteError {
    if let Some(link) = approval_of(e) {
        return RemoteError::NeedsApproval { host: host.to_string(), link: link.clone() };
    }
    if e.kind() == std::io::ErrorKind::Unsupported {
        return RemoteError::Failed(e.to_string());
    }
    unreachable(host, &e.to_string())
}

fn unreachable(host: &str, reason: &str) -> RemoteError {
    RemoteError::Unreachable {
        host: host.to_string(),
        reason: reason.trim_start_matches("ssh: ").trim_end_matches('.').to_string(),
    }
}

const HOST_KEY_MARKERS: &[&str] = &[
    "host key verification failed",
    "remote host identification has changed",
    "no matching host key",
];

const AUTH_MARKERS: &[&str] = &[
    "permission denied",
    "authentication failed",
    "too many authentication failures",
    "no supported authentication methods",
];

const UNREACHABLE_MARKERS: &[&str] = &[
    "could not resolve",
    "connection refused",
    "connection timed out",
    "operation timed out",
    "no route to host",
    "network is unreachable",
    "host is down",
    "connection closed",
];

/// The text between `markers`, or `None` when either is missing.
fn between<'a>(text: &'a str, markers: (&str, &str)) -> Option<&'a str> {
    let start = text.find(markers.0)? + markers.0.len();
    let rest = &text[start..];
    Some(&rest[..rest.find(markers.1)?])
}

/// The first `{` to the last `}`: the JSON in a listing a login shell may
/// have wrapped in noise.
fn json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// The version in `shelbi --version`'s line (`shelbi 0.42.0`).
fn version_of(line: &str) -> Option<String> {
    line.split_whitespace()
        .last()
        .map(|v| v.trim_start_matches('v').to_string())
        .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::{approve_at, Sandbox};
    use std::sync::Mutex;

    /// A scripted transport: each host answers a fixed [`SshOutput`] (or an
    /// I/O error), and every run is recorded.
    #[derive(Default)]
    struct FakeSsh {
        answers: Vec<(String, Result<SshOutput, String>)>,
        runs: Mutex<Vec<(String, String)>>,
    }

    impl FakeSsh {
        fn answer(mut self, host: &str, out: SshOutput) -> FakeSsh {
            self.answers.push((host.into(), Ok(out)));
            self
        }

        fn timing_out(mut self, host: &str) -> FakeSsh {
            self.answers.push((host.into(), Err("no answer after 25s".into())));
            self
        }
    }

    impl SshTransport for std::sync::Arc<FakeSsh> {
        fn run(&self, host: &str, script: &str, _: Duration) -> std::io::Result<SshOutput> {
            self.runs.lock().unwrap().push((host.into(), script.into()));
            match self.answers.iter().find(|(h, _)| h == host) {
                Some((_, Ok(out))) => Ok(out.clone()),
                Some((_, Err(e))) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, e.clone())),
                None => Ok(failed(255, "ssh: Could not resolve hostname nowhere: nodename nor servname provided, or not known")),
            }
        }
    }

    fn failed(code: i32, stderr: &str) -> SshOutput {
        SshOutput {
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.into(),
            asked: false,
        }
    }

    fn listing(version: &str, daemon_running: bool) -> RemoteListing {
        RemoteListing {
            protocol: REMOTE_PROTOCOL,
            version: version.into(),
            user: "jlong".into(),
            daemon_running,
            projects: vec![
                RemoteProject {
                    name: "shelbi".into(),
                    label: Some("Shelbi".into()),
                    path: "~/Workspaces/shelbi".into(),
                    open: true,
                },
                RemoteProject {
                    name: "web".into(),
                    label: None,
                    path: "/srv/web".into(),
                    open: false,
                },
            ],
            tab_order: None,
            selected_tab: None,
            shells: Vec::new(),
            open_tabs: None,
            open_selected: None,
            native: None,
            features: None,
            binary: None,
        }
    }

    /// What the probe script prints on a host whose login shell is chatty.
    fn answered(version_line: &str, listing_text: &str, status: i32) -> SshOutput {
        SshOutput {
            code: Some(0),
            stdout: format!(
                "Welcome to devbox!\n\n{}/home/jlong/.local/bin/shelbi{}\n{}{version_line}{}\n{}\n{listing_text}\n{}\n{}{status}{}\n",
                M_BIN.0, M_BIN.1, M_VERSION.0, M_VERSION.1, M_LISTING.0, M_LISTING.1, M_STATUS.0, M_STATUS.1
            ),
            stderr: "zsh: no job control in this shell\n".into(),
            asked: false,
        }
    }

    fn ok_host(version: &str, daemon_running: bool) -> SshOutput {
        answered(
            &format!("shelbi {version}"),
            &serde_json::to_string_pretty(&listing(version, daemon_running)).unwrap(),
            0,
        )
    }

    fn remote(fake: FakeSsh) -> (SshRemote, std::sync::Arc<FakeSsh>) {
        let fake = std::sync::Arc::new(fake);
        (SshRemote::with_transport(Box::new(fake.clone()), "0.42.0"), fake)
    }

    #[test]
    fn finding_sessions_lists_the_hosts_projects_and_user() {
        let (remote, fake) = remote(FakeSsh::default().answer("devbox", ok_host("0.42.3", true)));
        let (user, sessions) = remote.find_sessions(" devbox ").unwrap();
        assert_eq!(user, "jlong");
        assert_eq!(
            sessions,
            vec![
                RemoteSession {
                    host: "devbox".into(),
                    user: "jlong".into(),
                    project: "shelbi".into(),
                    label: Some("Shelbi".into()),
                    path: "~/Workspaces/shelbi".into(),
                },
                RemoteSession {
                    host: "devbox".into(),
                    user: "jlong".into(),
                    project: "web".into(),
                    label: None,
                    path: "/srv/web".into(),
                },
            ]
        );
        assert_eq!(sessions[0].address(), "jlong@devbox:~/Workspaces/shelbi");
        let runs = fake.runs.lock().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, "devbox", "the host is trimmed before ssh sees it");
        assert!(runs[0].1.contains("remote list --json"));
    }

    #[test]
    fn an_invalid_host_never_reaches_ssh() {
        let (remote, fake) = remote(FakeSsh::default());
        assert!(matches!(
            remote.find_sessions("-oProxyCommand=evil"),
            Err(RemoteError::InvalidHost(_))
        ));
        assert!(fake.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn each_failure_mode_has_its_own_error() {
        let _home = Sandbox::new("ssh");
        let (remote, _) = remote(
            FakeSsh::default()
                .answer(
                    "locked",
                    failed(255, "jlong@locked: Permission denied (publickey,password)."),
                )
                .answer("newkey", failed(255, "Host key verification failed."))
                .answer(
                    "down",
                    failed(255, "ssh: connect to host down port 22: Connection refused"),
                )
                .timing_out("wedged")
                .answer(
                    "bare",
                    SshOutput {
                        code: Some(0),
                        stdout: format!("motd\n{M_MISSING}\n"),
                        ..Default::default()
                    },
                )
                .answer("old", answered("shelbi 0.41.9", "error: unrecognized subcommand 'remote'", 2))
                .answer("newer", ok_host("0.43.0", true)),
        );
        let err = |host: &str| remote.find_sessions(host).unwrap_err();

        assert_eq!(
            err("locked"),
            RemoteError::AuthFailed {
                host: "locked".into(),
                reason: "jlong@locked: Permission denied (publickey,password).".into(),
                asked: false,
            }
        );
        assert_eq!(err("newkey"), RemoteError::HostKey { host: "newkey".into() });
        assert_eq!(
            err("down"),
            RemoteError::Unreachable {
                host: "down".into(),
                reason: "connect to host down port 22: Connection refused".into()
            }
        );
        assert_eq!(
            err("nowhere").to_string(),
            "Couldn't connect to nowhere: Could not resolve hostname nowhere: nodename nor servname provided, or not known"
        );
        assert_eq!(
            err("wedged"),
            RemoteError::Unreachable {
                host: "wedged".into(),
                reason: "no answer after 25s".into()
            }
        );
        assert_eq!(err("bare"), RemoteError::NoShelbi { host: "bare".into() });
        assert_eq!(
            err("old"),
            RemoteError::VersionMismatch {
                host: "old".into(),
                local: "0.42.0".into(),
                remote: "0.41.9".into(),
                update: false,
            }
        );
        // Another release answers: its projects open in the full window or in
        // the terminal view, as its features say.
        assert_eq!(remote.find_sessions("newer").unwrap().1.len(), 2);
    }

    #[test]
    fn an_older_managed_copy_can_be_updated_and_a_package_cant() {
        let managed = |out: SshOutput| SshOutput {
            stdout: format!("{}/home/jlong/.shelbi/bin/shelbi{}\n{}", M_BIN.0, M_BIN.1, out.stdout),
            ..out
        };
        let update = Some(SetupKind::Update { from: "0.41.9".into() });
        let too_old = || answered("shelbi 0.41.9", "error: unrecognized subcommand 'remote'", 2);
        let error = |out| parse_probe("devbox", &out, "0.42.0").unwrap_err();
        assert_eq!(error(managed(too_old())).setup(), update);
        assert_eq!(error(too_old()).setup(), None, "a package is its owner's to update");

        // One that lists its projects connects, and only the full window may
        // need the update.
        let mut found = parse_probe("devbox", &managed(ok_host("0.0.1", true)), "0.0.2").unwrap().listing;
        assert_eq!(found.setup(), Some(SetupKind::Update { from: "0.0.1".into() }));
        found.version = env!("CARGO_PKG_VERSION").into();
        assert_eq!(found.setup(), None);
        found.version = "999.0.0".into();
        assert_eq!(found.setup(), None, "never a downgrade");
    }

    #[test]
    fn a_listing_in_another_shape_is_a_version_mismatch() {
        let mut other = listing("0.42.0", true);
        other.protocol = REMOTE_PROTOCOL + 1;
        let out = answered(
            "shelbi 0.42.0",
            &serde_json::to_string(&other).unwrap(),
            0,
        );
        assert!(matches!(
            parse_probe("devbox", &out, "0.42.0"),
            Err(RemoteError::VersionMismatch { .. })
        ));
        let garbled = answered("shelbi 0.42.0", "not json at all", 0);
        assert!(matches!(
            parse_probe("devbox", &garbled, "0.42.0"),
            Err(RemoteError::VersionMismatch { .. })
        ));
        let broken = answered("shelbi 0.42.0", "error: io: Permission denied", 1);
        assert_eq!(
            parse_probe("devbox", &broken, "0.42.0").unwrap_err().to_string(),
            "Shelbi on devbox couldn't list its projects: error: io: Permission denied"
        );
    }

    #[test]
    fn connecting_checks_the_project_and_the_daemon_and_starts_nothing() {
        let (remote, fake) = remote(
            FakeSsh::default()
                .answer("devbox", ok_host("0.42.0", true))
                .answer("idle", ok_host("0.42.0", false)),
        );
        let (_, sessions) = remote.find_sessions("devbox").unwrap();
        remote.connect(&sessions[0]).unwrap();

        let mut gone = sessions[0].clone();
        gone.project = "gone".into();
        assert_eq!(
            remote.connect(&gone).unwrap_err().to_string(),
            "devbox has no Shelbi project named gone."
        );

        let (_, idle) = remote.find_sessions("idle").unwrap();
        assert_eq!(
            remote.connect(&idle[0]),
            Err(RemoteError::DaemonStopped { host: "idle".into() })
        );
        assert!(
            fake.runs.lock().unwrap().iter().all(|(_, s)| !s.contains("__ensure-daemon")),
            "nothing but start_daemon starts the far daemon"
        );
    }

    #[test]
    fn connecting_to_a_machine_with_no_projects_checks_only_its_daemon() {
        // A machine picked in the switcher names no project (`ms-qa`: a
        // real devbox with none read "has no Shelbi project named .").
        let empty = |running| {
            let mut l = listing("0.42.0", running);
            l.projects.clear();
            answered("shelbi 0.42.0", &serde_json::to_string_pretty(&l).unwrap(), 0)
        };
        let (remote, _) = remote(FakeSsh::default().answer("bare", empty(true)).answer("idle", empty(false)));
        let machine = |host: &str| RemoteSession {
            host: host.into(),
            user: String::new(),
            project: String::new(),
            label: None,
            path: String::new(),
        };
        remote.connect(&machine("bare")).unwrap();
        assert_eq!(
            remote.connect(&machine("idle")),
            Err(RemoteError::DaemonStopped { host: "idle".into() })
        );
    }

    #[test]
    fn starting_the_daemon_runs_the_hosts_own_start() {
        let (remote, fake) = remote(
            FakeSsh::default()
                .answer("idle", SshOutput { code: Some(0), ..Default::default() })
                .answer("broken", failed(1, "shelbi daemon exited during startup"))
                .answer("locked", failed(255, "Permission denied (publickey).")),
        );
        remote.start_daemon("idle").unwrap();
        assert!(fake.runs.lock().unwrap()[0].1.contains("__ensure-daemon"));
        assert_eq!(
            remote.start_daemon("broken").unwrap_err().to_string(),
            "Shelbi couldn't start on broken: shelbi daemon exited during startup"
        );
        assert!(matches!(remote.start_daemon("locked"), Err(RemoteError::AuthFailed { .. })));
    }

    fn devbox_session() -> RemoteSession {
        RemoteSession {
            host: "jlong@devbox".into(),
            user: "jlong".into(),
            project: "shelbi".into(),
            label: None,
            path: "~/Workspaces/shelbi".into(),
        }
    }

    fn has(argv: &[String], pair: [&str; 2]) -> bool {
        argv.windows(2).any(|w| w == pair)
    }

    #[test]
    fn the_terminal_runs_the_hosts_tui_for_the_project_without_prompting() {
        let _home = Sandbox::new("ssh");
        let argv = terminal_command_with(&devbox_session(), &SshAuth::Batch, None);
        assert_eq!(&argv[..2], ["ssh", "-t"]);
        assert!(has(&argv, ["-o", "BatchMode=yes"]));
        assert!(!argv.iter().any(|a| a.starts_with("Control")), "no shared connection without a path");
        assert!(!argv.iter().any(|a| a == "-R"), "never forwards this hub's socket");
        let host_at = argv.iter().position(|a| a == "jlong@devbox").unwrap();
        assert_eq!(argv[host_at + 1], "--");
        let remote_cmd = &argv[host_at + 2];
        assert!(remote_cmd.starts_with("sh -c '"));
        assert!(remote_cmd.contains("--project shelbi"));
        assert_eq!(argv.len(), host_at + 3);
    }

    #[test]
    fn an_interactive_terminal_asks_through_the_helper_on_the_shared_connection() {
        let _home = Sandbox::new("ssh");
        let askpass = shelbi_ssh::askpass::Askpass::new("/Applications/Shelbi.app/Contents/MacOS/shelbi-desktop");
        let argv = terminal_command_with(
            &devbox_session(),
            &SshAuth::Ask(askpass),
            Some("/Users/jlong/.shelbi/ssh/r-%C"),
        );
        assert_eq!(
            &argv[..6],
            [
                "env",
                "SSH_ASKPASS=/Applications/Shelbi.app/Contents/MacOS/shelbi-desktop",
                "SSH_ASKPASS_REQUIRE=force",
                "SHELBI_ASKPASS_HELPER=1",
                &format!("SHELBI_ASKPASS_APP={}", std::process::id()),
                "SHELBI_ASKPASS_HOST=jlong@devbox",
            ]
        );
        assert_eq!(&argv[6..8], ["ssh", "-t"]);
        assert!(has(&argv, ["-o", "BatchMode=no"]), "{argv:?}");
        assert!(!argv.iter().any(|a| a == "BatchMode=yes"));
        assert!(has(&argv, ["-o", "ControlMaster=auto"]));
        assert!(has(&argv, ["-o", "ControlPath=/Users/jlong/.shelbi/ssh/r-%C"]));
        assert!(!argv.iter().any(|a| a == "-R"), "never forwards this hub's socket");
        assert!(argv.iter().any(|a| a == "jlong@devbox"));
    }

    #[test]
    fn steps_ask_only_when_a_dialog_can_be_shown() {
        let _home = Sandbox::new("ssh");
        let batch = ssh_options("devbox", &SshAuth::Batch, Some("/h/ssh/r-%C"));
        assert!(has(&batch, ["-o", "BatchMode=yes"]));
        assert!(has(&batch, ["-o", "ConnectTimeout=10"]));
        assert!(has(&batch, ["-o", "ServerAliveInterval=15"]));
        assert!(has(&batch, ["-o", "ControlPersist=600"]));
        assert!(has(&batch, ["-o", "ControlPath=/h/ssh/r-%C"]));

        let ask = ssh_options(
            "devbox",
            &SshAuth::Ask(shelbi_ssh::askpass::Askpass::new("/usr/local/bin/shelbi")),
            None,
        );
        assert!(has(&ask, ["-o", "BatchMode=no"]));
        assert!(has(&ask, ["-o", "ConnectTimeout=10"]), "still bounded");
        assert!(!ask.iter().any(|a| a.starts_with("Control")));
    }

    #[test]
    fn a_refused_sign_in_after_asking_is_just_the_reason() {
        let mut out = failed(255, "jlong@devbox: Permission denied (publickey,password).");
        out.asked = true;
        let err = classify_ssh_failure("devbox", &out).unwrap();
        assert_eq!(
            err.to_string(),
            "Couldn't sign in to devbox: jlong@devbox: Permission denied (publickey,password)."
        );
        out.asked = false;
        let err = classify_ssh_failure("devbox", &out).unwrap().to_string();
        assert!(err.contains("ssh-add"), "without a dialog it says what to do: {err}");
    }

    #[test]
    fn classify_relay_exit_127_as_no_shelbi() {
        let _home = Sandbox::new("ssh");
        // The relay script's own exit when it finds no `shelbi` (catalog row 5).
        let out = failed(NO_SHELBI_EXIT, "Shelbi isn't installed on this machine.");
        assert_eq!(
            classify_relay_failure("devbox", &out),
            Some(RemoteError::NoShelbi { host: "devbox".into() })
        );
        // The status lost to a signal: the line still says it.
        let mut signalled = out.clone();
        signalled.code = None;
        assert_eq!(
            classify_relay_failure("devbox", &signalled),
            Some(RemoteError::NoShelbi { host: "devbox".into() })
        );
        // A plain ssh check doesn't read the relay's exit (the probe has its
        // own marker), so the relay needs its own classifier.
        assert_eq!(classify_ssh_failure("devbox", &out), None);
        // Both scripts that look for `shelbi` exit with it.
        let relay = relay_command("devbox", &SshAuth::Batch, None).join(" ");
        assert!(relay.contains(&format!("exit {NO_SHELBI_EXIT}")), "{relay}");
    }

    #[test]
    fn a_relay_failing_in_ssh_keeps_ssh_s_reason() {
        let _home = Sandbox::new("ssh");
        let refused = failed(255, "ssh: connect to host devbox port 22: Connection refused");
        assert!(matches!(
            classify_relay_failure("devbox", &refused),
            Some(RemoteError::Unreachable { .. })
        ));
        let key = failed(255, "Host key verification failed.");
        assert_eq!(
            classify_relay_failure("devbox", &key),
            Some(RemoteError::HostKey { host: "devbox".into() })
        );
        assert_eq!(classify_relay_failure("devbox", &failed(3, "")), None);
    }

    #[test]
    fn exit_codes_say_whether_to_reconnect() {
        assert_eq!(exit_meaning(Some(0)), TerminalExit::Closed);
        assert_eq!(exit_meaning(Some(255)), TerminalExit::ConnectionLost);
        assert_eq!(exit_meaning(None), TerminalExit::ConnectionLost);
        assert_eq!(exit_meaning(Some(127)), TerminalExit::Failed);
    }

    #[test]
    fn the_version_line_reads() {
        assert_eq!(version_of("shelbi 0.42.1"), Some("0.42.1".into()));
        assert_eq!(version_of(""), None);
    }

    /// What every remote-session `ssh` that opens a connection must hold to:
    /// no forward of either direction (or a dynamic one), however spelled.
    fn assert_no_forwards(argv: &[String]) {
        for arg in &argv[..argv.len() - 1] {
            for flag in ["-R", "-L", "-D", "-M", "-S", "-O"] {
                assert!(!arg.starts_with(flag), "ssh has {arg}: {argv:?}");
            }
            assert!(
                !arg.contains("Forward") || arg == "ClearAllForwardings=yes",
                "ssh has {arg}: {argv:?}"
            );
        }
        assert!(has(argv, ["-o", "ClearAllForwardings=yes"]), "{argv:?}");
    }

    const CONTROL_PATH: &str = "/Users/alex/.shelbi/ssh/r-%C";

    #[test]
    fn every_command_signs_in_with_tailscale_where_shelbi_does() {
        use shelbi_state::tailnet::ssh::{set_connection, Connection};
        let _home = Sandbox::new("ssh");
        let commands = || {
            let session = RemoteSession { host: "devbox".into(), ..devbox_session() };
            [
                step_command("devbox", "true", &SshAuth::Batch, Some(CONTROL_PATH)),
                relay_command("devbox", &SshAuth::Batch, Some(CONTROL_PATH)),
                terminal_command_with(&session, &SshAuth::Batch, Some(CONTROL_PATH)),
            ]
        };
        let plain = commands();
        assert!(plain.iter().flatten().all(|a| !a.starts_with("HostName=") && !a.starts_with("PubkeyAuth")));

        let over = Connection::Tailscale { host_name: "devbox.tail0000.ts.net".into() };
        set_connection("devbox", &over, false).unwrap();
        let opts = connection_opts("devbox");
        assert_eq!(opts[..2], ["-o", "HostName=devbox.tail0000.ts.net"]);
        for (with, plain) in commands().iter().zip(&plain) {
            let at = plain.iter().position(|a| a == "-o").unwrap();
            assert_eq!(*with, [&plain[..at], &opts, &plain[at..]].concat(), "ahead of the rest, which stays");
        }
        // Another machine isn't touched, and neither is this one once it's back.
        assert!(!step_command("studio", "true", &SshAuth::Batch, None).contains(&opts[1]));
        set_connection("devbox", &Connection::Plain, false).unwrap();
        assert_eq!(commands(), plain);
    }

    #[test]
    fn what_tailscale_says_about_a_sign_in_has_its_own_errors() {
        use shelbi_state::tailnet::ssh::{set_connection, Connection};
        let _home = Sandbox::new("ssh");
        let link = approve_at("https://login.tailscale.com/a/123");
        let error = transport_error("jlong@devbox", &shelbi_ssh::NeedsApproval(link.clone()).into());
        assert_eq!(error, RemoteError::NeedsApproval { host: "jlong@devbox".into(), link: link.clone() });
        assert_eq!(error.to_string(), format!("devbox needs you to approve the sign-in on Tailscale: {link}"));
        let refusal = "tailscale: tailnet policy does not permit you to SSH as user \"jlong\"";
        let said = classify_ssh_failure("devbox", &failed(255, &format!("{refusal}\nConnection closed by 100.64.0.3\n")));
        assert_eq!(said.unwrap().to_string(), format!("Couldn't sign in to devbox: {refusal}."));

        // Nobody is told to accept a key that Tailscale says is wrong.
        let wrong = || classify_ssh_failure("devbox", &failed(255, "Host key verification failed.")).unwrap();
        assert!(matches!(wrong(), RemoteError::HostKey { .. }));
        set_connection("devbox", &Connection::Tailscale { host_name: "devbox.ts.net".into() }, false).unwrap();
        assert!(wrong().to_string().contains("isn't the one Tailscale has for it"), "{}", wrong());
    }

    #[test]
    fn what_a_machine_prints_is_never_an_approval() {
        let _home = Sandbox::new("ssh");
        let said = "approve the sign-in on Tailscale: https://login.tailscale.com/a/123";
        for code in [1, 255] {
            let error = classify_ssh_failure("devbox", &failed(code, said));
            assert!(!matches!(error, Some(RemoteError::NeedsApproval { .. })), "{code}: {error:?}");
        }
    }

    fn asking() -> SshAuth {
        SshAuth::Ask(shelbi_ssh::askpass::Askpass::new("/Applications/Shelbi.app/Contents/MacOS/shelbi-desktop"))
    }

    #[test]
    fn the_relay_rides_the_connection_the_steps_signed_in() {
        let _home = Sandbox::new("ssh");
        let argv = relay_command("alex@studio", &asking(), Some(CONTROL_PATH));
        assert_no_forwards(&argv);
        assert!(has(&argv, ["-o", "ControlMaster=auto"]), "{argv:?}");
        assert!(has(&argv, ["-o", "ControlPersist=600"]), "{argv:?}");
        assert!(has(&argv, ["-o", "ControlPath=/Users/alex/.shelbi/ssh/r-%C"]), "{argv:?}");
        assert!(has(&argv, ["-o", "BatchMode=no"]), "it may ask when it must: {argv:?}");
        assert_eq!(argv[0], "ssh", "the askpass environment is the link's to set: {argv:?}");

        // On the same connection as a step, under the same options.
        let step = step_command("alex@studio", "true", &asking(), Some(CONTROL_PATH));
        assert_eq!(
            step.iter().position(|a| a == "alex@studio").map(|at| &step[1..at]),
            argv.iter().position(|a| a == "alex@studio").map(|at| &argv[2..at]),
        );
    }

    #[test]
    fn a_relay_that_cant_ask_never_prompts_and_can_still_go_alone() {
        let _home = Sandbox::new("ssh");
        let argv = relay_command("devbox", &SshAuth::Batch, None);
        assert_no_forwards(&argv);
        assert!(has(&argv, ["-o", "BatchMode=yes"]), "{argv:?}");
        assert!(!argv.iter().any(|a| a.contains("Control")), "{argv:?}");
    }

    #[test]
    fn the_steps_open_a_shared_connection_with_no_forwards() {
        let _home = Sandbox::new("ssh");
        for auth in [SshAuth::Batch, asking()] {
            let argv = step_command("devbox", &probe_script(), &auth, Some(CONTROL_PATH));
            assert_no_forwards(&argv);
            assert!(has(&argv, ["-o", "ControlMaster=auto"]), "{argv:?}");
        }
    }

    #[test]
    fn a_shared_connection_is_named_apart_from_the_hubs() {
        // The hub's own connection (`%C` in the same directory) forwards this
        // machine's hub socket; a remote session's is `r-%C`.
        assert_eq!(remote_control_path_in(std::path::Path::new("/h/ssh")), "/h/ssh/r-%C");
    }

    #[test]
    fn a_password_only_host_answers_once_it_has_asked() {
        // ssh could ask and the user answered: the host's listing comes back
        // as from any other, and later steps ride that sign-in.
        let mut out = ok_host("0.42.0", true);
        out.asked = true;
        let (remote, fake) = remote(FakeSsh::default().answer("alex@studio", out));
        let session = remote.find_sessions("alex@studio").unwrap().1.remove(0);
        remote.connect(&session).unwrap();
        assert!(remote.listing("alex@studio").is_ok());
        assert_eq!(fake.runs.lock().unwrap().len(), 3);
    }

    #[test]
    fn the_relay_link_carries_no_forward() {
        let _home = Sandbox::new("ssh");
        let argv = relay_command("devbox", &SshAuth::Batch, Some(CONTROL_PATH));
        assert_eq!(argv[0], "ssh");
        assert_no_forwards(&argv);
        assert!(has(&argv, ["-o", "BatchMode=yes"]), "{argv:?}");
        assert!(has(&argv, ["-o", "ServerAliveInterval=15"]), "{argv:?}");
        assert!(has(&argv, ["-o", "ClearAllForwardings=yes"]), "{argv:?}");
        assert!(!argv.iter().any(|a| a == "-t"), "no terminal: {argv:?}");
        // The host, then the far command: find shelbi, exec its relay.
        let at = argv.iter().position(|a| a == "devbox").unwrap();
        assert_eq!(argv[at + 1], "--");
        let script = &argv[at + 2];
        assert!(script.starts_with("sh -c "), "{script}");
        assert!(script.contains("command -v shelbi"), "{script}");
        assert!(script.contains("exec \"$P\" relay"), "{script}");
        assert!(!script.contains("ensure-daemon"), "never starts the far daemon: {script}");
    }

    /// The listing as a Shelbi from before `native` wrote and read it.
    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct ListingV1 {
        protocol: u32,
        version: String,
        user: String,
        daemon_running: bool,
        projects: Vec<RemoteProject>,
    }

    #[test]
    fn a_listing_with_native_decodes_on_old_and_new_clients() {
        let mut new = listing("0.42.0", true);
        new.native = Some(NativeCapability::current());
        let text = serde_json::to_string(&new).unwrap();
        assert!(text.contains("\"native\":{\"relay\":"), "{text}");
        assert_eq!(serde_json::from_str::<RemoteListing>(&text).unwrap(), new);
        // An older client ignores the field.
        let old: ListingV1 = serde_json::from_str(&text).unwrap();
        assert_eq!(old.projects, new.projects);
        assert_eq!(old.protocol, REMOTE_PROTOCOL);
    }

    #[test]
    fn a_listing_without_native_decodes_on_old_and_new_clients() {
        // An old host's listing: no `native`, so a new client sees None.
        let old = ListingV1 {
            protocol: REMOTE_PROTOCOL,
            version: "0.41.0".into(),
            user: "jlong".into(),
            daemon_running: false,
            projects: vec![],
        };
        let text = serde_json::to_string(&old).unwrap();
        let new: RemoteListing = serde_json::from_str(&text).unwrap();
        assert_eq!(new.native, None);
        assert_eq!(new.version, "0.41.0");
        // And a new listing without it writes no `native`, which an old
        // client reads as before.
        let text = serde_json::to_string(&new).unwrap();
        assert!(!text.contains("native"), "{text}");
        assert_eq!(serde_json::from_str::<ListingV1>(&text).unwrap(), old);
    }

    /// A project as a Shelbi from before `open` wrote and read it.
    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct ProjectV1 {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        path: String,
    }

    /// The listing as a Shelbi from before `open` wrote and read it.
    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct ListingV2 {
        protocol: u32,
        version: String,
        user: String,
        daemon_running: bool,
        projects: Vec<ProjectV1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<NativeCapability>,
    }

    #[test]
    fn a_listing_says_which_projects_are_open_and_round_trips() {
        let new = listing("0.42.0", true);
        let text = serde_json::to_string(&new).unwrap();
        // Written for open and closed projects alike.
        assert!(text.contains("\"name\":\"shelbi\""), "{text}");
        assert_eq!(text.matches("\"open\":true").count(), 1, "{text}");
        assert_eq!(text.matches("\"open\":false").count(), 1, "{text}");
        let back: RemoteListing = serde_json::from_str(&text).unwrap();
        assert_eq!(back, new);
        let open: Vec<(&str, bool)> = back.projects.iter().map(|p| (p.name.as_str(), p.open)).collect();
        assert_eq!(open, [("shelbi", true), ("web", false)]);
        // An older client ignores the field, and the protocol is unchanged.
        let old: ListingV2 = serde_json::from_str(&text).unwrap();
        assert_eq!(old.protocol, REMOTE_PROTOCOL);
        let names: Vec<&str> = old.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["shelbi", "web"]);
    }

    #[test]
    fn a_listing_without_open_reads_every_project_closed() {
        // An old host's listing: projects with no `open`.
        let old = ListingV2 {
            protocol: REMOTE_PROTOCOL,
            version: "0.41.0".into(),
            user: "jlong".into(),
            daemon_running: true,
            projects: vec![
                ProjectV1 {
                    name: "shelbi".into(),
                    label: Some("Shelbi".into()),
                    path: "~/Workspaces/shelbi".into(),
                },
                ProjectV1 {
                    name: "web".into(),
                    label: None,
                    path: "/srv/web".into(),
                },
            ],
            native: Some(NativeCapability::current()),
        };
        let text = serde_json::to_string(&old).unwrap();
        assert!(!text.contains("open"), "{text}");
        let new: RemoteListing = serde_json::from_str(&text).unwrap();
        assert_eq!(new.projects.len(), 2);
        assert!(new.projects.iter().all(|p| !p.open), "{:?}", new.projects);
        // Everything else reads as before.
        assert_eq!(new.projects[0].label.as_deref(), Some("Shelbi"));
        assert_eq!(new.projects[1].path, "/srv/web");
        assert_eq!(new.native, Some(NativeCapability::current()));
        // A project object written by hand, with `open` alone missing.
        let one: RemoteProject = serde_json::from_str(r#"{"name":"api","path":"~/api"}"#).unwrap();
        assert!(!one.open);
    }

    /// Either side may predate the tab order: it connects as before.
    #[test]
    fn the_tab_order_is_optional_both_ways() {
        let mut new = listing("0.42.0", true);
        let text = serde_json::to_string(&new).unwrap();
        assert!(!text.contains("tab_order") && !text.contains("selected_tab"), "{text}");
        let old = serde_json::from_str::<RemoteListing>(&text).unwrap();
        assert_eq!((old.tab_order, old.selected_tab), (None, None));

        new.tab_order = Some(vec!["web".into(), "shelbi".into()]);
        new.selected_tab = Some("shelbi".into());
        let text = serde_json::to_string(&new).unwrap();
        assert_eq!(serde_json::from_str::<RemoteListing>(&text).unwrap(), new);
        // An older client ignores it.
        let old: ListingV2 = serde_json::from_str(&text).unwrap();
        assert_eq!((old.protocol, old.projects.len()), (REMOTE_PROTOCOL, 2));
    }

    fn shell(id: &str) -> RemoteShell {
        let layout = serde_json::json!({
            "root": id, "panes": { id: { "kind": "shell", "dir": "/src" } }, "focused": id,
        });
        RemoteShell {
            session: PaneId::parse(id).unwrap(),
            label: "zsh".into(),
            named: Some(false),
            layout: serde_json::from_value(layout).unwrap(),
        }
    }

    /// Either side may predate the shells and the order that has them.
    #[test]
    fn the_shells_are_optional_both_ways() {
        let mut new = listing("0.42.0", true);
        let text = serde_json::to_string(&new).unwrap();
        assert!(!text.contains("shells") && !text.contains("open_"), "{text}");
        let old = serde_json::from_str::<RemoteListing>(&text).unwrap();
        assert_eq!((old.shells.len(), old.open_tabs, old.open_selected), (0, None, None));

        new.tab_order = Some(vec!["web".into(), "shelbi".into()]);
        new.shells = vec![shell("aaaaaaaa")];
        let tab = RemoteTab::Shell(new.shells[0].session.clone());
        new.open_tabs = Some(vec![RemoteTab::Project("web".into()), tab.clone(), RemoteTab::Project("shelbi".into())]);
        new.open_selected = Some(tab);
        let text = serde_json::to_string(&new).unwrap();
        assert!(text.contains(r#""open_tabs":[{"project":"web"},{"shell":"aaaaaaaa"},{"project":"shelbi"}]"#), "{text}");
        assert_eq!(serde_json::from_str::<RemoteListing>(&text).unwrap(), new);

        // An older client reads what it always did.
        #[derive(Deserialize)]
        struct ListingV3 {
            #[serde(flatten)]
            before: ListingV2,
            tab_order: Option<Vec<String>>,
        }
        let old: ListingV3 = serde_json::from_str(&text).unwrap();
        assert_eq!((old.before.protocol, old.before.projects.len()), (REMOTE_PROTOCOL, 2));
        assert_eq!(old.tab_order, new.tab_order);
    }

    #[test]
    fn a_tab_or_shell_this_build_doesnt_know_costs_only_itself() {
        let mut new = listing("0.42.0", true);
        new.shells = vec![shell("aaaaaaaa"), shell("bbbbbbbb")];
        new.open_tabs = Some(vec![RemoteTab::Project("web".into()), RemoteTab::Project("shelbi".into())]);
        let mut value = serde_json::to_value(&new).unwrap();
        value["shells"][0]["layout"]["panes"]["aaaaaaaa"]["kind"] = "hologram".into();
        value["open_tabs"][0] = serde_json::json!({ "simulator": "x" });
        value["open_selected"] = serde_json::json!({ "simulator": "x" });
        let read: RemoteListing = serde_json::from_value(value).unwrap();
        assert_eq!(read.shells, [shell("bbbbbbbb")]);
        assert_eq!(read.open_tabs, Some(vec![RemoteTab::Project("shelbi".into())]));
        assert_eq!((read.open_selected, read.projects.len()), (None, 2));
    }

    fn native_listing(version: &str, features: Option<Vec<WindowFeature>>) -> RemoteListing {
        RemoteListing {
            features,
            ..listing(version, true)
        }
    }

    fn features_without(name: &str) -> Vec<WindowFeature> {
        window::current().into_iter().filter(|f| f.name() != name).collect()
    }

    #[test]
    fn two_versions_with_the_needed_features_open_natively_either_way_round() {
        // The far machine a patch ahead, a release behind, and the same.
        for (far, here) in [("0.19.1", "0.19.0"), ("0.19.0", "0.20.0"), ("0.19.0", "0.19.0")] {
            let decision =
                native_listing(far, Some(window::current())).window_decision_for("devbox", here, window::current());
            assert!(decision.is_native(), "{far} from {here}: {decision:?}");
            assert_eq!(decision.notice("devbox"), None);
            assert_eq!(decision.agreement().unwrap().notice(), None, "nothing is missing");
        }
        // This build against a listing of itself.
        assert!(native_listing(env!("CARGO_PKG_VERSION"), Some(window::current())).window_decision("devbox").is_native());
    }

    #[test]
    fn an_optional_feature_missing_on_either_side_still_opens_natively() {
        let far = native_listing("0.19.0", Some(features_without(window::DOCS)));
        let agreed = far.window_decision_for("jlong@devbox", "0.20.0", window::current()).agreement().unwrap();
        assert_eq!(agreed.notice().unwrap(), "Update Shelbi on devbox to use docs in this window.");
        let far = native_listing("0.20.0", Some(window::current()));
        let agreed = far.window_decision_for("devbox", "0.19.0", features_without(window::DOCS)).agreement().unwrap();
        assert_eq!(
            agreed.notice().unwrap(),
            format!("Update Shelbi on {} to use docs in this window.", this_machine())
        );
    }

    #[test]
    fn a_missing_needed_feature_falls_back_and_names_the_side_to_update() {
        let here = this_machine();
        // The far side is the older one.
        let far = native_listing("0.19.0", Some(features_without(window::SESSIONS)));
        let notice = far.window_decision_for("devbox", "0.20.0", window::current()).notice("devbox").unwrap();
        assert_eq!(
            notice,
            format!(
                "Shelbi on devbox is 0.19.0 and {here} has 0.20.0, and they don't agree on showing its terminals, so \
                 it opens in its terminal view. Update Shelbi on devbox to get the full window."
            )
        );
        // This side is.
        let far = native_listing("0.20.0", Some(window::current()));
        let notice =
            far.window_decision_for("devbox", "0.19.0", features_without(window::SESSIONS)).notice("devbox").unwrap();
        assert!(notice.ends_with(&format!("Update Shelbi on {here} to get the full window.")), "{notice}");
    }

    #[test]
    fn a_listing_with_no_features_is_too_old_for_the_full_window() {
        let far = native_listing("0.18.0", None);
        let decision = far.window_decision_for("devbox", "0.19.0", window::current());
        assert!(matches!(decision, WindowDecision::Fallback { why: Refusal::TooOld, .. }), "{decision:?}");
        assert_eq!(
            decision.notice("devbox").unwrap(),
            format!(
                "Shelbi on devbox is 0.18.0 and {} has 0.19.0, so it opens in its terminal view. Update Shelbi on \
                 devbox to get the full window.",
                this_machine()
            )
        );
    }

    #[test]
    fn a_newer_listing_s_odd_feature_costs_only_itself() {
        let mut value = serde_json::to_value(native_listing("0.30.0", Some(window::current()))).unwrap();
        let list = value["features"].as_array_mut().unwrap();
        list.push(serde_json::json!({ "name": { "was": "a string" } }));
        list.push(serde_json::json!({ "name": "window.maps", "title": "maps", "since": "0.30.0" }));
        let read: RemoteListing = serde_json::from_value(value).unwrap();
        assert_eq!(read.features.as_ref().unwrap().len(), window::current().len() + 1);
        assert!(read.window_decision("devbox").is_native());
    }

    #[test]
    fn this_build_advertises_what_it_speaks() {
        let native = NativeCapability::current();
        assert_eq!(native.relay, shelbi_proto::RELAY_PROTOCOL_VERSION);
        assert!(native.relay >= shelbi_proto::RELAY_SERVICES_VERSION);
        assert_eq!(native.control, shelbi_proto::control::CONTROL_PROTOCOL_VERSION);
        assert_eq!(native.query, crate::source::wire::QUERY_PROTOCOL_VERSION);
    }

    /// The real `ssh` against this machine, for a developer with key-based
    /// `ssh localhost` set up and Shelbi on its PATH. Off unless
    /// `SHELBI_TEST_SSH_LOCALHOST=1`; it only reads (never starts a daemon).
    #[test]
    fn localhost_over_real_ssh_when_enabled() {
        if std::env::var("SHELBI_TEST_SSH_LOCALHOST").as_deref() != Ok("1") {
            return;
        }
        let remote = SshRemote::new();
        match remote.find_sessions("localhost") {
            Ok((user, _)) => assert!(!user.is_empty()),
            // A clear dialog error is a pass too: the point is that ssh ran
            // without prompting and its answer was classified.
            Err(error) => assert!(!error.to_string().is_empty(), "{error:?}"),
        }
    }
}
