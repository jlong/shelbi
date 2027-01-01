//! The bootstrap screens: progress while the app finds Shelbi, a full-window
//! screen for each failure naming its fix, and the relaunch bar shown over the
//! shell when the CLI is upgraded under a running app.
//!
//! Each failure's words are a pure [`Screen`] (tested without gpui); the
//! render functions only lay it out.

use std::path::Path;

use chrono::{DateTime, Utc};
use gpui::{
    div, prelude::*, px, AnyElement, ClipboardItem, IntoElement, SharedString,
};

use crate::assets::{heroicon, icons, Icon};
use crate::platform::discovery::{config_path_label, CliNotFound};
use crate::platform::install::{InstallError, InstallErrorKind};
use crate::platform::version::{ProtocolCheck, VersionCheck};
use crate::platform::control::{RelaunchKind, ReloadStatus};
use crate::platform::{BootstrapState, Failure, RelaunchNotice};
use crate::theme::card::{self, Rounded};
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;
use crate::theme::style::{Type, Typography};
use shelbi_app::launch::machines::{MachineError, MachineStatus};
use shelbi_app::launch::remote::{RemoteError, RemoteSession, REOPEN_LABEL};
use shelbi_app::launch::setup::{SetupFlow, SetupKind, SetupPress};
use shelbi_app::launch::RemoteListing;
use shelbi_state::tailnet::ssh::ApprovalLink;
use shelbi_state::tailnet::{FailedPart, Unreachable};

/// The CLI's install and upgrade commands and the app's own upgrade
/// command: this OS's package manager's (Homebrew on macOS, yay on Linux).
pub use crate::platform::os::{APP_UPGRADE_COMMAND, INSTALL_COMMAND, UPGRADE_COMMAND};
use crate::platform::os::{INSTALL_LABEL, OR_INSTALL_LABEL};
/// Restarting the daemon onto the installed binary.
pub const DAEMON_RESTART_COMMAND: &str = "shelbi daemon restart";

/// The width of a bootstrap screen's column.
const COLUMN_WIDTH: f32 = 560.0;

/// What a screen's primary button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenAction {
    /// Run bootstrap again.
    Retry,
    /// Start a new instance of the app and quit this one.
    Relaunch,
}

impl ScreenAction {
    fn label(self) -> &'static str {
        match self {
            ScreenAction::Retry => "Try Again",
            ScreenAction::Relaunch => "Relaunch Shelbi",
        }
    }

    fn icon(self) -> Icon {
        icons::ARROW_PATH
    }
}

/// One step of a fix: a sentence, optionally with a command to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixStep {
    pub text: String,
    pub command: Option<String>,
}

impl FixStep {
    fn say(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            command: None,
        }
    }

    fn run(text: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            command: Some(command.into()),
        }
    }
}

/// A failure screen's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub title: String,
    /// What happened, a paragraph per entry.
    pub body: Vec<String>,
    /// How to fix it, in order.
    pub fix: Vec<FixStep>,
    /// A labelled block of monospace detail (the paths searched, the
    /// daemon's stderr).
    pub details: Option<(String, Vec<String>)>,
    pub action: ScreenAction,
}

/// The screen for a failure.
pub fn failure_screen(failure: &Failure) -> Screen {
    match failure {
        Failure::CliNotFound(nf) => cli_not_found(nf),
        Failure::InstallFailed(e) => install_failed(e),
        Failure::DaemonFailedToStart { cli, failure } => {
            let mut body = vec![failure.reason.clone()];
            body.push(format!("The app ran `{} daemon`.", cli.display()));
            let details = if failure.stderr_tail.is_empty() {
                failure
                    .stderr_log
                    .as_ref()
                    .map(|log| (format!("It wrote nothing to {}.", log.display()), Vec::new()))
            } else {
                let from = failure
                    .stderr_log
                    .as_ref()
                    .map(|log| format!(" (full log: {})", log.display()))
                    .unwrap_or_default();
                Some((
                    format!("The daemon's last output{from}:"),
                    failure.stderr_tail.clone(),
                ))
            };
            Screen {
                title: "The Shelbi daemon didn't start".into(),
                body,
                fix: vec![
                    FixStep::run(
                        "Run it in a terminal to see the whole error, fix what it reports, then try again:",
                        format!("{} daemon", shell_quote(cli)),
                    ),
                    FixStep::run("To see what a running daemon reports:", "shelbi daemon status"),
                ],
                details,
                action: ScreenAction::Retry,
            }
        }
        Failure::ControlUnreachable { socket, error } => Screen {
            title: "Can't reach the Shelbi daemon".into(),
            body: vec![
                "The daemon started, but its control socket didn't answer.".into(),
                format!("{}: {error}", socket.display()),
            ],
            fix: vec![FixStep::run(
                "Restart the daemon (agent sessions are separate processes and keep running), then try again:",
                DAEMON_RESTART_COMMAND,
            )],
            details: None,
            action: ScreenAction::Retry,
        },
        Failure::VersionMismatch(check) => version_screen(check),
        Failure::ProtocolMismatch { cli, check } => protocol_screen(cli, check),
    }
}

fn cli_not_found(nf: &CliNotFound) -> Screen {
    let mut body = Vec::new();
    match &nf.setting {
        Some(path) => body.push(format!(
            "desktop.cli_path in {} is {}, which isn't an executable file.",
            config_path_label(),
            path.display()
        )),
        None => body.push(
            "The desktop app runs the shelbi command-line tool, and it isn't installed anywhere the app looked."
                .into(),
        ),
    }
    if let Some(error) = &nf.config_error {
        body.push(format!(
            "config.yaml couldn't be read, so any desktop.cli_path in it was not applied: {error}"
        ));
    }
    let mut fix = Vec::new();
    if nf.setting.is_some() {
        fix.push(FixStep::say(format!(
            "Correct desktop.cli_path in {}, or remove it to let the app search.",
            config_path_label()
        )));
    } else {
        fix.push(FixStep::run(INSTALL_LABEL, INSTALL_COMMAND));
    }
    fix.push(FixStep::run(
        format!(
            "Or tell the app where shelbi is, in {}:",
            config_path_label()
        ),
        "desktop:\n  cli_path: /path/to/shelbi",
    ));
    Screen {
        title: "Shelbi can't find the shelbi command".into(),
        body,
        fix,
        details: Some((
            "Searched:".into(),
            nf.searched
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
        )),
        action: ScreenAction::Retry,
    }
}

/// No CLI was found and the app's install of one failed: what broke, and
/// the ways forward (try again, or install it another way).
fn install_failed(e: &InstallError) -> Screen {
    use InstallErrorKind as K;
    let title = match e.kind {
        K::Network => "The shelbi CLI couldn't be downloaded",
        K::NotPublished => "This version of Shelbi has no CLI download",
        K::Integrity => "The shelbi CLI download didn't verify",
        K::Unwritable => "Shelbi can't install the CLI",
        K::Unsupported => "There's no shelbi CLI for this Mac",
        K::Busy => "The shelbi CLI is already being installed",
        K::InvalidPackage | K::PostInstallCheck | K::Failed => "The shelbi CLI didn't install",
    };
    let mut fix = vec![FixStep::say(match e.kind {
        K::Network => "Check your internet connection, then try again.",
        K::NotPublished => {
            "A development build has no published CLI: point the app at one you built (below)."
        }
        K::Unwritable => {
            "Make sure ~/bin and ~/share/shelbi are folders you can write to, then try again."
        }
        K::Busy => "Wait for it to finish, then try again.",
        K::Integrity | K::InvalidPackage | K::PostInstallCheck | K::Failed | K::Unsupported => {
            "Try again. Anything already installed was left as it was."
        }
    })];
    fix.push(FixStep::run(OR_INSTALL_LABEL, INSTALL_COMMAND));
    fix.push(FixStep::run(
        format!("Or tell the app where shelbi is, in {}:", config_path_label()),
        "desktop:\n  cli_path: /path/to/shelbi",
    ));
    Screen {
        title: title.into(),
        body: vec![e.message.clone()],
        fix,
        details: (!e.detail.is_empty()).then(|| ("Details:".to_string(), e.detail.clone())),
        action: ScreenAction::Retry,
    }
}

