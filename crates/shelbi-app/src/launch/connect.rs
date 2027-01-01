//! The Connect to Remote Session dialog's state, whichever way it was opened
//! (the launch screen's Connect to remote, the palette, the Shelbi menu).
//!
//! [`ConnectFlow`] decides what the dialog shows and what a press does; the
//! client draws it, keeps its focus, and runs the blocking calls off its UI
//! thread, handing each answer back. While a call runs the flow is busy: it
//! starts nothing else, and the field and buttons wait.
//!
//! What a connection opens depends on the client ([`Opens`]):
//!
//! - **The machine** (the desktop app): the host's open projects all open, so
//!   there is nothing to pick. One press of Connect reads the host's listing
//!   ([`ConnectFlow::listed`]) and goes on to connect. Only a host whose
//!   projects can't open in the full window, which opens them one at a time in
//!   its terminal view, asks which ([`Stage::Choose`]), and only when it has
//!   more than one.
//! - **One project** (the terminal client, which runs the far TUI on it): Find
//!   Sessions lists them ([`ConnectFlow::found`]), then Connect opens the one
//!   picked.
//!
//! What goes wrong shows where the user is, and what would fix it takes the
//! primary button's place. Nothing on the host is changed without that press.
//! Once it's dealt with, the flow goes on by itself:
//!
//! - Shelbi isn't running there ([`RemoteError::DaemonStopped`]): Start Shelbi
//!   ([`ConnectFlow::start`]).
//! - It isn't installed, or an older copy that Shelbi manages is: Install
//!   Shelbi or Update Shelbi ([`ConnectFlow::begin_setup`], on a
//!   [`super::setup::HostSetup`]), whose checklist shows ([`Stage::Setup`])
//!   until it's done ([`ConnectFlow::setup_done`]).
//! - Tailscale wants the sign-in approved, for a client that connects to the
//!   machine: Open Link ([`ConnectFlow::approval`]). The client looks now and
//!   then whether it was, and hands back what it found.

use shelbi_state::tailnet::ssh::ApprovalLink;

use super::remote::{validate_host, RemoteError, RemoteSession};
use super::setup::SetupKind;
use super::{LaunchError, RemoteListing};

/// The Host step's primary button while the search runs.
pub const FINDING_LABEL: &str = "Finding Sessions…";
/// The primary button while the connection is made.
pub const CONNECTING_LABEL: &str = "Connecting…";
/// The primary button while the host's Shelbi starts.
pub const STARTING_LABEL: &str = "Starting Shelbi…";

/// What the dialog says when the host answered with no sessions.
pub fn no_sessions(host: &str) -> String {
    format!("There are no Shelbi sessions on {host}.")
}

/// What it says instead once Shelbi was just installed there: there was
/// nothing to have sessions until now.
pub fn installed_without_projects(host: &str, opens: Opens) -> String {
    let then = match opens {
        Opens::Machine => "connect again",
        Opens::Project => "find its sessions",
    };
    format!("Shelbi is installed on {host}, with no projects yet. Add one there, then {then}.")
}

/// What a connection opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Opens {
    /// The one project picked.
    #[default]
    Project,
    /// Every project open on the machine.
    Machine,
}

/// Which of the screens shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// The SSH host field, Cancel, Find Sessions (or Connect).
    #[default]
    Host,
    /// "Connected as <user>", Change Host, the host's sessions, Cancel,
    /// Connect.
    Choose,
    /// Install Shelbi or Update Shelbi running on the host: its checklist and
    /// its buttons ([`super::setup::SetupFlow`]).
    Setup,
}

/// The blocking call in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Finding,
    Connecting,
    /// Starting the host's Shelbi ([`ConnectFlow::start`]).
    Starting,
}

/// The call the client makes next, the flow already busy with it.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Search this host again.
    Find(String),
    /// Connect to this project, which opens on its own.
    Project(RemoteSession),
    /// Connect to the machine this project is on, over its `listing`. All its
    /// open projects open, this one selected.
    Machine { session: RemoteSession, listing: Box<RemoteListing> },
}

/// The host's answer to a search.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    host: String,
    user: String,
    sessions: Vec<RemoteSession>,
}

/// A host whose Shelbi isn't running.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stopped {
    host: String,
    /// The project picked there, to connect to once it runs.
    picked: Option<RemoteSession>,
}

/// The dialog's state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectFlow {
    opens: Opens,
    host: String,
    stage: Stage,
    found: Option<Found>,
    selected: usize,
    busy: Option<Busy>,
    /// What the connection being made is for.
    connecting: Option<RemoteSession>,
    error: Option<String>,
    /// A connect found the host's daemon stopped: the primary button offers to
    /// start it.
    stopped: Option<Stopped>,
    /// What would fix the error shown, and the host to do it on: the primary
    /// button offers it.
    setup: Option<(String, SetupKind)>,
    /// The host whose sign-in Tailscale wants approved, and the link to do it
    /// at.
    approval: Option<(String, ApprovalLink)>,
    /// Why the host's projects open one at a time.
    one_at_a_time: Option<String>,
    /// Shelbi was set up there since the host was typed.
    was_set_up: bool,
}

impl ConnectFlow {
    /// An empty host field.
    pub fn new(opens: Opens) -> ConnectFlow {
        ConnectFlow { opens, ..ConnectFlow::default() }
    }

    /// With `host` in the field: a machine screen's Change Host…, or a recent
    /// session that wouldn't connect.
    pub fn with_host(mut self, host: &str) -> ConnectFlow {
        self.host = host.to_string();
        self
    }

    /// [`Self::with_host`] for a connect to `host` that failed with `error`:
    /// said under the field, with what would fix it offered. Editing the field
    /// clears it, as any refusal.
    pub fn with_failure(self, host: &str, error: &RemoteError) -> ConnectFlow {
        let mut flow = self.with_host(host);
        flow.refused(host, error);
        flow.error = Some(error.to_string());
        flow
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The host field's text.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The host field changed: what was said about the last one goes.
    pub fn set_host(&mut self, text: &str) {
        if text != self.host {
            self.host = text.to_string();
            self.forget_error();
            self.was_set_up = false;
        }
    }

    pub fn busy(&self) -> Option<Busy> {
        self.busy
    }

    /// The line under the field (Host) or the list (Choose), in red.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The line under the title: what to do on this step.
    pub fn intro(&self) -> String {
        match (&self.stage, &self.found) {
            (Stage::Choose, Some(found)) => super::remote::choose_intro(&found.host),
            _ => super::remote::HOST_INTRO.to_string(),
        }
    }

    /// The Choose step's "Connected as <user>".
    pub fn connected_as(&self) -> Option<String> {
        let found = self.found.as_ref().filter(|_| self.stage == Stage::Choose)?;
        Some(super::remote::connected_as(&found.user))
    }

    /// Why the host's projects open one at a time, in its terminal view: a
    /// line for the Choose step, and for the window that opens.
    pub fn one_at_a_time(&self) -> Option<&str> {
        self.one_at_a_time.as_deref()
    }

    /// The host's sessions (empty on the Host step).
    pub fn sessions(&self) -> &[RemoteSession] {
        match (&self.stage, &self.found) {
            (Stage::Choose, Some(found)) => &found.sessions,
            _ => &[],
        }
    }

    /// The session the dialog's Connect connects to.
    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn select(&mut self, index: usize) {
        if index < self.sessions().len() {
            self.selected = index;
        }
    }

    /// The primary button's label, its busy form while its call runs.
    pub fn primary_label(&self) -> &'static str {
        use super::remote::{CONNECT_LABEL, FIND_SESSIONS_LABEL, START_DAEMON_LABEL};
        match (self.stage, self.busy) {
            // The checklist has its own buttons.
            (Stage::Setup, _) => "",
            (_, Some(Busy::Starting)) => STARTING_LABEL,
            (_, Some(Busy::Finding)) if self.opens == Opens::Project => FINDING_LABEL,
            (_, Some(Busy::Finding | Busy::Connecting)) => CONNECTING_LABEL,
            (_, None) if self.setup.is_some() => self.setup.as_ref().map_or("", |(_, kind)| kind.label()),
            (_, None) if self.approval.is_some() => crate::settings::tailscale_ssh::OPEN_LINK_LABEL,
            (_, None) if self.stopped.is_some() => START_DAEMON_LABEL,
            (Stage::Host, None) if self.opens == Opens::Project => FIND_SESSIONS_LABEL,
            (_, None) => CONNECT_LABEL,
        }
    }