fn version_screen(check: &VersionCheck) -> Screen {
    match check {
        VersionCheck::AppNewer { app, cli } => Screen {
            title: "The shelbi CLI needs updating".into(),
            body: vec![
                format!("This app is Shelbi {app}, and the installed shelbi CLI is {cli}."),
                "The app and the CLI ship together and must be the same version.".into(),
            ],
            fix: vec![FixStep::run(
                "Upgrade the CLI, then try again:",
                UPGRADE_COMMAND,
            )],
            details: Some((
                "Versions:".into(),
                vec![format!("app  {app}"), format!("cli  {cli}")],
            )),
            action: ScreenAction::Retry,
        },
        VersionCheck::DaemonStale { app, daemon } => Screen {
            title: "The Shelbi daemon is out of date".into(),
            body: vec![format!(
                "The daemon is still running Shelbi {daemon} from before an upgrade. This app and the installed CLI are {app}."
            )],
            fix: vec![FixStep::run(
                "Restart the daemon on the new version (agent sessions are separate processes and keep running), then try again:",
                DAEMON_RESTART_COMMAND,
            )],
            details: Some((
                "Versions:".into(),
                vec![format!("app     {app}"), format!("daemon  {daemon}")],
            )),
            action: ScreenAction::Retry,
        },
        VersionCheck::AppOutdated { app, daemon } => Screen {
            title: "Shelbi was updated".into(),
            body: vec![format!(
                "The shelbi CLI is now {daemon}, and this app is still Shelbi {app}. Relaunch to use the new version."
            )],
            fix: vec![FixStep::run(
                "If it still says this after relaunching, update the app:",
                APP_UPGRADE_COMMAND,
            )],
            details: Some((
                "Versions:".into(),
                vec![format!("app     {app}"), format!("daemon  {daemon}")],
            )),
            action: ScreenAction::Relaunch,
        },
        // Bootstrap never fails with a match; render it as the retry case.
        VersionCheck::Match => Screen {
            title: "Shelbi versions match".into(),
            body: Vec::new(),
            fix: Vec::new(),
            details: None,
            action: ScreenAction::Retry,
        },
    }
}

/// A control-protocol mismatch: the daemon answered, so the screen names which
/// side is behind rather than calling it unreachable.
fn protocol_screen(cli: &Path, check: &ProtocolCheck) -> Screen {
    let protocols = |rows: Vec<(&str, Option<u32>)>| {
        let lines = rows
            .into_iter()
            .map(|(who, p)| match p {
                Some(p) => format!("{who:<7} {p}"),
                None => format!("{who:<7} (too old to report)"),
            })
            .collect();
        Some(("Control protocols:".to_string(), lines))
    };
    match *check {
        ProtocolCheck::CliOlder { app, cli: cli_p, daemon } => Screen {
            title: "The shelbi CLI is older than this app".into(),
            body: vec![match cli_p {
                Some(cli_p) => format!(
                    "{} speaks control protocol {cli_p}; this app needs {app}.",
                    cli.display()
                ),
                None => format!(
                    "The daemon speaks control protocol {daemon}; this app needs {app}. {} is too old to report its own.",
                    cli.display()
                ),
            }],
            fix: vec![FixStep::run(
                format!("Upgrade the CLI ({UPGRADE_COMMAND}), then restart the daemon:"),
                DAEMON_RESTART_COMMAND,
            )],
            details: protocols(vec![
                ("app", Some(app)),
                ("cli", cli_p),
                ("daemon", Some(daemon)),
            ]),
            action: ScreenAction::Retry,
        },
        ProtocolCheck::DaemonStale { app, cli: cli_p, daemon } => Screen {
            title: "The Shelbi daemon is out of date".into(),
            body: vec![format!(
                "The daemon is still running an older shelbi from before an upgrade: it speaks control protocol {daemon}, and {} speaks {cli_p}.",
                cli.display()
            )],
            fix: vec![FixStep::run(
                "Restart the daemon on the new version (agent sessions are separate processes and keep running), then try again:",
                DAEMON_RESTART_COMMAND,
            )],
            details: protocols(vec![
                ("app", Some(app)),
                ("cli", Some(cli_p)),
                ("daemon", Some(daemon)),
            ]),
            action: ScreenAction::Retry,
        },
        ProtocolCheck::AppOutdated { app, daemon } => Screen {
            title: "Shelbi was updated".into(),
            body: vec![format!(
                "The daemon speaks control protocol {daemon}, newer than this app's {app}. Relaunch to use the new version."
            )],
            fix: vec![FixStep::run(
                "If it still says this after relaunching, update the app:",
                APP_UPGRADE_COMMAND,
            )],
            details: protocols(vec![("app", Some(app)), ("daemon", Some(daemon))]),
            action: ScreenAction::Relaunch,
        },
    }
}

/// The relaunch bar's sentence: what changed, so a reload, an update, a new
/// build of the app and a hub the app can't talk to read differently.
pub fn relaunch_message(notice: &RelaunchNotice) -> String {
    const PAUSED: &str = "changes are paused until then; open sessions keep streaming.";
    match notice.kind {
        RelaunchKind::Updated => {
            let to = notice
                .daemon_version
                .as_deref()
                .filter(|v| *v != notice.app_version)
                .map(|v| format!(" to {v}"))
                .unwrap_or_default();
            format!("Shelbi was updated{to}. Relaunch to keep working: {PAUSED}")
        }
        RelaunchKind::Incompatible => format!(
            "The Shelbi hub restarted on a build this app can't talk to ({}). Relaunch to reconnect: {PAUSED}",
            notice.reason
        ),
        RelaunchKind::AppReplaced => {
            format!("A new build of the Shelbi app is installed. Relaunch to run it: {PAUSED}")
        }
        RelaunchKind::Unverified => format!(
            "Shelbi reloaded, and the app can't tell whether it is still the installed build ({}). Relaunch to keep working: {PAUSED}",
            notice.reason
        ),
    }
}

/// The reloading bar's sentence: the hub is on its way back, or (when it is
/// slow to) why it isn't yet. Never an update: nothing says there is one.
pub fn reloading_message(status: &ReloadStatus) -> String {
    match (&status.last_error, status.is_slow()) {
        (Some(error), true) => format!(
            "Shelbi reloaded, but the hub hasn't come back yet ({error}). Still trying: changes are paused until it reconnects; open sessions keep streaming."
        ),
        _ => "Reloading Shelbi: reconnecting to the hub. Changes are paused until it is back; open sessions keep streaming.".to_string(),
    }
}

/// `path` for a shell, single-quoted when it needs it.
fn shell_quote(path: &Path) -> String {
    let s = path.display().to_string();
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+~".contains(c))
    {
        s
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

// ---- rendering --------------------------------------------------------------

/// The in-flight screen: the wordmark and the current step.
pub fn render_progress(state: &BootstrapState, theme: &Theme) -> AnyElement {
    let label = state.progress_label().unwrap_or_default();
    let detail = match state {
        BootstrapState::StartingDaemon { cli } | BootstrapState::Connecting { cli } => Some(
            format!("{} (from {})", cli.path.display(), cli.source.label()),
        ),
        _ => None,
    };
    centered(theme)
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .type_style(Type::Heading)
                        .text_color(theme.accent)
                        .child("Shelbi"),
                )
                .child(div().text_color(theme.foreground).child(format!("{label}…")))
                .when_some(detail, |col, detail| {
                    col.child(div().type_style(Type::XSmall).text_color(theme.muted).child(detail))
                }),
        )
        .into_any_element()
}

/// A failure screen. `on_action` runs the screen's button.
pub fn render_failure(
    screen: &Screen,
    theme: &Theme,
    on_action: impl Fn(ScreenAction, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let action = screen.action;
    render_screen(
        screen,
        ("bootstrap-action", action.icon(), action.label()),
        theme,
        move |window, cx| on_action(action, window, cx),
    )
}

/// The label of a machine screen's way home: "Switch to This Mac" ("This
/// computer" off macOS).
pub fn switch_home_label() -> String {
    format!("Switch to {}", shelbi_app::settings::workspaces::LOCAL_LABEL)
}

/// Where the install instructions for a host without Shelbi are (the site's
/// install page: every platform's way, since the far host's OS isn't known).
pub const INSTALL_URL: &str = "https://shelbi.dev/install";
/// The machine screen's link to [`INSTALL_URL`].
pub const INSTALL_LINK_LABEL: &str = "Install Instructions";
/// The machine screen's way to the Connect dialog, prefilled with the host
/// and its error.
pub const CHANGE_HOST_LABEL: &str = "Change Host…";
/// The label of the Project gone screen's action.
pub const CLOSE_TAB_LABEL: &str = "Close Tab";
/// Each project's button on a machine that doesn't open natively here.
pub const TERMINAL_VIEW_LABEL: &str = "Open in Terminal View";

/// How long a connect runs before the screen counts the seconds.
pub const CONNECTING_COUNT_FROM: std::time::Duration = std::time::Duration::from_secs(3);

/// What a machine screen is about: one per machine state of plan section
/// 3.1 (a test reads it; the screen's words come with it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineScreenKind {
    /// The first connect of a hold is in flight.
    Connecting,
    /// It was up and is trying again (within the grace).
    Reconnecting,
    /// It can't be reached: its first connect failed, or it went down past
    /// the grace and Shelbi is still trying.
    Unreachable,
    /// It can't be reached, and Tailscale says it's offline.
    Offline,
    /// A sign-in was asked for and refused: Sign In asks again.
    SignIn,
    /// It wants a password or passphrase Shelbi couldn't ask for: a key.
    NeedsKey,
    /// Tailscale holds the sign-in until someone approves it in a browser.
    NeedsApproval,
    /// SSH doesn't trust its host key.
    HostKey,
    /// It has no Shelbi: Install Shelbi.
    NoShelbi,
    /// Shelbi is being installed or updated there, or that stopped part way:
    /// the checklist.
    SettingUp,
    /// Its Shelbi doesn't open in the full window here.
    NotNative,
    /// Its Shelbi changed while open natively: Reopen.
    Changed,
    /// Its Shelbi's daemon isn't running: Start Shelbi.
    Stopped,
    /// Any other failure, worded already.
    Failed,
    /// Not connected (let go, or nothing asked yet), with the window's line.
    NotConnected,
    /// The selected tab's project is no longer on the machine (its listing
    /// dropped it, `ms-machine-scope`, plan 6.6): Close Tab.
    ProjectGone,
}