    /// Find Sessions, or Connect on the Host step: the host to search, or
    /// `None` (a refusal shows under the field, or a call is already running).
    pub fn find(&mut self) -> Option<String> {
        if self.busy.is_some() || self.stage != Stage::Host {
            return None;
        }
        match validate_host(&self.host) {
            Ok(host) => {
                self.start_finding();
                Some(host)
            }
            Err(e) => {
                self.forget_error();
                self.error = Some(e.to_string());
                None
            }
        }
    }

    fn start_finding(&mut self) {
        self.forget_error();
        self.found = None;
        self.one_at_a_time = None;
        self.busy = Some(Busy::Finding);
    }

    fn forget_error(&mut self) {
        self.error = None;
        self.setup = None;
        self.stopped = None;
        self.approval = None;
    }

    /// The search for `host` came back, for a client that opens one project:
    /// its sessions on the Choose step, or the reason under the field.
    pub fn found(&mut self, host: &str, result: Result<(String, Vec<RemoteSession>), RemoteError>) {
        if self.busy != Some(Busy::Finding) {
            return;
        }
        self.busy = None;
        match result {
            Ok((user, sessions)) => {
                if self.keep_found(host, user, sessions) {
                    self.stage = Stage::Choose;
                }
            }
            Err(e) => self.refused(host, &e),
        }
    }

    /// Keep what a search found. `false`, saying so, when it's nothing.
    fn keep_found(&mut self, host: &str, user: String, sessions: Vec<RemoteSession>) -> bool {
        self.forget_error();
        self.selected = 0;
        if sessions.is_empty() {
            let line = if self.was_set_up { installed_without_projects(host, self.opens) } else { no_sessions(host) };
            self.error = Some(line);
            return false;
        }
        self.found = Some(Found { host: host.to_string(), user, sessions });
        true
    }

    /// The search for `host` came back, for a client that connects to the
    /// machine: what it connects to now, or `None` with the reason said or the
    /// projects to pick from shown. `selected` is the project the machine opens
    /// on. While a sign-in waits for its approval ([`Self::approval`]), a look
    /// at whether it has it lands here as well.
    pub fn listed(&mut self, host: &str, result: Result<RemoteListing, RemoteError>, selected: Option<&str>) -> Option<Next> {
        let is_waited_for = self.busy.is_none() && self.approval().is_some_and(|(waits, _)| waits == host);
        if self.busy != Some(Busy::Finding) && !is_waited_for {
            return None;
        }
        self.busy = None;
        let listing = match result {
            Ok(listing) => listing,
            Err(e) => {
                self.refused(host, &e);
                return None;
            }
        };
        let sessions = listing.sessions(host);
        let session = sessions.iter().find(|s| Some(s.project.as_str()) == selected).or(sessions.first()).cloned();
        if !self.keep_found(host, listing.user.clone(), sessions) {
            return None;
        }
        let decision = listing.window_decision(host);
        if !decision.is_native() {
            return self.open_one(decision.notice(host));
        }
        if !listing.daemon_running {
            self.refused(host, &RemoteError::DaemonStopped { host: host.to_string() });
            return None;
        }
        let session = session?;
        self.connecting = Some(session.clone());
        self.busy = Some(Busy::Connecting);
        Some(Next::Machine { session, listing: Box::new(listing) })
    }

    /// The host's projects open one at a time, `why`: the only one connects,
    /// and of several the user picks one.
    pub fn open_one(&mut self, why: Option<String>) -> Option<Next> {
        self.busy = None;
        self.connecting = None;
        self.one_at_a_time = why;
        self.found.as_ref()?;
        self.stage = Stage::Choose;
        if self.sessions().len() > 1 {
            return None;
        }
        let only = self.connect(None);
        // Nothing to pick, so it shows where it was.
        self.stage = Stage::Host;
        only.map(Next::Project)
    }

    /// `error` on `host`, with what would fix it.
    fn refused(&mut self, host: &str, error: &RemoteError) {
        self.forget_error();
        self.error = Some(error.said());
        self.setup = error.setup().map(|kind| (host.to_string(), kind));
        match error {
            RemoteError::DaemonStopped { .. } => {
                let picked = self.connecting.take().filter(|_| self.stage == Stage::Choose);
                self.stopped = Some(Stopped { host: host.to_string(), picked });
            }
            RemoteError::NeedsApproval { link, .. } if self.opens == Opens::Machine => {
                self.approval = Some((host.to_string(), link.clone()));
            }
            _ => {}
        }
    }

    /// The host whose sign-in waits for an approval on Tailscale, and the link
    /// to give it at.
    pub fn approval(&self) -> Option<(&str, &ApprovalLink)> {
        self.approval.as_ref().map(|(host, link)| (host.as_str(), link))
    }

    /// What the primary button does instead of finding or connecting: the
    /// error shown says Shelbi is missing or old there.
    pub fn offers_setup(&self) -> Option<&SetupKind> {
        self.setup.as_ref().filter(|_| self.busy.is_none() && self.stage != Stage::Setup).map(|(_, kind)| kind)
    }

    /// Install Shelbi or Update Shelbi was pressed: the host to run it on, and
    /// what to run. The checklist shows.
    pub fn begin_setup(&mut self) -> Option<(String, SetupKind)> {
        self.offers_setup()?;
        self.error = None;
        self.stage = Stage::Setup;
        self.setup.take()
    }

    /// The setup went through: the host to search again (the flow is finding;
    /// hand it the answer).
    pub fn setup_done(&mut self, host: &str) -> Option<String> {
        if self.stage != Stage::Setup {
            return None;
        }
        self.leave_setup();
        self.start_finding();
        self.was_set_up = true;
        Some(host.to_string())
    }

    /// Back to the host field from the checklist.
    pub fn leave_setup(&mut self) {
        if self.stage == Stage::Setup {
            self.stage = Stage::Host;
            self.forget_error();
        }
    }

    /// Change Host: back to the field, its text kept.
    pub fn change_host(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.stage = Stage::Host;
        self.one_at_a_time = None;
        self.forget_error();
    }

    /// Connect to session `index` (a row's Connect), or the selected one
    /// (the dialog's): the session to connect to, or `None` while a call
    /// runs.
    pub fn connect(&mut self, index: Option<usize>) -> Option<RemoteSession> {
        if self.busy.is_some() {
            return None;
        }
        let index = index.unwrap_or(self.selected);
        let session = self.sessions().get(index)?.clone();
        self.selected = index;
        self.forget_error();
        self.connecting = Some(session.clone());
        self.busy = Some(Busy::Connecting);
        Some(session)
    }

    /// The connection came back: `true` when it was made (the client closes
    /// the dialog), else the reason is shown.
    pub fn connected(&mut self, result: Result<RemoteSession, LaunchError>) -> bool {
        if self.busy != Some(Busy::Connecting) {
            return false;
        }
        self.busy = None;
        match result {
            Ok(_) => return true,
            Err(LaunchError::Remote(error)) => {
                let host = self.found.as_ref().map(|f| f.host.clone()).unwrap_or_default();
                self.refused(&host, &error);
            }
            Err(e) => {
                self.forget_error();
                self.error = Some(e.to_string());
            }
        }
        self.connecting = None;
        false
    }

    /// The connection was called off elsewhere (the machine was disconnected):
    /// nothing opens.
    pub fn called_off(&mut self) {
        if self.busy == Some(Busy::Connecting) {
            self.busy = None;
            self.connecting = None;
        }
    }

    /// Whether the primary button starts the host's Shelbi (a connect found
    /// it stopped) rather than connecting.
    pub fn offers_start(&self) -> bool {
        self.stage != Stage::Setup && self.stopped.is_some()
    }

    /// Start Shelbi: the host to start it on, or `None` (nothing to start, or
    /// a call is running).
    pub fn start(&mut self) -> Option<String> {
        if self.busy.is_some() || !self.offers_start() {
            return None;
        }
        self.error = None;
        self.busy = Some(Busy::Starting);
        self.stopped.as_ref().map(|s| s.host.clone())
    }