/// A machine screen's main button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineAction {
    /// Connect again (a first connect that failed, or after a fix).
    TryAgain,
    /// Probe the dropped link now rather than at its next retry.
    TryNow,
    /// Let the link ask for a sign-in again, and connect.
    SignIn,
    /// Start Shelbi's daemon there (only ever on this click), and connect.
    StartShelbi,
    /// Install Shelbi there (only ever on this click), then connect.
    InstallShelbi,
    /// Update the copy Shelbi manages there (only ever on this click), then
    /// connect.
    UpdateShelbi,
    /// Decide again how the changed host opens.
    Reopen,
    /// Close the tab whose project left the machine.
    CloseTab,
}

impl MachineAction {
    pub fn label(self) -> &'static str {
        match self {
            MachineAction::TryAgain => "Try Again",
            MachineAction::TryNow => "Try Now",
            MachineAction::SignIn => shelbi_app::launch::remote::SIGN_IN_LABEL,
            MachineAction::StartShelbi => shelbi_app::launch::remote::START_DAEMON_LABEL,
            MachineAction::InstallShelbi => shelbi_app::launch::setup::INSTALL_LABEL,
            MachineAction::UpdateShelbi => shelbi_app::launch::setup::UPDATE_LABEL,
            MachineAction::Reopen => REOPEN_LABEL,
            MachineAction::CloseTab => CLOSE_TAB_LABEL,
        }
    }

    /// The button's label while its connect (or start) runs.
    pub fn busy_label(self) -> &'static str {
        match self {
            // Its own checklist shows what an install does; this waits on a
            // connect.
            MachineAction::TryAgain
            | MachineAction::TryNow
            | MachineAction::Reopen
            | MachineAction::InstallShelbi
            | MachineAction::UpdateShelbi => "Trying…",
            MachineAction::SignIn => "Signing In…",
            MachineAction::StartShelbi => shelbi_app::launch::connect::STARTING_LABEL,
            MachineAction::CloseTab => CLOSE_TAB_LABEL,
        }
    }

    fn icon(self) -> Icon {
        match self {
            MachineAction::TryAgain | MachineAction::TryNow | MachineAction::Reopen => icons::ARROW_PATH,
            MachineAction::SignIn => icons::LOCK_CLOSED,
            MachineAction::StartShelbi => icons::BOLT,
            MachineAction::InstallShelbi | MachineAction::UpdateShelbi => icons::ARROW_DOWN_CIRCLE,
            MachineAction::CloseTab => icons::X_MARK,
        }
    }

    /// The button's style: Close Tab is a way out, the rest a fix.
    fn kind(self) -> ButtonKind {
        match self {
            MachineAction::CloseTab => ButtonKind::Secondary,
            _ => ButtonKind::Success,
        }
    }
}

/// A click on a machine screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineClick {
    /// The main button.
    Action(MachineAction),
    /// Switch to This Mac.
    Home,
    /// Change Host…: the Connect dialog, prefilled.
    ChangeHost,
    /// Open this project in its terminal view (a machine that doesn't open
    /// natively here).
    TerminalView(RemoteSession),
    /// The install instructions ([`INSTALL_URL`]).
    Install,
    /// The page where the user approves the sign-in.
    OpenLink(ApprovalLink),
    /// A button of the setup's checklist.
    Setup(SetupPress),
}

/// What a window on a remote machine that isn't up shows in place of its
/// shell (plan section 4.3): built from the machine's state by
/// [`MachineScreen::of`], drawn by [`render_machine_screen`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineScreen {
    pub kind: MachineScreenKind,
    /// The machine's name (the bare host).
    pub host: String,
    pub title: String,
    /// What happened and what to do, a paragraph each.
    pub body: Vec<String>,
    /// A command to run in a terminal, with a copy button (the host key's
    /// `ssh devbox`), or the link in [`approval`](Self::approval).
    pub command: Option<String>,
    /// Where the user approves the sign-in, when it waits for that.
    pub approval: Option<ApprovalLink>,
    /// The main button, if there is one to press.
    pub action: Option<MachineAction>,
    /// Its connect (or start) is running: the button waits.
    pub busy: bool,
    /// Change Host… shows (only where another address might be the fix).
    pub change_host: bool,
    /// The install instructions link shows.
    pub install: bool,
    /// The host's projects, each with Open in Terminal View.
    pub projects: Vec<RemoteSession>,
    /// The setup's checklist and buttons.
    pub setup: Option<SetupFlow>,
}

/// Everything about a machine its screen reads (the registry's state and
/// the window's).
#[derive(Debug, Clone, Default)]
pub struct MachineFacts<'a> {
    /// The host as the window keys it (`jlong@devbox` stays whole for
    /// commands; the screen names it bare).
    pub host: &'a str,
    pub status: Option<&'a MachineStatus>,
    /// The failure behind an error (ssh's reason, the sign-in line).
    pub cause: Option<&'a RemoteError>,
    /// The tab waiting on it, if any.
    pub project: Option<&'a str>,
    /// Whether a connect could be asked for (a tab to connect for, or a
    /// hold to probe): Try Again shows only then.
    pub can_connect: bool,
    /// A connect, probe or start is running.
    pub busy: bool,
    /// How long it has been connecting.
    pub connecting_for: Option<std::time::Duration>,
    /// How long ago its link went down.
    pub down_for: Option<std::time::Duration>,
    /// What Tailscale adds when it can't be reached but isn't offline.
    pub tailnet: Option<Unreachable>,
    /// What was found out since about why it can't be reached.
    pub diagnosis: Option<&'a str>,
    /// The wall clock.
    pub now: DateTime<Utc>,
    /// The listing it gave, when it doesn't open natively.
    pub listing: Option<&'a RemoteListing>,
    /// The window's own line when the machine has no error of its own
    /// (let go, or a connect it asked for came back empty).
    pub line: Option<&'a str>,
    /// The selected tab's project, gone from the machine's listing: that
    /// says so whatever the machine's state.
    pub gone: Option<&'a str>,
    /// Shelbi being installed or updated there.
    pub setup: Option<SetupFlow>,
}

impl MachineScreen {
    fn new(kind: MachineScreenKind, host: &str, title: String) -> MachineScreen {
        MachineScreen {
            kind,
            host: host.to_string(),
            title,
            body: Vec::new(),
            command: None,
            approval: None,
            action: None,
            busy: false,
            change_host: false,
            install: false,
            projects: Vec::new(),
            setup: None,
        }
    }

    fn say(mut self, line: impl Into<String>) -> Self {
        let line = line.into();
        if !line.trim().is_empty() {
            self.body.push(line);
        }
        self
    }

    /// What was found out after the error was shown, in a paragraph of its own.
    fn say_found(self, found: Option<&str>) -> Self {
        self.say(found.unwrap_or_default().replace('\'', "’"))
    }

    fn act(mut self, action: MachineAction) -> Self {
        self.action = Some(action);
        self
    }

    /// Whether it's the progress layout (no warning, no button but the
    /// way home).
    pub fn in_progress(&self) -> bool {
        matches!(self.kind, MachineScreenKind::Connecting | MachineScreenKind::Reconnecting)
    }