    /// The start came back: what to do now that it runs, or `None` with the
    /// reason shown.
    pub fn started(&mut self, result: Result<(), RemoteError>) -> Option<Next> {
        if self.busy != Some(Busy::Starting) {
            return None;
        }
        self.busy = None;
        if let Err(e) = result {
            self.error = Some(e.to_string());
            return None;
        }
        let stopped = self.stopped.take()?;
        let Some(session) = stopped.picked else {
            self.start_finding();
            return Some(Next::Find(stopped.host));
        };
        self.connecting = Some(session.clone());
        self.busy = Some(Busy::Connecting);
        Some(Next::Project(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::approve_at;
    use crate::launch::remote::{choose_intro, FakeRemote, RemoteConnector, HOST_INTRO, START_DAEMON_LABEL};

    #[test]
    fn a_host_without_shelbi_offers_to_install_it_then_searches_again() {
        let mut flow = ConnectFlow::new(Opens::Project);
        assert_eq!(flow.begin_setup(), None, "nothing to install yet");
        flow.set_host("devbox");
        let host = flow.find().unwrap();
        flow.found(&host, Err(RemoteError::NoShelbi { host: host.clone() }));
        assert_eq!(flow.error(), Some("Shelbi isn't installed on devbox."));
        assert_eq!(flow.primary_label(), "Install Shelbi");
        // Another host is another question.
        let mut other = flow.clone();
        other.set_host("mac2");
        assert_eq!((other.offers_setup(), other.primary_label()), (None, "Find Sessions"));

        assert_eq!(flow.begin_setup(), Some(("devbox".into(), SetupKind::Install)));
        assert_eq!(flow.stage(), Stage::Setup);
        assert_eq!(flow.begin_setup(), None, "once");
        assert_eq!(flow.setup_done("devbox").as_deref(), Some("devbox"));
        assert_eq!((flow.stage(), flow.busy()), (Stage::Host, Some(Busy::Finding)));
        flow.found("devbox", Ok(("jlong".into(), Vec::new())));
        assert_eq!(flow.error(), Some(installed_without_projects("devbox", Opens::Project).as_str()));
        assert_eq!(flow.offers_setup(), None);
    }

    #[test]
    fn an_old_shelbi_offers_an_update_only_where_shelbi_may() {
        let mismatch = |update| RemoteError::VersionMismatch {
            host: "devbox".into(),
            local: "0.17.0".into(),
            remote: "0.16.0".into(),
            update,
        };
        let flow = ConnectFlow::new(Opens::Project).with_failure("devbox", &mismatch(true));
        assert_eq!(flow.primary_label(), "Update Shelbi");
        assert_eq!(flow.host(), "devbox");
        let mut theirs = ConnectFlow::new(Opens::Project).with_failure("devbox", &mismatch(false));
        assert_eq!(theirs.primary_label(), "Find Sessions");
        assert_eq!(theirs.begin_setup(), None);

        // Found out only when connecting: the same offer, under the list.
        let mut flow = on_choose();
        flow.connect(None).unwrap();
        flow.connected(Err(LaunchError::Remote(mismatch(true))));
        assert_eq!(flow.primary_label(), "Update Shelbi");
        assert_eq!(flow.begin_setup().unwrap().0, "devbox");
        flow.leave_setup();
        assert_eq!(flow.stage(), Stage::Host);
    }

    #[test]
    fn a_stopped_daemon_offers_to_start_it_then_connects() {
        let mut flow = on_choose();
        flow.select(1);
        let web = flow.connect(None).unwrap();
        assert!(flow.start().is_none(), "nothing to start yet");
        flow.connected(Err(LaunchError::Remote(RemoteError::DaemonStopped { host: "devbox".into() })));
        assert_eq!(flow.error(), Some("Shelbi isn't running on devbox."));
        assert!(flow.offers_start());
        assert_eq!(flow.primary_label(), START_DAEMON_LABEL);

        assert_eq!(flow.start().as_deref(), Some("devbox"));
        assert_eq!(flow.primary_label(), STARTING_LABEL);
        assert!(flow.connect(None).is_none(), "busy while it starts");
        assert_eq!(flow.started(Ok(())), Some(Next::Project(web.clone())));
        assert_eq!(flow.busy(), Some(Busy::Connecting));
        assert!(flow.connected(Ok(web)));
        assert!(!flow.offers_start());
    }

    #[test]
    fn a_failed_start_says_why_and_keeps_the_offer_off() {
        let mut flow = on_choose();
        flow.connect(None).unwrap();
        flow.connected(Err(LaunchError::Remote(RemoteError::DaemonStopped { host: "devbox".into() })));
        flow.start().unwrap();
        assert_eq!(flow.started(Err(RemoteError::Failed("Shelbi couldn't start on devbox: boom".into()))), None);
        assert_eq!(flow.error(), Some("Shelbi couldn't start on devbox: boom"));
        // Change Host drops the offer.
        flow.change_host();
        assert!(!flow.offers_start());
    }

    fn session(project: &str) -> RemoteSession {
        RemoteSession {
            host: "devbox".into(),
            user: "jlong".into(),
            project: project.into(),
            label: None,
            path: format!("~/Workspaces/{project}"),
        }
    }

    fn on_choose() -> ConnectFlow {
        let mut flow = ConnectFlow::new(Opens::Project);
        flow.set_host(" devbox ");
        let host = flow.find().unwrap();
        flow.found(&host, Ok(("jlong".into(), vec![session("shelbi"), session("web")])));
        flow
    }

    #[test]
    fn find_validates_the_host_and_waits_for_the_answer() {
        let mut flow = ConnectFlow::new(Opens::Project);
        assert_eq!(flow.intro(), HOST_INTRO);
        assert_eq!(flow.find(), None);
        assert_eq!(flow.error(), Some("Enter an SSH host."));
        flow.set_host("-oProxyCommand=x");
        assert!(flow.error().is_none(), "typing clears the refusal");
        assert_eq!(flow.find(), None);
        assert!(flow.error().is_some());

        flow.set_host(" devbox ");
        assert_eq!(flow.find().as_deref(), Some("devbox"));
        assert_eq!(flow.busy(), Some(Busy::Finding));
        assert_eq!(flow.primary_label(), FINDING_LABEL);
        assert_eq!(flow.find(), None, "one search at a time");
    }

    #[test]
    fn a_failed_or_empty_search_stays_on_the_host_step() {
        let mut flow = ConnectFlow::new(Opens::Project);
        flow.set_host("down");
        flow.find();
        flow.found("down", Err(RemoteError::NoShelbi { host: "down".into() }));
        assert_eq!(flow.stage(), Stage::Host);
        assert_eq!(flow.error(), Some("Shelbi isn't installed on down."));
        assert_eq!(flow.busy(), None);

        flow.find();
        flow.found("down", Ok(("jlong".into(), Vec::new())));
        assert_eq!(flow.stage(), Stage::Host);
        assert_eq!(flow.error(), Some(no_sessions("down").as_str()));
    }

    #[test]
    fn found_sessions_show_on_the_choose_step() {
        let flow = on_choose();
        assert_eq!(flow.stage(), Stage::Choose);
        assert_eq!(flow.intro(), choose_intro("devbox"));
        assert_eq!(flow.connected_as().as_deref(), Some("Connected as jlong"));
        assert_eq!(flow.sessions().len(), 2);
        assert_eq!(flow.primary_label(), "Connect");
    }

    #[test]
    fn connect_takes_a_row_or_the_selection_and_reports_back() {
        let mut flow = on_choose();
        flow.select(1);
        flow.select(9);
        assert_eq!(flow.selected(), 1, "out of range is ignored");
        assert_eq!(flow.connect(None), Some(session("web")));
        assert_eq!(flow.primary_label(), CONNECTING_LABEL);
        assert_eq!(flow.connect(Some(0)), None, "busy");
        flow.change_host();
        assert_eq!(flow.stage(), Stage::Choose, "Change Host waits too");

        let refused = Err(LaunchError::Remote(RemoteError::Failed("Permission denied".into())));
        assert!(!flow.connected(refused));
        assert_eq!(flow.error(), Some("Permission denied"));
        assert_eq!(flow.connect(Some(0)), Some(session("shelbi")));
        assert_eq!(flow.selected(), 0);
        assert!(flow.connected(Ok(session("shelbi"))));
    }

    #[test]
    fn a_failed_host_and_its_error_show_until_an_edit() {
        let error = RemoteError::HostKey { host: "devbox".into() };
        let mut flow = ConnectFlow::new(Opens::Machine).with_failure("devbox", &error);
        assert_eq!((flow.stage(), flow.host(), flow.busy()), (Stage::Host, "devbox", None));
        assert_eq!(flow.error(), Some(error.to_string().as_str()));
        // The same text again keeps it; an edit clears it, as any refusal.
        flow.set_host("devbox");
        assert!(flow.error().is_some());
        flow.set_host("devbox2");
        assert!(flow.error().is_none());
        assert_eq!(flow.find().as_deref(), Some("devbox2"));

        let flow = ConnectFlow::new(Opens::Machine).with_host("devbox");
        assert_eq!((flow.host(), flow.error()), ("devbox", None));
    }

    #[test]
    fn change_host_goes_back_with_the_text_kept() {
        let mut flow = on_choose();
        flow.change_host();
        assert_eq!(flow.stage(), Stage::Host);
        assert_eq!(flow.host(), " devbox ");
        assert!(flow.sessions().is_empty());
        assert!(flow.connected_as().is_none());
    }

    // ---- Connecting to the machine ----------------------------------------

    /// devbox with `projects`.
    fn devbox(projects: &[&str]) -> FakeRemote {
        let projects: Vec<_> = projects.iter().map(|p| (*p, "~/src")).collect();
        FakeRemote::new().with_host("devbox", "jlong", &projects)
    }

    /// Connect pressed on devbox: the flow is finding.
    fn pressed() -> ConnectFlow {
        let mut flow = ConnectFlow::new(Opens::Machine).with_host("devbox");
        assert_eq!(flow.primary_label(), "Connect");
        assert_eq!(flow.find().as_deref(), Some("devbox"));
        assert_eq!(flow.primary_label(), CONNECTING_LABEL);
        flow
    }

    fn project_of(next: Option<Next>) -> Option<String> {
        match next? {
            Next::Machine { session, .. } => Some(session.project),
            other => panic!("not the machine: {other:?}"),
        }
    }

    #[test]
    fn one_press_finds_the_projects_and_connects_to_the_machine() {
        let listing = devbox(&["api", "web"]).listing("devbox").unwrap();
        for (selected, project) in [(Some("web"), "web"), (None, "api"), (Some("gone"), "api")] {
            let mut flow = pressed();
            let next = flow.listed("devbox", Ok(listing.clone()), selected);
            assert_eq!(project_of(next).as_deref(), Some(project));
            assert_eq!((flow.stage(), flow.busy()), (Stage::Host, Some(Busy::Connecting)), "no second step");
            assert_eq!(flow.primary_label(), CONNECTING_LABEL);
            assert!(flow.connected(Ok(session(project))));
        }
    }

    #[test]
    fn a_machine_with_no_projects_says_so() {
        let empty = || devbox(&[]).listing("devbox");
        let mut flow = pressed();
        assert_eq!(flow.listed("devbox", empty(), None), None);
        assert_eq!((flow.stage(), flow.busy()), (Stage::Host, None));
        assert_eq!(flow.error(), Some(no_sessions("devbox").as_str()));
        assert_eq!(flow.primary_label(), "Connect");

        // Just installed: there's nothing there yet.
        flow = ConnectFlow::new(Opens::Machine).with_failure("devbox", &RemoteError::NoShelbi { host: "devbox".into() });
        flow.begin_setup().unwrap();
        assert_eq!(flow.setup_done("devbox").as_deref(), Some("devbox"));
        flow.listed("devbox", empty(), None);
        assert!(flow.error().unwrap().ends_with("Add one there, then connect again."), "{:?}", flow.error());
    }

    #[test]
    fn what_stood_in_the_way_is_dealt_with_and_it_carries_on() {
        let host = || "devbox".to_string();
        let listing = || devbox(&["api"]).listing("devbox");

        // Installed or updated.
        let old = RemoteError::VersionMismatch { host: host(), local: "2".into(), remote: "1".into(), update: true };
        for (error, label) in [(RemoteError::NoShelbi { host: host() }, "Install Shelbi"), (old, "Update Shelbi")] {
            let mut flow = pressed();
            assert_eq!(flow.listed("devbox", Err(error), None), None);
            assert_eq!(flow.primary_label(), label);
            flow.begin_setup().unwrap();
            flow.setup_done("devbox").unwrap();
            assert_eq!(flow.primary_label(), CONNECTING_LABEL);
            assert!(flow.listed("devbox", listing(), None).is_some());
        }

        // Started: found out from the listing, or while connecting.
        let mut flow = pressed();
        let stopped = devbox(&["api"]).with_stopped_daemon("devbox");
        assert_eq!(flow.listed("devbox", stopped.listing("devbox"), None), None);
        assert_eq!((flow.stage(), flow.primary_label()), (Stage::Host, START_DAEMON_LABEL));
        flow.start().unwrap();
        assert_eq!(flow.started(Ok(())), Some(Next::Find(host())));
        let mut flow = pressed();
        flow.listed("devbox", listing(), None).unwrap();
        assert!(!flow.connected(Err(LaunchError::Remote(RemoteError::DaemonStopped { host: host() }))));
        assert_eq!((flow.stage(), flow.primary_label()), (Stage::Host, START_DAEMON_LABEL));
        assert_eq!(flow.start().as_deref(), Some("devbox"));
        assert_eq!(flow.primary_label(), STARTING_LABEL);
        assert_eq!(flow.started(Ok(())), Some(Next::Find(host())));
        assert!(flow.listed("devbox", listing(), None).is_some());

        // The same offer for a machine screen's error, and an edit takes it.
        let stopped = RemoteError::DaemonStopped { host: host() };
        let mut flow = ConnectFlow::new(Opens::Machine).with_failure("devbox", &stopped);
        assert!(flow.offers_start());
        flow.set_host("mac2");
        assert!(!flow.offers_start());
    }

    #[test]
    fn a_sign_in_to_approve_offers_its_link_and_goes_on_once_approved() {
        let [first, second] = [1, 2].map(|n| approve_at(&format!("https://login.tailscale.com/a/{n}")));
        let waits = |link: &ApprovalLink| RemoteError::NeedsApproval { host: "devbox".into(), link: link.clone() };
        let listing = || devbox(&["api"]).listing("devbox");
        let mut flow = pressed();
        assert_eq!(flow.listed("devbox", Err(waits(&first)), None), None);
        assert_eq!((flow.primary_label(), flow.busy()), ("Open Link", None));
        assert_eq!(flow.approval(), Some(("devbox", &first)));
        // Not yet, with a new link.
        assert_eq!(flow.listed("devbox", Err(waits(&second)), None), None);
        assert_eq!(flow.approval(), Some(("devbox", &second)));

        // Another host is typed: a late look at the first says nothing.
        let mut other = flow.clone();
        other.set_host("mac2");
        assert_eq!((other.approval(), other.primary_label()), (None, "Connect"));
        assert_eq!(other.listed("devbox", listing(), None), None);
        assert_eq!((other.error(), other.busy()), (None, None));

        assert_eq!(project_of(flow.listed("devbox", listing(), None)).as_deref(), Some("api"));
        assert_eq!((flow.approval(), flow.error()), (None, None));

        // The terminal client doesn't look again: it says what it always did.
        let mut one = ConnectFlow::new(Opens::Project).with_host("devbox");
        one.find().unwrap();
        one.found("devbox", Err(waits(&first)));
        assert_eq!((one.approval(), one.primary_label()), (None, "Find Sessions"));
    }

    #[test]
    fn a_host_that_opens_one_at_a_time_asks_only_when_there_are_several() {
        let older = |projects: &[&str]| devbox(projects).with_far_version("devbox", "0.0.1", None).listing("devbox");
        let mut flow = pressed();
        let Some(Next::Project(only)) = flow.listed("devbox", older(&["api"]), None) else {
            panic!("the only one connects");
        };
        assert_eq!((only.project.as_str(), flow.stage()), ("api", Stage::Host));
        assert_eq!(flow.primary_label(), CONNECTING_LABEL);
        assert!(flow.one_at_a_time().unwrap().contains("terminal view"));

        let mut flow = pressed();
        assert_eq!(flow.listed("devbox", older(&["api", "web"]), None), None);
        assert_eq!((flow.stage(), flow.busy(), flow.sessions().len()), (Stage::Choose, None, 2));
        assert!(flow.one_at_a_time().unwrap().contains("0.0.1"));
        flow.select(1);
        let web = flow.connect(None).unwrap();
        assert_eq!(web.project, "web");
        // It's stopped there: started, the one picked connects.
        flow.connected(Err(LaunchError::Remote(RemoteError::DaemonStopped { host: "devbox".into() })));
        flow.start().unwrap();
        assert_eq!(flow.started(Ok(())), Some(Next::Project(web)));

        // The full window didn't work out after all.
        let mut flow = pressed();
        flow.listed("devbox", devbox(&["api", "web"]).listing("devbox"), None).unwrap();
        assert_eq!(flow.open_one(Some("It opens in its terminal view.".into())), None);
        assert_eq!((flow.stage(), flow.busy()), (Stage::Choose, None));
        flow.change_host();
        assert_eq!((flow.stage(), flow.one_at_a_time()), (Stage::Host, None));
    }
}