    /// The screen for a machine in `facts`' state (plan section 3.1). A
    /// connected machine has none unless the window still waits on it
    /// (`project` or its listing): then it reads as connecting.
    pub fn of(facts: &MachineFacts) -> MachineScreen {
        use MachineScreenKind as K;
        let full = facts.host;
        let host = shelbi_app::remote_window::bare_host(full).to_string();
        let cause = facts.cause.map(|c| c.to_string());
        let try_again = |s: MachineScreen| if facts.can_connect { s.act(MachineAction::TryAgain) } else { s };
        if let Some(project) = facts.gone {
            return MachineScreen::new(K::ProjectGone, &host, format!("{project} was removed from {host}"))
                .say(format!("Shelbi on {host} no longer has this project."))
                .act(MachineAction::CloseTab);
        }
        if let Some(setup) = facts.setup.clone() {
            let mut s = MachineScreen::new(K::SettingUp, &host, setup.title());
            // Stopped part way: the other ways on are there too.
            if !setup.running() {
                s.change_host = true;
                s.install = setup.failed() && matches!(setup.kind(), SetupKind::Install);
                s.projects = facts.listing.map(|listing| listing_sessions(full, listing)).unwrap_or_default();
            }
            s.setup = Some(setup);
            return s;
        }
        let mut screen = match facts.status {
            None | Some(MachineStatus::Recent) => match facts.line {
                Some(line) if !facts.busy => try_again(
                    MachineScreen::new(K::NotConnected, &host, format!("Not connected to {host}")).say(line),
                ),
                _ => connecting(&host, facts),
            },
            Some(MachineStatus::Connecting) | Some(MachineStatus::Connected) => connecting(&host, facts),
            Some(MachineStatus::Reconnecting) => MachineScreen::new(K::Reconnecting, &host, format!("Reconnecting to {host}…"))
                .say(format!("Shelbi lost its connection to {host} and is trying again.")),
            Some(MachineStatus::Error(error)) => match error {
                MachineError::Unreachable { retrying: true } => {
                    let when = facts.down_for.map(ago).unwrap_or_else(|| "a while ago".into());
                    let lost = format!("Shelbi lost its connection to {host} {when} and is still trying.");
                    let s = MachineScreen::new(K::Unreachable, &host, format!("Can’t reach {host}"));
                    match &facts.tailnet {
                        Some(tailnet) => s.say(lost).say(tailnet_line(&host, tailnet, facts.diagnosis)),
                        None if facts.diagnosis.is_some() => s.say(lost),
                        None => s.say(format!("{lost} Check that it’s on and answers over SSH.")),
                    }
                    .say_found(facts.diagnosis)
                    .act(MachineAction::TryNow)
                }
                MachineError::Unreachable { retrying: false } => {
                    let s = MachineScreen::new(K::Unreachable, &host, format!("Can’t reach {host}"));
                    try_again(match &facts.tailnet {
                        Some(tailnet) => s.say(tailnet_line(&host, tailnet, facts.diagnosis)),
                        None => {
                            let s = s.say(cause.unwrap_or_else(|| format!("Shelbi couldn’t connect to {host}.")));
                            // Without Tailscale, all there is to find out is
                            // that it does answer over SSH.
                            match facts.diagnosis {
                                Some(_) => s,
                                None => s.say("Check that it’s on and answers over SSH, then try again."),
                            }
                        }
                    })
                    .say_found(facts.diagnosis)
                }
                MachineError::Offline(offline) => {
                    let seen = match offline.last_seen {
                        _ if offline.expired => "Its Tailscale key has expired. Sign in to Tailscale on it again.".into(),
                        Some(seen) => format!(
                            "Tailscale last saw it {}. Check that it’s on and awake.",
                            shelbi_state::tailnet::ago(seen, facts.now)
                        ),
                        None => "Tailscale says it’s offline. Check that it’s on and awake.".to_string(),
                    };
                    // It was connected before, or this was its first connect.
                    let then = if facts.down_for.is_some() { "reconnects" } else { "connects" };
                    MachineScreen::new(K::Offline, &host, format!("{host} is offline"))
                        .say(format!("{seen} Shelbi {then} when it comes back."))
                        .act(MachineAction::TryNow)
                }
                MachineError::SignIn { asked: true } => {
                    let line = facts
                        .cause
                        .map(shelbi_app::remote_window::sign_in_notice)
                        .unwrap_or_else(|| format!("Shelbi couldn’t sign in to {host}."));
                    MachineScreen::new(K::SignIn, &host, format!("Sign in to {host}"))
                        .say(line)
                        .say("Shelbi won’t ask again until you sign in.")
                        .act(MachineAction::SignIn)
                }
                MachineError::SignIn { asked: false } => {
                    let mut s = try_again(
                        MachineScreen::new(K::NeedsKey, &host, format!("{host} needs an SSH key"))
                            .say(cause.unwrap_or_else(|| format!("Shelbi couldn’t sign in to {host}."))),
                    );
                    s.change_host = true;
                    s
                }
                MachineError::NeedsApproval { link } => {
                    let mut s = try_again(
                        MachineScreen::new(K::NeedsApproval, &host, format!("{host} needs your approval"))
                            .say(format!(
                                "Tailscale wants you to approve the sign-in to {host}. Open this link in a \
                                 browser, approve it, then try again:"
                            )),
                    );
                    s.command = Some(link.to_string());
                    s.approval = Some(link.clone());
                    s
                }
                MachineError::HostKey => {
                    let mut s = try_again(
                        MachineScreen::new(K::HostKey, &host, format!("{host}’s host key isn’t trusted"))
                            .say(format!(
                                "SSH doesn’t trust the key {host} answered with: it’s new to this Mac, or it \
                                 changed. Shelbi never accepts a host key for you."
                            ))
                            .say(format!(
                                "Connect once in a terminal to check the key, accept it if it’s {host}’s, \
                                 then try again:"
                            )),
                    );
                    s.command = Some(format!("ssh {full}"));
                    s.change_host = true;
                    s
                }
                MachineError::NoShelbi => {
                    let mut s = MachineScreen::new(K::NoShelbi, &host, format!("Shelbi isn’t installed on {host}"))
                        .say(format!("{host} answered, but it has no Shelbi to connect to."))
                        .say(SetupKind::Install.note(full))
                        .act(MachineAction::InstallShelbi);
                    s.install = true;
                    s.change_host = true;
                    s
                }
                MachineError::NotNative { notice } => {
                    let s = MachineScreen::new(K::NotNative, &host, format!("{host} opens in its terminal view"))
                        .say(not_native_line(&host, notice, facts.listing));
                    // Only the copy Shelbi manages there is Shelbi's to update.
                    let update = facts
                        .listing
                        .and_then(RemoteListing::setup)
                        .or_else(|| facts.cause.and_then(RemoteError::setup));
                    let here = facts
                        .listing
                        .is_some_and(|l| l.window_decision(&host).update() == Some(shelbi_app::launch::window::Update::Here));
                    let side = if here { shelbi_app::settings::workspaces::LOCAL_PHRASE } else { host.as_str() };
                    let until = format!("Its projects open in the terminal view until Shelbi on {side} is updated.");
                    let mut s = match update.filter(|_| !here) {
                        Some(update) => s
                            .say(until)
                            .say(update.note(full))
                            .act(MachineAction::UpdateShelbi),
                        None => try_again(s.say(format!("{until} Try again once it is."))),
                    };
                    s.projects = facts
                        .listing
                        .map(|listing| listing_sessions(full, listing))
                        .unwrap_or_default();
                    s
                }
                MachineError::Changed { notice } => MachineScreen::new(K::Changed, &host, format!("Shelbi on {host} changed"))
                    .say(notice.clone())
                    .act(MachineAction::Reopen),
                MachineError::DaemonStopped => MachineScreen::new(K::Stopped, &host, format!("Shelbi isn’t running on {host}"))
                    .say(format!(
                        "Shelbi is installed on {host}, but its daemon isn’t running. Shelbi starts it \
                         only when you ask."
                    ))
                    .act(MachineAction::StartShelbi),
                MachineError::Failed(message) => {
                    let mut s = try_again(
                        MachineScreen::new(K::Failed, &host, format!("Can’t connect to {host}")).say(message.clone()),
                    );
                    s.change_host = true;
                    s
                }
            },
        };
        screen.busy = facts.busy && screen.action.is_some();
        screen
    }
}

/// What Tailscale adds about a machine that can't be reached but isn't
/// offline: it was renamed, or it's online and something else is wrong. Nothing
/// when the failure was Shelbi's and `found` says more about that.
fn tailnet_line(host: &str, tailnet: &Unreachable, found: Option<&str>) -> String {
    if found.is_some() && tailnet.failure.part == FailedPart::Shelbi {
        return String::new();
    }
    let line = tailnet.sentence(host).unwrap_or_default().replace('\'', "’");
    let line = match line.strip_prefix(&format!("{host} is online, ")) {
        Some(rest) => format!("It’s online on your tailnet, {rest}"),
        None => line,
    };
    format!("{}.", line.trim_end_matches('.'))
}

/// "Connecting to devbox…", the waiting tab, and the seconds once it's slow.
fn connecting(host: &str, facts: &MachineFacts) -> MachineScreen {
    let mut s = MachineScreen::new(MachineScreenKind::Connecting, host, format!("Connecting to {host}…"));
    if let Some(project) = facts.project {
        s = s.say(format!("{project} opens here once Shelbi reaches {host}."));
    }
    if let Some(for_) = facts.connecting_for.filter(|d| *d >= CONNECTING_COUNT_FROM) {
        let secs = for_.as_secs();
        s = s.say(format!("{secs} seconds so far."));
    }
    s
}

/// The version line of a machine that doesn't open natively: both
/// versions when they differ ("Shelbi on devbox is 0.12.1 and this Mac has
/// 0.13.0."), else the decision's own line.
fn not_native_line(host: &str, notice: &str, listing: Option<&RemoteListing>) -> String {
    use shelbi_app::launch::window::Refusal;
    use shelbi_app::launch::WindowDecision;
    let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
    match listing.map(|l| l.window_decision(host)) {
        Some(WindowDecision::Fallback { local, remote, why }) if local != remote => {
            let versions = format!("Shelbi on {host} is {remote} and {here} has {local}");
            match why {
                Refusal::TooOld => format!("{versions}."),
                Refusal::Needs { feature, .. } => format!("{versions}, and they don't agree on {}.", feature.title),
            }
        }
        _ => notice.to_string(),
    }
}

/// The sessions a host's listing offers, one per project.
fn listing_sessions(host: &str, listing: &RemoteListing) -> Vec<RemoteSession> {
    listing
        .projects
        .iter()
        .map(|p| RemoteSession {
            host: host.to_string(),
            user: listing.user.clone(),
            project: p.name.clone(),
            label: p.label.clone(),
            path: p.path.clone(),
        })
        .collect()
}

/// "2 minutes ago": how long ago a link went down (never under a minute: a
/// machine is red only past the grace).
fn ago(d: std::time::Duration) -> String {
    let minutes = (d.as_secs() / 60).max(1);
    match minutes {
        1 => "a minute ago".into(),
        m if m < 60 => format!("{m} minutes ago"),
        m if m < 120 => "an hour ago".into(),
        m => format!("{} hours ago", m / 60),
    }
}

/// What a window on a remote machine that isn't up shows in place of its
/// shell, under its tab bar (the tabs stay a click away): its state, the
/// one button that fits it, and always Switch to This Mac
/// ([`switch_home_label`]), so the user can leave. Selectors:
/// `machine-screen`, `machine-screen-action`, `machine-screen-local`,
/// `machine-screen-change-host`, `machine-screen-install`,
/// `machine-screen-terminal-<n>` (each project's Open in Terminal View).
pub fn render_machine_screen(
    screen: &MachineScreen,
    theme: &Theme,
    on_click: impl Fn(MachineClick, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let on_click = std::rc::Rc::new(on_click);
    let click = |what: MachineClick| {
        let on_click = on_click.clone();
        move |_: &gpui::ClickEvent, window: &mut gpui::Window, cx: &mut gpui::App| on_click(what.clone(), window, cx)
    };
    let heading = div()
        .type_style(Type::Heading)
        .text_color(theme.text_loud)
        .child(screen.title.clone());
    let mut column = div().flex().flex_col().gap_4().w(px(COLUMN_WIDTH)).max_w_full();
    let going = screen.setup.as_ref().is_some_and(|s| !s.failed());
    column = if screen.in_progress() {
        column.items_center().child(heading)
    } else if going {
        // The checklist's marks say how it stands.
        column.child(heading)
    } else {
        column.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(heroicon(icons::EXCLAMATION_TRIANGLE).text_color(theme.warning))
                .child(heading),
        )
    };
    if let Some(setup) = &screen.setup {
        column = column.child(super::host_setup::checklist(setup, theme));
    }
    let body_color = if screen.in_progress() { theme.muted } else { theme.foreground };
    for paragraph in &screen.body {
        column = column.child(div().text_color(body_color).child(paragraph.clone()));
    }
    if let Some(command) = &screen.command {
        column = column.child(command_box(0, command, theme));
    }
    if screen.install {
        column = column.child(
            div().flex().flex_row().child(
                style::icon_label_button(
                    "machine-screen-install",
                    icons::ARROW_TOP_RIGHT_ON_SQUARE,
                    INSTALL_LINK_LABEL,
                    ButtonKind::Secondary,
                    ButtonSize::Base,
                    theme,
                )
                .on_click(click(MachineClick::Install)),
            ),
        );
    }
    if !screen.projects.is_empty() {
        let rows = screen.projects.iter().enumerate().map(|(ix, session)| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2()
                .when(ix > 0, |row| row.border_t_1().border_color(theme.divider))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_color(theme.text_loud).child(session.display_label().to_string()))
                        .child(div().type_style(Type::XSmall).text_color(theme.muted).child(session.path.clone())),
                )
                .child(
                    style::icon_label_button(
                        SharedString::from(format!("machine-screen-terminal-{ix}")),
                        icons::COMMAND_LINE,
                        TERMINAL_VIEW_LABEL,
                        ButtonKind::Secondary,
                        ButtonSize::Small,
                        theme,
                    )
                    .on_click(click(MachineClick::TerminalView(session.clone()))),
                )
        });
        column = column.child(
            div()
                .flex()
                .flex_col()
                .rounded_lg()
                .bg(theme.well)
                .border_1()
                .border_color(theme.divider)
                .children(rows),
        );
    }
    let mut buttons = div().flex().flex_row().flex_wrap().gap_2();
    if let Some(setup) = &screen.setup {
        let on_click = on_click.clone();
        let press = super::host_setup::buttons(setup, theme, move |press, window, cx| {
            on_click(MachineClick::Setup(press), window, cx)
        });
        // The main button first, as this screen's others.
        buttons = buttons.children(press.into_iter().rev());
    }
    // Approving it is what helps, and trying again comes after that.
    if let Some(link) = &screen.approval {
        buttons = buttons.child(
            style::icon_label_button(
                "machine-screen-open-link",
                icons::ARROW_TOP_RIGHT_ON_SQUARE,
                shelbi_app::settings::tailscale_ssh::OPEN_LINK_LABEL,
                ButtonKind::Success,
                ButtonSize::Base,
                theme,
            )
            .on_click(click(MachineClick::OpenLink(link.clone()))),
        );
    }
    if let Some(action) = screen.action {
        let kind = if screen.approval.is_some() { ButtonKind::Secondary } else { action.kind() };
        buttons = buttons.child(if screen.busy {
            style::pending_button(
                "machine-screen-action",
                action.busy_label(),
                crate::elements::spinner::spinner_sized("machine-screen-busy", theme.foreground, 16.0),
                kind,
                ButtonSize::Base,
                theme,
            )
        } else {
            style::icon_label_button(
                "machine-screen-action",
                action.icon(),
                action.label(),
                kind,
                ButtonSize::Base,
                theme,
            )
            .on_click(click(MachineClick::Action(action)))
        });
    }
    if screen.change_host {
        buttons = buttons.child(
            style::button(
                "machine-screen-change-host",
                CHANGE_HOST_LABEL,
                ButtonKind::Secondary,
                ButtonSize::Base,
                false,
                theme,
            )
            .on_click(click(MachineClick::ChangeHost)),
        );
    }
    buttons = buttons.child(
        style::button(
            "machine-screen-local",
            switch_home_label(),
            ButtonKind::Secondary,
            ButtonSize::Base,
            false,
            theme,
        )
        .on_click(click(MachineClick::Home)),
    );
    column = column.child(buttons);
    centered(theme)
        // On the window's card, which paints its own canvas.
        .bg(theme.nested(theme.canvas))
        .debug_selector(|| "machine-screen".into())
        .child(column)
        .into_any_element()
}

/// A full-window screen: `screen`'s title, body, fix and details, and one
/// button (`id`, icon, label) that runs `on_click`.
fn render_screen(
    screen: &Screen,
    (id, icon, label): (&'static str, Icon, &'static str),
    theme: &Theme,
    on_click: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let mut column = div()
        .flex()
        .flex_col()
        .gap_4()
        .w(px(COLUMN_WIDTH))
        .max_w_full()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    heroicon(icons::EXCLAMATION_TRIANGLE)
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .type_style(Type::Heading)
                        .text_color(theme.text_loud)
                        .child(screen.title.clone()),
                ),
        );
    for paragraph in &screen.body {
        column = column.child(div().text_color(theme.foreground).child(paragraph.clone()));
    }
    for (ix, step) in screen.fix.iter().enumerate() {
        let mut block = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_color(theme.foreground).child(step.text.clone()));
        if let Some(command) = &step.command {
            block = block.child(command_box(ix, command, theme));
        }
        column = column.child(block);
    }
    if let Some((label, lines)) = &screen.details {
        let mut block = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_color(theme.muted).child(label.clone()));
        if !lines.is_empty() {
            block = block.child(
                div()
                    .flex()
                    .flex_col()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.well)
                    .border_1()
                    .border_color(theme.divider)
                    .type_style(Type::XSmall)
                    .text_color(theme.foreground)
                    .children(lines.iter().map(|line| div().child(line.clone()))),
            );
        }
        column = column.child(block);
    }
    column = column.child(
        div().flex().flex_row().child(
            style::icon_label_button(id, icon, label, ButtonKind::Success, ButtonSize::Base, theme)
                .on_click(move |_, window, cx| on_click(window, cx)),
        ),
    );
    centered(theme).child(column).into_any_element()
}

/// The relaunch bar along the foot of the window, under the sidebar and
/// the main area: a bar of its own on the window's background.
pub fn render_relaunch_bar(
    notice: &RelaunchNotice,
    theme: &Theme,
    on_relaunch: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let label = ScreenAction::Relaunch.label();
    render_action_bar("relaunch", relaunch_message(notice), label, theme, on_relaunch)
}

/// The bar along the foot of the window while the hub reloads: the
/// relaunch bar's place and look, with no button (there's nothing to do but
/// wait; it goes when the hub is back).
pub fn render_reloading_bar(status: &ReloadStatus, theme: &Theme) -> AnyElement {
    let icon = if status.is_slow() {
        heroicon(icons::EXCLAMATION_TRIANGLE).text_color(theme.warning)
    } else {
        heroicon(icons::ARROW_PATH).text_color(theme.muted)
    };
    style::notice_band(theme.opaque().notice, theme)
        .lone()
        .mx(px(card::EDGE))
        .mb(px(card::EDGE))
        .debug_selector(|| "reloading-bar".to_string())
        .child(
            div()
                .flex()
                .flex_row()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(icon)
                .child(reloading_message(status)),
        )
        .into_any_element()
}

/// A bar like the relaunch bar: `message` and one button, `label`, along
/// the foot of the window. A remote window's "Shelbi isn't running on
/// devbox." with Start Shelbi draws it.
pub fn render_action_bar(
    id: &'static str,
    message: impl Into<gpui::SharedString>,
    label: &'static str,
    theme: &Theme,
    on_click: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let selector = format!("{id}-bar");
    style::notice_band(theme.opaque().notice, theme)
        .lone()
        .mx(px(card::EDGE))
        .mb(px(card::EDGE))
        .debug_selector(move || selector)
        .child(
            div()
                .flex()
                .flex_row()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(heroicon(icons::EXCLAMATION_TRIANGLE).text_color(theme.warning))
                .child(message.into()),
        )
        .child(style::band_button(
            style::button(id, label, ButtonKind::Success, ButtonSize::Base, false, theme)
                .on_click(move |_, window, cx| on_click(window, cx)),
            theme,
        ))
        .into_any_element()
}

/// A full-window, centered, scrollable stage.
fn centered(theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id("bootstrap-stage")
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .size_full()
        .p_8()
        .overflow_y_scroll()
        .bg(theme.canvas)
        .type_style(Type::Base)
}

/// A command in a monospace box with a copy button.
pub(crate) fn command_box(ix: usize, command: &str, theme: &Theme) -> impl IntoElement {
    let copy: SharedString = command.to_string().into();
    div()
        .flex()
        .flex_row()
        .justify_between()
        .gap_2()
        .items_center()
        .py_1()
        .pl_3()
        .pr_1()
        .rounded_lg()
        .bg(theme.well)
        .border_1()
        .border_color(theme.divider)
        .font_family(crate::elements::terminal::metrics::PRIMARY_FAMILY)
        .type_style(Type::XSmall)
        .child(
            div()
                .flex()
                .flex_col()
                .text_color(theme.text_loud)
                .children(command.lines().map(|line| div().child(line.to_string()))),
        )
        .child(
            style::icon_button(
                SharedString::from(format!("copy-command-{ix}")),
                icons::CLIPBOARD_DOCUMENT,
                style::IconButtonSize::Small,
                false,
                theme,
            )
            .tooltip(style::tooltip("Copy"))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()))
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::daemon::DaemonFailure;
    use std::path::PathBuf;

    fn commands(screen: &Screen) -> Vec<&str> {
        screen
            .fix
            .iter()
            .filter_map(|s| s.command.as_deref())
            .collect()
    }

    #[test]
    fn cli_not_found_lists_the_paths_searched_and_the_setting() {
        let screen = failure_screen(&Failure::CliNotFound(CliNotFound {
            searched: vec![
                PathBuf::from("/usr/bin/shelbi"),
                PathBuf::from("/opt/homebrew/bin/shelbi"),
            ],
            setting: None,
            config_error: None,
        }));
        let (label, lines) = screen.details.clone().unwrap();
        assert_eq!(label, "Searched:");
        assert_eq!(lines, ["/usr/bin/shelbi", "/opt/homebrew/bin/shelbi"]);
        assert!(commands(&screen).contains(&INSTALL_COMMAND));
        assert!(commands(&screen).iter().any(|c| c.contains("cli_path:")));
        assert_eq!(screen.action, ScreenAction::Retry);
    }

    #[test]
    fn a_bad_setting_is_named_instead_of_offering_an_install() {
        let screen = failure_screen(&Failure::CliNotFound(CliNotFound {
            searched: vec![PathBuf::from("/nope/shelbi")],
            setting: Some(PathBuf::from("/nope/shelbi")),
            config_error: None,
        }));
        assert!(screen.body[0].contains("/nope/shelbi"), "{:?}", screen.body);
        assert!(!commands(&screen).contains(&INSTALL_COMMAND));
    }

    #[test]
    fn daemon_failure_shows_the_stderr_tail_and_the_command_to_rerun() {
        let screen = failure_screen(&Failure::DaemonFailedToStart {
            cli: PathBuf::from("/Applications/My Tools/shelbi"),
            failure: DaemonFailure {
                reason: "`shelbi daemon` exited during startup (exit status: 2)".into(),
                stderr_tail: vec!["error: bad key".into()],
                stderr_log: Some(PathBuf::from("/h/logs/desktop-daemon-start.log")),
            },
        });
        assert_eq!(screen.details.as_ref().unwrap().1, ["error: bad key"]);
        assert!(screen
            .details
            .as_ref()
            .unwrap()
            .0
            .contains("desktop-daemon-start.log"));
        assert_eq!(
            commands(&screen)[0],
            "'/Applications/My Tools/shelbi' daemon"
        );
    }

    #[test]
    fn the_unreachable_socket_screen_names_the_socket_and_the_restart() {
        let screen = failure_screen(&Failure::ControlUnreachable {
            socket: PathBuf::from("/h/control.sock"),
            error: "connection refused".into(),
        });
        assert!(screen.body[1].contains("/h/control.sock"));
        assert_eq!(commands(&screen), [DAEMON_RESTART_COMMAND]);
    }

    #[test]
    fn app_newer_shows_both_versions_and_brew_upgrade() {
        let screen = failure_screen(&Failure::VersionMismatch(VersionCheck::AppNewer {
            app: "0.11.0".into(),
            cli: "0.10.0".into(),
        }));
        assert!(screen.body[0].contains("0.11.0") && screen.body[0].contains("0.10.0"));
        assert_eq!(commands(&screen), [UPGRADE_COMMAND]);
        assert_eq!(screen.action, ScreenAction::Retry);
    }

    #[test]
    fn an_outdated_app_offers_a_relaunch() {
        let screen = failure_screen(&Failure::VersionMismatch(VersionCheck::AppOutdated {
            app: "0.10.0".into(),
            daemon: "0.11.0".into(),
        }));
        assert_eq!(screen.action, ScreenAction::Relaunch);
    }

    #[test]
    fn a_stale_daemon_offers_a_restart() {
        let screen = failure_screen(&Failure::VersionMismatch(VersionCheck::DaemonStale {
            app: "0.11.0".into(),
            daemon: "0.10.0".into(),
        }));
        assert_eq!(commands(&screen), [DAEMON_RESTART_COMMAND]);
    }

    /// The daemon answered with an older protocol, and the CLI a restart
    /// would run speaks it too: upgrade the CLI, never "unreachable".
    #[test]
    fn an_older_protocol_under_an_older_cli_names_the_cli_and_both_protocols() {
        let screen = failure_screen(&Failure::ProtocolMismatch {
            cli: PathBuf::from("/Users/me/bin/shelbi"),
            check: ProtocolCheck::CliOlder {
                app: 6,
                cli: Some(4),
                daemon: 4,
            },
        });
        assert_eq!(screen.title, "The shelbi CLI is older than this app");
        assert_eq!(
            screen.body,
            ["/Users/me/bin/shelbi speaks control protocol 4; this app needs 6."]
        );
        assert!(screen.fix[0].text.contains(UPGRADE_COMMAND), "{:?}", screen.fix);
        assert_eq!(commands(&screen), [DAEMON_RESTART_COMMAND]);
        assert_eq!(screen.action, ScreenAction::Retry);
        let all = format!("{} {:?}", screen.title, screen.body);
        assert!(!all.contains("reach") && !all.contains("didn't answer"), "{all}");
    }

    #[test]
    fn a_cli_too_old_to_report_its_protocol_falls_back_to_the_daemons() {
        let screen = failure_screen(&Failure::ProtocolMismatch {
            cli: PathBuf::from("/Users/me/bin/shelbi"),
            check: ProtocolCheck::CliOlder {
                app: 6,
                cli: None,
                daemon: 4,
            },
        });
        assert_eq!(screen.title, "The shelbi CLI is older than this app");
        let body = &screen.body[0];
        assert!(body.contains("protocol 4") && body.contains("needs 6"), "{body}");
        assert!(body.contains("/Users/me/bin/shelbi"), "{body}");
        assert_eq!(commands(&screen), [DAEMON_RESTART_COMMAND]);
    }

    /// The CLI was upgraded but the daemon wasn't restarted: the same restart
    /// offer the version-string check gives.
    #[test]
    fn an_older_protocol_under_a_current_cli_offers_a_daemon_restart() {
        let screen = failure_screen(&Failure::ProtocolMismatch {
            cli: PathBuf::from("/opt/homebrew/bin/shelbi"),
            check: ProtocolCheck::DaemonStale {
                app: 6,
                cli: 6,
                daemon: 4,
            },
        });
        let stale = failure_screen(&Failure::VersionMismatch(VersionCheck::DaemonStale {
            app: "0.11.0".into(),
            daemon: "0.10.0".into(),
        }));
        assert_eq!(screen.title, stale.title);
        assert_eq!(screen.fix, stale.fix);
        assert_eq!(commands(&screen), [DAEMON_RESTART_COMMAND]);
        assert!(!screen.fix[0].text.contains(UPGRADE_COMMAND));
        assert_eq!(screen.action, ScreenAction::Retry);
    }

    #[test]
    fn a_newer_protocol_offers_a_relaunch() {
        let screen = failure_screen(&Failure::ProtocolMismatch {
            cli: PathBuf::from("/opt/homebrew/bin/shelbi"),
            check: ProtocolCheck::AppOutdated { app: 6, daemon: 7 },
        });
        assert_eq!(screen.action, ScreenAction::Relaunch);
    }

    #[test]
    fn the_relaunch_message_names_the_new_version_when_known() {
        let notice = RelaunchNotice {
            kind: RelaunchKind::Updated,
            app_version: "0.10.0".into(),
            daemon_version: Some("0.11.0".into()),
            reason: "x".into(),
        };
        assert!(relaunch_message(&notice).starts_with("Shelbi was updated to 0.11.0."));
        let reload = RelaunchNotice {
            daemon_version: Some("0.10.0".into()),
            ..notice
        };
        assert!(relaunch_message(&reload).starts_with("Shelbi was updated."));
    }

    #[test]
    fn each_relaunch_reads_as_what_happened() {
        let notice = |kind| RelaunchNotice {
            kind,
            app_version: "0.10.0".into(),
            daemon_version: None,
            reason: "the hub speaks control protocol 9; this app speaks 8".into(),
        };
        assert!(relaunch_message(&notice(RelaunchKind::AppReplaced))
            .starts_with("A new build of the Shelbi app is installed."));
        let incompatible = relaunch_message(&notice(RelaunchKind::Incompatible));
        assert!(incompatible.contains("can't talk to"), "{incompatible}");
        assert!(incompatible.contains("control protocol 9"), "{incompatible}");
        for kind in [RelaunchKind::AppReplaced, RelaunchKind::Incompatible, RelaunchKind::Unverified] {
            assert!(!relaunch_message(&notice(kind)).contains("updated"), "{kind:?}");
        }
    }

    #[test]
    fn a_reload_reads_as_a_reload_until_it_is_slow_then_names_the_error() {
        let mut status = ReloadStatus {
            reason: "shelbi reload".into(),
            since: std::time::Instant::now(),
            attempts: 2,
            last_error: Some("connection refused".into()),
            announced_error: None,
        };
        let reloading = reloading_message(&status);
        assert!(reloading.starts_with("Reloading Shelbi"), "{reloading}");
        assert!(!reloading.contains("updated"));
        status.since -= crate::platform::control::RELOAD_SLOW;
        let slow = reloading_message(&status);
        assert!(slow.contains("hasn't come back yet (connection refused)"), "{slow}");
        assert!(!slow.contains("updated"));
    }

    mod machine_screens {
        use super::super::*;
        use shelbi_app::launch::machines::{MachineError, MachineStatus};
        use shelbi_state::tailnet::{FailedPart, Failure, Offline};
        use std::time::Duration;

        fn now() -> DateTime<Utc> {
            "2026-12-15T14:00:00Z".parse().unwrap()
        }

        /// Last seen two hours ago.
        fn gone() -> Offline {
            Offline { last_seen: Some(now() - chrono::TimeDelta::hours(2)), expired: false }
        }

        fn of(status: MachineStatus, cause: Option<RemoteError>) -> MachineScreen {
            MachineScreen::of(&MachineFacts {
                host: "jlong@devbox",
                status: Some(&status),
                cause: cause.as_ref(),
                project: Some("web"),
                can_connect: true,
                now: now(),
                ..MachineFacts::default()
            })
        }

        fn every_error() -> Vec<(MachineError, Option<RemoteError>)> {
            let host = "jlong@devbox".to_string();
            let link = crate::links::staged_approval("https://login.tailscale.com/a/123");
            vec![
                (MachineError::Unreachable { retrying: false }, Some(RemoteError::Unreachable { host: host.clone(), reason: "timed out".into() })),
                (MachineError::Unreachable { retrying: true }, None),
                (MachineError::Offline(gone()), Some(RemoteError::Unreachable { host: host.clone(), reason: "timed out".into() })),
                (MachineError::SignIn { asked: true }, Some(RemoteError::AuthFailed { host: host.clone(), reason: "denied".into(), asked: true })),
                (MachineError::SignIn { asked: false }, Some(RemoteError::AuthFailed { host: host.clone(), reason: "denied".into(), asked: false })),
                (MachineError::NeedsApproval { link: link.clone() }, Some(RemoteError::NeedsApproval { host: host.clone(), link })),
                (MachineError::HostKey, Some(RemoteError::HostKey { host: host.clone() })),
                (MachineError::NoShelbi, Some(RemoteError::NoShelbi { host: host.clone() })),
                (MachineError::NotNative { notice: "Shelbi on devbox can't open a full window here.".into() }, None),
                (MachineError::Changed { notice: "Shelbi on devbox changed.".into() }, None),
                (MachineError::DaemonStopped, Some(RemoteError::DaemonStopped { host: host.clone() })),
                (MachineError::Failed("Shelbi couldn't read devbox's listing.".into()), None),
            ]
        }

        #[test]
        fn every_error_has_its_screen_and_one_action() {
            use MachineAction as A;
            use MachineScreenKind as K;
            let expect = [
                (K::Unreachable, A::TryAgain, false),
                (K::Unreachable, A::TryNow, false),
                (K::Offline, A::TryNow, false),
                (K::SignIn, A::SignIn, false),
                (K::NeedsKey, A::TryAgain, true),
                (K::NeedsApproval, A::TryAgain, false),
                (K::HostKey, A::TryAgain, true),
                (K::NoShelbi, A::InstallShelbi, true),
                (K::NotNative, A::TryAgain, false),
                (K::Changed, A::Reopen, false),
                (K::Stopped, A::StartShelbi, false),
                (K::Failed, A::TryAgain, true),
            ];
            for ((error, cause), (kind, action, change_host)) in every_error().into_iter().zip(expect) {
                let s = of(MachineStatus::Error(error.clone()), cause);
                assert_eq!((s.kind, s.action, s.change_host), (kind, Some(action), change_host), "{error:?}");
                assert_eq!(s.host, "devbox", "named bare");
                assert!(!s.title.is_empty() && !s.body.is_empty(), "{error:?}: {s:?}");
                assert!(!s.in_progress());
            }
        }

        #[test]
        fn an_approval_shows_its_link_to_copy() {
            let link = "https://login.tailscale.com/a/123";
            let s = of(MachineStatus::Error(MachineError::NeedsApproval { link: crate::links::staged_approval(link) }), None);
            assert_eq!(s.title, "devbox needs your approval");
            assert_eq!(s.command.as_deref(), Some(link));
        }

        #[test]
        fn the_copy_has_no_em_dash() {
            let mut screens: Vec<MachineScreen> = every_error()
                .into_iter()
                .map(|(e, c)| of(MachineStatus::Error(e), c))
                .collect();
            screens.push(of(MachineStatus::Connecting, None));
            screens.push(of(MachineStatus::Reconnecting, None));
            for s in screens {
                for line in std::iter::once(&s.title).chain(&s.body) {
                    assert!(!line.contains('\u{2014}'), "em dash in {line:?}");
                }
            }
            for label in [INSTALL_LINK_LABEL, CHANGE_HOST_LABEL, TERMINAL_VIEW_LABEL] {
                assert!(!label.contains('\u{2014}'));
            }
        }

        #[test]
        fn an_offline_machine_says_since_when_and_what_happens_next() {
            let screen = |offline, down_for| {
                let status = MachineStatus::Error(MachineError::Offline(offline));
                let facts = MachineFacts { host: "jlong@devbox", status: Some(&status), down_for, now: now(), ..MachineFacts::default() };
                MachineScreen::of(&facts)
            };
            let first = screen(gone(), None);
            assert_eq!(first.title, "devbox is offline");
            assert_eq!(
                first.body,
                ["Tailscale last saw it 2h ago. Check that it’s on and awake. Shelbi connects when it comes back."]
            );
            assert_eq!(first.action, Some(MachineAction::TryNow), "it can always be tried");
            let held = screen(gone(), Some(Duration::from_secs(5)));
            assert!(held.body[0].ends_with("Shelbi reconnects when it comes back."));
            let expired = screen(Offline { expired: true, ..gone() }, None);
            assert!(expired.body[0].starts_with("Its Tailscale key has expired."), "{expired:?}");
            let unseen = screen(Offline { last_seen: None, expired: false }, None);
            assert!(unseen.body[0].starts_with("Tailscale says it’s offline."), "{unseen:?}");
        }

        #[test]
        fn a_machine_online_on_the_tailnet_says_ssh_is_the_trouble() {
            let cause = RemoteError::Unreachable { host: "devbox".into(), reason: "timed out".into() };
            let screen = |retrying, tailnet| {
                let status = MachineStatus::Error(MachineError::Unreachable { retrying });
                MachineScreen::of(&MachineFacts {
                    host: "devbox",
                    status: Some(&status),
                    cause: Some(&cause),
                    can_connect: true,
                    tailnet,
                    now: now(),
                    ..MachineFacts::default()
                })
            };
            let failure = Failure { part: FailedPart::Ssh, line: Some("Connection refused".into()), approval: None };
            let online = Unreachable { failure, online: true, renamed_to: None };
            let line = "It’s online on your tailnet, but SSH didn’t connect: Connection refused.";
            let first = screen(false, Some(online.clone()));
            assert_eq!((first.title.as_str(), first.body), ("Can’t reach devbox", vec![line.to_string()]));
            assert_eq!(first.action, Some(MachineAction::TryAgain));
            assert_eq!(screen(true, Some(online.clone())).body[1], line);
            let renamed = Unreachable { renamed_to: Some("builder.tail0000.ts.net".into()), ..online };
            assert_eq!(
                screen(false, Some(renamed)).body,
                ["devbox is now called builder on your tailnet. Change its SSH host to builder.tail0000.ts.net."]
            );
            // Without Tailscale, as ever.
            assert_eq!(
                screen(false, None).body,
                ["Couldn't connect to devbox: timed out", "Check that it’s on and answers over SSH, then try again."]
            );
        }

        /// Found out after the error showed, so it only ever adds a paragraph.
        #[test]
        fn what_was_found_out_follows_the_error() {
            let cause = RemoteError::Unreachable { host: "devbox".into(), reason: "Connection refused".into() };
            let body = |retrying, part: Option<FailedPart>, diagnosis| {
                let status = MachineStatus::Error(MachineError::Unreachable { retrying });
                let online = |part| Unreachable {
                    failure: Failure { part, line: Some("Connection refused".into()), approval: None },
                    online: true,
                    renamed_to: None,
                };
                let facts = MachineFacts {
                    host: "jlong@devbox",
                    status: Some(&status),
                    cause: Some(&cause),
                    can_connect: true,
                    tailnet: part.map(online),
                    diagnosis,
                    now: now(),
                    ..MachineFacts::default()
                };
                MachineScreen::of(&facts).body
            };
            let pinged = "Tailscale reaches devbox directly (6 ms), but nothing accepted SSH there.";
            for retrying in [false, true] {
                let mut want = body(retrying, Some(FailedPart::Ssh), None);
                want.push(pinged.into());
                assert_eq!(body(retrying, Some(FailedPart::Ssh), Some(pinged)), want);
            }
            // Shelbi's own failure is said once.
            let shelbis = "SSH to devbox works, but Shelbi's connection to it didn't start.";
            let said = shelbis.replace('\'', "’");
            assert_eq!(body(false, Some(FailedPart::Shelbi), Some(shelbis)), std::slice::from_ref(&said));
            // Nor is anyone told to check SSH once it's known to work.
            for retrying in [false, true] {
                let now = body(retrying, None, Some(shelbis));
                assert_eq!((now.len(), now.last()), (2, Some(&said)));
                assert!(!now[0].contains("answers over SSH"), "{now:?}");
                assert!(body(retrying, None, None).concat().contains("answers over SSH"));
            }
        }

        #[test]
        fn only_a_connect_that_could_run_offers_try_again() {
            // No tab and nothing held: nothing to connect for.
            let status = MachineStatus::Error(MachineError::Unreachable { retrying: false });
            let s = MachineScreen::of(&MachineFacts { host: "devbox", status: Some(&status), ..MachineFacts::default() });
            assert_eq!(s.action, None);
            // Its own button stays where it needs no connect of the window's.
            let status = MachineStatus::Error(MachineError::DaemonStopped);
            let s = MachineScreen::of(&MachineFacts { host: "devbox", status: Some(&status), ..MachineFacts::default() });
            assert_eq!(s.action, Some(MachineAction::StartShelbi));
        }

        #[test]
        fn a_busy_machine_waits_on_its_button() {
            let status = MachineStatus::Error(MachineError::HostKey);
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&status),
                can_connect: true,
                busy: true,
                ..MachineFacts::default()
            });
            assert!(s.busy);
            assert_eq!(s.action.map(MachineAction::busy_label), Some("Trying…"));
            // Busy with no button to wait on is just the screen.
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&MachineStatus::Connecting),
                busy: true,
                ..MachineFacts::default()
            });
            assert!(!s.busy);
        }

        #[test]
        fn a_slow_connect_counts_its_seconds_from_three() {
            let at = |secs| {
                MachineScreen::of(&MachineFacts {
                    host: "devbox",
                    status: Some(&MachineStatus::Connecting),
                    project: Some("web"),
                    connecting_for: Some(Duration::from_secs(secs)),
                    ..MachineFacts::default()
                })
            };
            assert_eq!(at(2).body, ["web opens here once Shelbi reaches devbox."]);
            assert_eq!(at(3).body.last().map(String::as_str), Some("3 seconds so far."));
            assert_eq!(at(3).kind, MachineScreenKind::Connecting);
            assert!(at(3).in_progress());
        }

        #[test]
        fn a_link_down_says_how_long_ago() {
            assert_eq!(ago(Duration::from_secs(61)), "a minute ago");
            assert_eq!(ago(Duration::from_secs(150)), "2 minutes ago");
            assert_eq!(ago(Duration::from_secs(3700)), "an hour ago");
            assert_eq!(ago(Duration::from_secs(3 * 3600)), "3 hours ago");
            let status = MachineStatus::Error(MachineError::Unreachable { retrying: true });
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&status),
                down_for: Some(Duration::from_secs(130)),
                ..MachineFacts::default()
            });
            assert_eq!(s.action, Some(MachineAction::TryNow), "Try Now needs no tab: it probes the held link");
            assert!(s.body[0].contains("devbox 2 minutes ago and is still trying"), "{:?}", s.body);
        }

        #[test]
        fn a_host_key_screen_names_the_whole_destination_to_check() {
            let s = of(MachineStatus::Error(MachineError::HostKey), None);
            assert_eq!(s.title, "devbox’s host key isn’t trusted");
            assert_eq!(s.command.as_deref(), Some("ssh jlong@devbox"), "the address as connected");
        }

        #[test]
        fn a_machine_on_another_version_lists_its_projects() {
            let listing = RemoteListing {
                protocol: shelbi_app::launch::ssh::REMOTE_PROTOCOL,
                version: "0.0.1".into(),
                user: "jlong".into(),
                daemon_running: true,
                projects: vec![shelbi_app::launch::ssh::RemoteProject {
                    name: "web".into(),
                    label: Some("Web".into()),
                    path: "~/web".into(),
                    open: true,
                }],
                tab_order: None,
                selected_tab: None,
                shells: Vec::new(),
                open_tabs: None,
                open_selected: None,
                native: Some(shelbi_app::launch::NativeCapability::current()),
                features: None,
                binary: None,
            };
            let status = MachineStatus::Error(MachineError::NotNative { notice: "fallback".into() });
            let s = MachineScreen::of(&MachineFacts {
                host: "jlong@devbox",
                status: Some(&status),
                listing: Some(&listing),
                ..MachineFacts::default()
            });
            let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
            assert_eq!(s.body[0], format!("Shelbi on devbox is 0.0.1 and {here} has {}.", env!("CARGO_PKG_VERSION")));
            assert_eq!(s.projects.len(), 1);
            let p = &s.projects[0];
            assert_eq!((p.host.as_str(), p.user.as_str(), p.project.as_str(), p.display_label()), ("jlong@devbox", "jlong", "web", "Web"));
            // The same version, which says nothing: the decision's own line.
            let same = RemoteListing { version: env!("CARGO_PKG_VERSION").into(), ..listing };
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&status),
                listing: Some(&same),
                ..MachineFacts::default()
            });
            assert_eq!(s.body[0], "fallback");
        }

        #[test]
        fn a_gone_project_says_so_whatever_the_machine() {
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&MachineStatus::Connected),
                gone: Some("api"),
                ..MachineFacts::default()
            });
            assert_eq!(s.kind, MachineScreenKind::ProjectGone);
            assert_eq!(s.title, "api was removed from devbox");
            assert_eq!(s.action, Some(MachineAction::CloseTab));
            assert_eq!(s.action.unwrap().label(), CLOSE_TAB_LABEL);
        }

        #[test]
        fn a_machine_let_go_says_so_with_the_windows_line() {
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: None,
                line: Some("Shelbi disconnected from devbox. Try again to connect."),
                can_connect: true,
                ..MachineFacts::default()
            });
            assert_eq!(s.kind, MachineScreenKind::NotConnected);
            assert_eq!(s.action, Some(MachineAction::TryAgain));
            // While its connect runs, it's connecting.
            let s = MachineScreen::of(&MachineFacts {
                host: "devbox",
                status: Some(&MachineStatus::Recent),
                line: Some("x"),
                busy: true,
                ..MachineFacts::default()
            });
            assert_eq!(s.kind, MachineScreenKind::Connecting);
        }
    }
}
